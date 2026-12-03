use std::{error::Error, sync::Arc, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::{Url, form_urlencoded};

use crate::{
    env_api_keys::provider_env_value,
    types::ProviderEnv,
    utils::{
        event_stream::now_ms,
        http::{Fetch, ReqwestFetch},
    },
};

use super::{
    callback_server::{
        CallbackOrManual, OAuthCallbackServer, OAuthCallbackServerOptions,
        start_oauth_callback_server, wait_for_callback_or_manual_input,
    },
    http::{describe_body, describe_error_body, headers, json_request, send},
    pkce::{generate_pkce, generate_state},
};
use crate::auth::{
    helpers::cancelable,
    types::{
        AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        AuthPromptOption, AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
    },
};

const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CALLBACK_PORT: u16 = 53692;
const CALLBACK_PATH: &str = "/callback";
const COPY_CODE_REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
const BROWSER_LOGIN_METHOD: &str = "browser";
const COPY_CODE_LOGIN_METHOD: &str = "copy_code";
const SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const EXPIRY_MARGIN_MS: f64 = 5.0 * 60.0 * 1000.0;

pub struct AnthropicOAuth {
    context: Arc<dyn AuthContext>,
    fetch: Arc<dyn Fetch>,
}

#[derive(Deserialize)]
struct TokenData {
    access_token: String,
    refresh_token: String,
    expires_in: f64,
}

impl AnthropicOAuth {
    pub fn new(context: Arc<dyn AuthContext>, fetch: Arc<dyn Fetch>) -> Self {
        Self { context, fetch }
    }

    pub fn system(context: Arc<dyn AuthContext>) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(context, Arc::new(fetch)))
    }

    async fn post_json(&self, body: Value, signal: &CancellationToken) -> AuthResultValue<String> {
        let request = json_request(
            "POST",
            TOKEN_URL,
            headers(&[("accept", "application/json")]),
            body,
        );
        let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "HTTP request failed. status={}; url={TOKEN_URL}; body={}",
                reply.status,
                describe_error_body(&reply.body)
            )));
        }
        Ok(reply.body)
    }

    async fn exchange_authorization_code(
        &self,
        code: &str,
        state: &str,
        verifier: &str,
        redirect_uri: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let body = self
            .post_json(
                json!({
                    "grant_type": "authorization_code",
                    "client_id": CLIENT_ID,
                    "code": code,
                    "state": state,
                    "redirect_uri": redirect_uri,
                    "code_verifier": verifier,
                }),
                signal,
            )
            .await
            .map_err(|error| {
                if error.kind == AuthErrorKind::Cancelled {
                    return error;
                }
                let details = format_error_details("Error", &error);
                AuthError::with_cause(
                    AuthErrorKind::OAuth,
                    format!(
                        "Token exchange request failed. url={TOKEN_URL}; redirect_uri={redirect_uri}; response_type=authorization_code; details={details}"
                    ),
                    error,
                )
            })?;
        let data: TokenData = serde_json::from_str(&body).map_err(|error| {
            AuthError::oauth(format!(
                "Token exchange returned invalid JSON. url={TOKEN_URL}; {}; details=SyntaxError: line {} column {}",
                describe_body(&body),
                error.line(),
                error.column()
            ))
        })?;
        Ok(credential(data))
    }

    fn callback_host(&self) -> String {
        provider_env_value(
            &*self.context,
            &ProviderEnv::new(),
            "PI_OAUTH_CALLBACK_HOST",
        )
        .unwrap_or_else(|| "127.0.0.1".into())
    }

    async fn login_browser(
        &self,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let pkce = generate_pkce();
        let expected_state = generate_state();
        let host = self.callback_host();
        let start = |port: u16| {
            start_oauth_callback_server(
                OAuthCallbackServerOptions {
                    provider_name: "Anthropic".into(),
                    host: host.clone(),
                    port,
                    path: CALLBACK_PATH.into(),
                    redirect_host: Some("localhost".into()),
                    state: Some(expected_state.clone()),
                    signal: signal.clone(),
                    timeout: None,
                },
                |code| async move { Ok(code) },
            )
        };
        let callback: Option<OAuthCallbackServer<String>> = match start(CALLBACK_PORT).await {
            Ok(server) => Some(server),
            Err(_) => start(0).await.ok(),
        };
        let redirect_uri = callback.as_ref().map_or_else(
            || format!("http://localhost:{CALLBACK_PORT}{CALLBACK_PATH}"),
            |server| server.redirect_uri.clone(),
        );
        let url = authorize_url(&redirect_uri, &pkce.challenge, &expected_state);
        interaction.notify(AuthEvent::AuthUrl {
            url,
            instructions: Some(
                "Complete login in your browser. If the browser is on another machine, paste the final redirect URL here."
                    .into(),
            ),
        });
        let result = wait_for_callback_or_manual_input(
            interaction,
            callback.as_ref(),
            "Complete login in your browser, or paste the authorization code / redirect URL here:",
            &redirect_uri,
            signal,
        )
        .await?;
        let (code, state) = match result {
            CallbackOrManual::Callback(code) => (Some(code), expected_state.clone()),
            CallbackOrManual::Manual(input) => {
                let (code, state) = parse_authorization_input(&input);
                if state
                    .as_deref()
                    .is_some_and(|state| !state.is_empty() && state != expected_state)
                {
                    return Err(AuthError::oauth("OAuth state mismatch"));
                }
                (code, state.unwrap_or_else(|| expected_state.clone()))
            }
        };
        let code = code
            .filter(|code| !code.is_empty())
            .ok_or_else(|| AuthError::oauth("Missing authorization code"))?;
        interaction.notify(AuthEvent::Progress {
            message: "Exchanging authorization code for tokens...".into(),
        });
        self.exchange_authorization_code(&code, &state, &pkce.verifier, &redirect_uri, signal)
            .await
    }

    async fn login_copy_code(
        &self,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let pkce = generate_pkce();
        let expected_state = generate_state();
        interaction.notify(AuthEvent::AuthUrl {
            url: authorize_url(COPY_CODE_REDIRECT_URI, &pkce.challenge, &expected_state),
            instructions: Some(
                "Complete login in your browser, then copy the code Anthropic shows and paste it here."
                    .into(),
            ),
        });
        let input = cancelable(
            signal,
            interaction.prompt(
                AuthPrompt::ManualCode {
                    message: "Paste the code Anthropic shows after you sign in:".into(),
                    placeholder: "code#state".into(),
                },
                signal.clone(),
            ),
        )
        .await?;
        let (code, state) = parse_authorization_input(&input);
        if state
            .as_deref()
            .is_some_and(|state| !state.is_empty() && state != expected_state)
        {
            return Err(AuthError::oauth("OAuth state mismatch"));
        }
        let code = code
            .filter(|code| !code.is_empty())
            .ok_or_else(|| AuthError::oauth("Missing authorization code"))?;
        interaction.notify(AuthEvent::Progress {
            message: "Exchanging authorization code for tokens...".into(),
        });
        let state = state.unwrap_or(expected_state);
        self.exchange_authorization_code(
            &code,
            &state,
            &pkce.verifier,
            COPY_CODE_REDIRECT_URI,
            signal,
        )
        .await
    }
}

fn authorize_url(redirect_uri: &str, challenge: &str, state: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("code", "true"),
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri),
            ("scope", SCOPES),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
        ])
        .finish();
    format!("{AUTHORIZE_URL}?{query}")
}

fn credential(data: TokenData) -> OAuthCredential {
    OAuthCredential {
        refresh: data.refresh_token,
        access: data.access_token,
        expires: now_ms() as f64 + data.expires_in * 1000.0 - EXPIRY_MARGIN_MS,
        extra: Default::default(),
    }
}

fn format_error_details(name: &str, error: &(dyn Error + 'static)) -> String {
    let mut details = format!("{name}: {error}");
    if let Some(cause) = error.source() {
        details.push_str("; cause=");
        details.push_str(&format_error_details("Error", cause));
    }
    details
}

fn parse_authorization_input(input: &str) -> (Option<String>, Option<String>) {
    let value = input.trim();
    if value.is_empty() {
        return (None, None);
    }
    fn parameters<'a>(
        params: impl Iterator<Item = (std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)>,
    ) -> (Option<String>, Option<String>) {
        let mut code = None;
        let mut state = None;
        for (key, value) in params {
            match key.as_ref() {
                "code" if code.is_none() => code = Some(value.into_owned()),
                "state" if state.is_none() => state = Some(value.into_owned()),
                _ => {}
            }
        }
        (code, state)
    }
    if let Ok(url) = Url::parse(value) {
        return parameters(url.query_pairs());
    }
    if value.contains('#') {
        let mut parts = value.split('#');
        return (
            parts.next().map(str::to_owned),
            parts.next().map(str::to_owned),
        );
    }
    if value.contains("code=") {
        return parameters(form_urlencoded::parse(value.as_bytes()));
    }
    (Some(value.into()), None)
}

impl OAuthAuth for AnthropicOAuth {
    fn name(&self) -> &str {
        "Anthropic (Claude Pro/Max)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let method = cancelable(
                signal,
                interaction.prompt(
                    AuthPrompt::Select {
                        message: "Select Anthropic login method:".into(),
                        options: [
                            (BROWSER_LOGIN_METHOD, "Browser login (default)"),
                            (COPY_CODE_LOGIN_METHOD, "Copy code login (headless)"),
                        ]
                        .into_iter()
                        .map(|(id, label)| AuthPromptOption {
                            id: id.into(),
                            label: label.into(),
                            description: None,
                        })
                        .collect(),
                    },
                    signal.clone(),
                ),
            )
            .await?;
            match method.as_str() {
                COPY_CODE_LOGIN_METHOD => self.login_copy_code(interaction, signal).await,
                BROWSER_LOGIN_METHOD => self.login_browser(interaction, signal).await,
                method => Err(AuthError::oauth(format!(
                    "Unknown Anthropic login method: {method}"
                ))),
            }
        })
    }

    fn refresh<'a>(
        &'a self,
        credential_in: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let body = self
                .post_json(
                    json!({
                        "grant_type": "refresh_token",
                        "client_id": CLIENT_ID,
                        "refresh_token": credential_in.refresh,
                    }),
                    signal,
                )
                .await
                .map_err(|error| {
                    if error.kind == AuthErrorKind::Cancelled {
                        return error;
                    }
                    let details = format_error_details("Error", &error);
                    AuthError::with_cause(
                        AuthErrorKind::OAuth,
                        format!(
                            "Anthropic token refresh request failed. url={TOKEN_URL}; details={details}"
                        ),
                        error,
                    )
                })?;
            let data: TokenData = serde_json::from_str(&body).map_err(|error| {
                AuthError::oauth(format!(
                    "Anthropic token refresh returned invalid JSON. url={TOKEN_URL}; {}; details=SyntaxError: line {} column {}",
                    describe_body(&body),
                    error.line(),
                    error.column()
                ))
            })?;
            Ok(credential(data))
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
