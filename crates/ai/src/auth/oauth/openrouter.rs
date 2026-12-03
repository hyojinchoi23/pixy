use std::{sync::Arc, time::Duration};

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use url::{Url, form_urlencoded};

use crate::{
    env_api_keys::provider_env_value,
    types::ProviderEnv,
    utils::http::{Fetch, ReqwestFetch},
};

use super::{
    callback_server::{
        CallbackOrManual, OAuthCallbackServerOptions, start_oauth_callback_server,
        wait_for_callback_or_manual_input,
    },
    http::{headers, json_request, random_uuid, send},
    pkce::generate_pkce,
};
use crate::auth::types::{
    AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthResultValue,
    LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
};

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
const TOKEN_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const TOKEN_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub struct OpenRouterOAuth {
    context: Arc<dyn AuthContext>,
    fetch: Arc<dyn Fetch>,
}

fn code_param<'a>(
    mut params: impl Iterator<Item = (std::borrow::Cow<'a, str>, std::borrow::Cow<'a, str>)>,
) -> Option<String> {
    params
        .find(|(key, _)| key == "code")
        .map(|(_, value)| value.into_owned())
}

fn parse_authorization_input(input: &str) -> Option<String> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(url) = Url::parse(value) {
        return code_param(url.query_pairs());
    }
    if value.contains("code=") {
        return code_param(form_urlencoded::parse(value.as_bytes()));
    }
    Some(value.into())
}

fn error_detail(body: &Map<String, Value>) -> Option<String> {
    for key in ["error_description", "message", "error"] {
        if let Some(value) = body.get(key).and_then(Value::as_str) {
            return Some(value.into());
        }
    }
    body.get("error")
        .and_then(Value::as_object)
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

impl OpenRouterOAuth {
    pub fn new(context: Arc<dyn AuthContext>, fetch: Arc<dyn Fetch>) -> Self {
        Self { context, fetch }
    }

    pub fn system(context: Arc<dyn AuthContext>) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(context, Arc::new(fetch)))
    }
}

async fn exchange_authorization_code(
    fetch: &dyn Fetch,
    code: &str,
    verifier: &str,
    signal: &CancellationToken,
) -> AuthResultValue<OAuthCredential> {
    if signal.is_cancelled() {
        return Err(AuthError::cancelled());
    }
    let request = json_request(
        "POST",
        TOKEN_URL,
        headers(&[("accept", "application/json")]),
        json!({ "code": code, "code_verifier": verifier, "code_challenge_method": "S256" }),
    );
    let reply = send(fetch, &request, signal, Some(TOKEN_EXCHANGE_TIMEOUT))
        .await
        .map_err(|error| {
            if error.kind == AuthErrorKind::Timeout {
                AuthError::oauth("OpenRouter OAuth token exchange timed out")
            } else {
                error
            }
        })?;
    let body = match reply.json() {
        Ok(Value::Object(map)) => map,
        Ok(_) => Map::new(),
        Err(_) if reply.ok() => {
            return Err(AuthError::oauth("OpenRouter OAuth returned invalid JSON"));
        }
        Err(_) => Map::new(),
    };
    if !reply.ok() {
        let detail = error_detail(&body);
        return Err(AuthError::oauth(format!(
            "OpenRouter OAuth key exchange failed (HTTP {}){}",
            reply.status,
            detail.map_or_else(String::new, |detail| format!(": {detail}"))
        )));
    }
    let Some(key) = body
        .get("key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
    else {
        return Err(AuthError::oauth(
            "OpenRouter OAuth response carries no \"key\"",
        ));
    };
    Ok(OAuthCredential {
        access: key.into(),
        refresh: String::new(),
        expires: MAX_SAFE_INTEGER,
        extra: Default::default(),
    })
}

impl OAuthAuth for OpenRouterOAuth {
    fn name(&self) -> &str {
        "OpenRouter OAuth"
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with OpenRouter")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let pkce = generate_pkce();
            let host = provider_env_value(
                &*self.context,
                &ProviderEnv::new(),
                "PI_OAUTH_CALLBACK_HOST",
            )
            .unwrap_or_else(|| "127.0.0.1".into());
            let fetch = self.fetch.clone();
            let verifier = pkce.verifier.clone();
            let exchange_signal = signal.clone();
            let callback =
                start_oauth_callback_server(
                    OAuthCallbackServerOptions {
                        provider_name: "OpenRouter".into(),
                        host,
                        port: 0,
                        path: format!("/oauth/callback/{}", random_uuid()),
                        redirect_host: None,
                        state: None,
                        signal: signal.clone(),
                        timeout: Some(LOGIN_TIMEOUT),
                    },
                    move |code| {
                        let fetch = fetch.clone();
                        let verifier = verifier.clone();
                        let signal = exchange_signal.clone();
                        async move {
                            exchange_authorization_code(&*fetch, &code, &verifier, &signal).await
                        }
                    },
                )
                .await?;
            let mut authorize_url =
                Url::parse(AUTHORIZE_URL).map_err(|error| AuthError::oauth(error.to_string()))?;
            authorize_url.query_pairs_mut().extend_pairs([
                ("callback_url", callback.redirect_uri.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ]);
            interaction.notify(AuthEvent::Progress {
                message: format!(
                    "Listening for OpenRouter OAuth callback on {}",
                    callback.redirect_uri
                ),
            });
            interaction.notify(AuthEvent::AuthUrl {
                url: authorize_url.to_string(),
                instructions: Some(
                    "Complete sign-in in your browser. If the browser is on another machine, paste the final redirect URL here."
                        .into(),
                ),
            });
            let result = wait_for_callback_or_manual_input(
                interaction,
                Some(&callback),
                "Complete sign-in in your browser, or paste the authorization code / redirect URL here:",
                &callback.redirect_uri,
                signal,
            )
            .await?;
            match result {
                CallbackOrManual::Callback(credential) => Ok(credential),
                CallbackOrManual::Manual(input) => {
                    let code = parse_authorization_input(&input)
                        .filter(|code| !code.is_empty())
                        .ok_or_else(|| AuthError::oauth("Missing authorization code"))?;
                    interaction.notify(AuthEvent::Progress {
                        message: "Exchanging authorization code for an API key...".into(),
                    });
                    exchange_authorization_code(&*self.fetch, &code, &pkce.verifier, signal).await
                }
            }
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move { Ok(credential.clone()) })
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
