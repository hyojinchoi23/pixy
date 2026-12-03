use crate::auth::oauth::http::body_code_suffix;
use std::{
    convert::Infallible,
    io::ErrorKind,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{
    Request, Response, StatusCode, body::Incoming, server::conn::http1, service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Map, Value};
use tokio::{net::TcpListener, sync::oneshot, task::JoinSet};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    env_api_keys::provider_env_value,
    types::ProviderEnv,
    utils::{event_stream::now_ms, http::Fetch},
};

use super::{
    callback_server::page,
    http::{form_request, headers, send},
    pkce::generate_pkce,
};
use crate::auth::{
    helpers::cancelable,
    types::{
        AuthContext, AuthError, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
    },
};

const DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
const AGENT_NAME_HINT: &str = "Pi";
const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const RESOURCE: &str = "https://api.openai.com/v1";
pub const CALLBACK_PORT: u16 = 1455;
const CALLBACK_PATH: &str = "/auth/callback";
const DIRECT_TOKEN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const EXPIRY_MARGIN_MS: f64 = 3.0 * 60.0 * 1000.0;

pub struct OpenAIChatGPTOAuth {
    context: Arc<dyn AuthContext>,
    fetch: Arc<dyn Fetch>,
    callback_port: u16,
}

struct AuthorizationResult {
    code: String,
    client_id: String,
}

type Settle = Mutex<Option<oneshot::Sender<AuthResultValue<AuthorizationResult>>>>;

struct CallbackServer {
    result: oneshot::Receiver<AuthResultValue<AuthorizationResult>>,
    stop: CancellationToken,
    port: u16,
}

impl Drop for CallbackServer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn random_value() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn query_value(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn authorization_result_from_callback(
    url: &Url,
    expected_state: &str,
) -> AuthResultValue<AuthorizationResult> {
    let code = query_value(url, "code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| AuthError::oauth("Missing authorization code"))?;
    let state = query_value(url, "state")
        .filter(|state| !state.is_empty())
        .ok_or_else(|| AuthError::oauth("Missing OAuth state"))?;
    if state != expected_state {
        return Err(AuthError::oauth("OAuth state mismatch"));
    }
    let client_id = query_value(url, "client_id")
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AuthError::oauth(
                "OpenAI OAuth registration callback did not contain an issued client ID",
            )
        })?;
    Ok(AuthorizationResult { code, client_id })
}

fn authorization_result_from_manual_input(
    input: &str,
    expected_state: &str,
    redirect_uri: &str,
) -> AuthResultValue<AuthorizationResult> {
    let url = Url::parse(input.trim())
        .map_err(|_| AuthError::oauth("Paste the full callback URL from the browser"))?;
    let expected = Url::parse(redirect_uri).map_err(|error| AuthError::oauth(error.to_string()))?;
    if url.origin() != expected.origin() || url.path() != expected.path() {
        return Err(AuthError::oauth(format!(
            "The pasted callback URL must start with {redirect_uri}"
        )));
    }
    if let Some(error) = query_value(&url, "error").filter(|error| !error.is_empty()) {
        return Err(AuthError::oauth(format!(
            "ChatGPT authorization failed: {error}"
        )));
    }
    authorization_result_from_callback(&url, expected_state)
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn agent_host_id(device_id: Option<String>) -> AuthResultValue<String> {
    match device_id {
        Some(id) if is_uuid(&id) => Ok(format!("urn:uuid:{}", id.to_ascii_lowercase())),
        _ => Err(AuthError::oauth(
            "Sign in with ChatGPT requires a device ID (UUID) for this installation",
        )),
    }
}

fn settle(slot: &Settle, result: AuthResultValue<AuthorizationResult>) {
    if let Some(sender) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
        let _ = sender.send(result);
    }
}

fn handle_callback(
    request: &Request<Incoming>,
    expected_state: &str,
    slot: &Settle,
) -> Response<Full<Bytes>> {
    let Ok(url) =
        Url::parse("http://localhost").and_then(|base| base.join(&request.uri().to_string()))
    else {
        return page(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal error while processing the callback.",
            "",
        );
    };
    if url.path() != CALLBACK_PATH {
        return page(StatusCode::NOT_FOUND, "Callback route not found.", "");
    }
    match query_value(&url, "state").filter(|state| !state.is_empty()) {
        None => return page(StatusCode::BAD_REQUEST, "Missing OAuth state", ""),
        Some(state) if state != expected_state => {
            return page(StatusCode::BAD_REQUEST, "OAuth state mismatch", "");
        }
        Some(_) => {}
    }
    if let Some(error) = query_value(&url, "error").filter(|error| !error.is_empty()) {
        settle(
            slot,
            Err(AuthError::oauth(format!(
                "ChatGPT authorization failed: {error}"
            ))),
        );
        return page(
            StatusCode::BAD_REQUEST,
            "ChatGPT was not connected.",
            &format!("Error: {error}"),
        );
    }
    match authorization_result_from_callback(&url, expected_state) {
        Err(error) => page(StatusCode::BAD_REQUEST, &error.message, ""),
        Ok(result) => {
            let response = page(
                StatusCode::OK,
                "ChatGPT authentication completed. You can close this window.",
                "",
            );
            settle(slot, Ok(result));
            response
        }
    }
}

async fn serve_connection(
    socket: tokio::net::TcpStream,
    expected_state: Arc<String>,
    slot: Arc<Settle>,
    stop: CancellationToken,
) {
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(60))
        .serve_connection(
            TokioIo::new(socket),
            service_fn(move |request| {
                let slot = slot.clone();
                let expected_state = expected_state.clone();
                async move {
                    Ok::<_, Infallible>(handle_callback(&request, &expected_state, &slot))
                }
            }),
        );
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {},
        () = stop.cancelled() => {
            connection.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut connection).await;
        }
    }
}

async fn start_callback_server(
    host: &str,
    port: u16,
    expected_state: String,
) -> AuthResultValue<CallbackServer> {
    let listener = TcpListener::bind((host, port)).await.map_err(|error| {
        if error.kind() == ErrorKind::AddrInUse {
            AuthError::oauth(format!(
                "Port {port} is in use, probably by an unfinished login in another pi session or by the Codex CLI. Cancel that login and try again."
            ))
        } else {
            AuthError::from(error)
        }
    })?;
    let port = listener.local_addr()?.port();
    let (sender, result) = oneshot::channel();
    let slot: Arc<Settle> = Arc::new(Mutex::new(Some(sender)));
    let stop = CancellationToken::new();
    let task_stop = stop.clone();
    let expected_state = Arc::new(expected_state);
    tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = task_stop.cancelled() => break,
                _ = connections.join_next(), if !connections.is_empty() => {},
                accepted = listener.accept() => match accepted {
                    Ok((socket, _)) => {
                        connections.spawn(serve_connection(
                            socket,
                            expected_state.clone(),
                            slot.clone(),
                            task_stop.clone(),
                        ));
                    }
                    Err(error) => {
                        settle(&slot, Err(error.into()));
                        break;
                    }
                },
            }
        }
        drop(listener);
        while connections.join_next().await.is_some() {}
    });
    Ok(CallbackServer { result, stop, port })
}

fn credential_from_token_response(
    token: &Map<String, Value>,
    client_id: &str,
) -> AuthResultValue<OAuthCredential> {
    let string_field = |field: &str| {
        token
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                AuthError::oauth(format!("OpenAI OAuth token response has invalid {field}"))
            })
    };
    let access = string_field("access_token")?;
    let refresh = string_field("refresh_token")?;
    let scope = string_field("scope")?;
    let expires_in = token
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| AuthError::oauth("OpenAI OAuth token response has invalid expires_in"))?;
    let scopes: Vec<String> = scope.split_whitespace().map(str::to_owned).collect();
    if !scopes.iter().any(|scope| scope == DIRECT_TOKEN_SCOPE) {
        return Err(AuthError::oauth(format!(
            "OpenAI OAuth grant did not include {DIRECT_TOKEN_SCOPE}"
        )));
    }
    let mut extra = Map::new();
    extra.insert("clientId".into(), Value::String(client_id.into()));
    extra.insert(
        "scopes".into(),
        Value::Array(scopes.into_iter().map(Value::String).collect()),
    );
    Ok(OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: now_ms() as f64 + expires_in * 1000.0 - EXPIRY_MARGIN_MS,
        extra,
    })
}

impl OpenAIChatGPTOAuth {
    pub fn new(context: Arc<dyn AuthContext>, fetch: Arc<dyn Fetch>) -> Self {
        Self {
            context,
            fetch,
            callback_port: CALLBACK_PORT,
        }
    }

    pub fn system(context: Arc<dyn AuthContext>) -> AuthResultValue<Self> {
        let fetch = super::system_fetch(&*context)?;
        Ok(Self::new(context, Arc::new(fetch)))
    }

    pub fn with_callback_port(mut self, port: u16) -> Self {
        self.callback_port = port;
        self
    }

    async fn request_token(
        &self,
        pairs: &[(&str, &str)],
        signal: &CancellationToken,
    ) -> AuthResultValue<Map<String, Value>> {
        let request = form_request(
            "POST",
            TOKEN_URL,
            headers(&[("accept", "application/json")]),
            pairs,
        );
        let reply = send(&*self.fetch, &request, signal, None).await?;
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "OpenAI OAuth token request failed ({}){}",
                reply.status,
                body_code_suffix(&reply.body)
            )));
        }
        match reply.json() {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(AuthError::oauth(
                "OpenAI OAuth token response must be an object",
            )),
            Err(error) => Err(AuthError::oauth(error.to_string())),
        }
    }

    async fn exchange_authorization_code(
        &self,
        code: &str,
        verifier: &str,
        client_id: &str,
        redirect_uri: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let token = self
            .request_token(
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", client_id),
                    ("code", code),
                    ("code_verifier", verifier),
                    ("redirect_uri", redirect_uri),
                    ("resource", RESOURCE),
                ],
                signal,
            )
            .await?;
        if token
            .get("id_token")
            .and_then(Value::as_str)
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(AuthError::oauth(
                "OpenAI OAuth token response did not contain an ID token",
            ));
        }
        credential_from_token_response(&token, client_id)
    }

    async fn login_chatgpt(
        &self,
        interaction: &dyn AuthInteraction,
        options: LoginOptions<'_>,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let host_id = agent_host_id(options.get_device_id.map(|get| get()))?;
        let pkce = generate_pkce();
        let state = random_value();
        let nonce = random_value();
        let host = provider_env_value(
            &*self.context,
            &ProviderEnv::new(),
            "PI_OAUTH_CALLBACK_HOST",
        )
        .unwrap_or_else(|| "127.0.0.1".into());
        let mut callback = start_callback_server(&host, self.callback_port, state.clone()).await?;
        let redirect_uri = format!("http://127.0.0.1:{}{CALLBACK_PATH}", callback.port);
        let mut authorization_url =
            Url::parse(AUTHORIZE_URL).map_err(|error| AuthError::oauth(error.to_string()))?;
        authorization_url.query_pairs_mut().extend_pairs([
            ("client_id", DYNAMIC_CLIENT_ID),
            (
                "agent_name_hint",
                options.agent_name.unwrap_or(AGENT_NAME_HINT),
            ),
            ("ext_agent_host_id", host_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri.as_str()),
            ("resource", RESOURCE),
            ("scope", SCOPE),
            ("state", state.as_str()),
            ("code_challenge", pkce.challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("nonce", nonce.as_str()),
        ]);
        interaction.notify(AuthEvent::AuthUrl {
            url: authorization_url.to_string(),
            instructions: Some(
                "Complete sign-in in your browser. If the callback does not complete, paste the final redirect URL here."
                    .into(),
            ),
        });
        let manual_signal = signal.child_token();
        let _cancel_prompt = manual_signal.clone().drop_guard();
        let manual = interaction.prompt(
            AuthPrompt::ManualCode {
                message: "Complete login in your browser, or paste the final redirect URL here:"
                    .into(),
                placeholder: redirect_uri.clone(),
            },
            manual_signal,
        );
        let raced = cancelable(signal, async {
            tokio::select! {
                result = &mut callback.result => result
                    .unwrap_or_else(|_| Err(AuthError::oauth("OAuth callback server closed"))),
                input = manual => {
                    authorization_result_from_manual_input(&input?, &state, &redirect_uri)
                }
            }
        })
        .await;
        let outcome = async {
            let result = raced?;
            interaction.notify(AuthEvent::Progress {
                message: "Exchanging authorization code for tokens...".into(),
            });
            self.exchange_authorization_code(
                &result.code,
                &pkce.verifier,
                &result.client_id,
                &redirect_uri,
                signal,
            )
            .await
        }
        .await;
        outcome.map_err(|error| {
            if signal.is_cancelled() {
                AuthError::cancelled()
            } else {
                error
            }
        })
    }
}

impl OAuthAuth for OpenAIChatGPTOAuth {
    fn name(&self) -> &str {
        "OpenAI (ChatGPT subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with ChatGPT")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(self.login_chatgpt(interaction, options, signal))
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let client_id = credential
                .extra
                .get("clientId")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    AuthError::oauth(
                        "Stored OpenAI OAuth credential does not contain an issued client ID; reconnect ChatGPT",
                    )
                })?;
            let token = self
                .request_token(
                    &[
                        ("grant_type", "refresh_token"),
                        ("client_id", client_id),
                        ("refresh_token", &credential.refresh),
                        ("resource", RESOURCE),
                    ],
                    signal,
                )
                .await?;
            credential_from_token_response(&token, client_id)
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}
