use std::sync::Arc;

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::utils::{
    event_stream::now_ms,
    http::{Fetch, ReqwestFetch},
};

use super::{
    callback_server::{OAuthCallbackServerOptions, start_oauth_callback_server},
    device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, poll_oauth_device_code_flow,
    },
    http::{form_request, get_request, headers, send, trusted_url_string},
    pkce::generate_pkce,
};
use crate::auth::{
    helpers::cancelable,
    types::{
        AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        AuthPromptOption, AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
    },
};

const CALLBACK_HOST: &str = "127.0.0.1";
const CALLBACK_PORT: u16 = 1456;
const CALLBACK_PATH: &str = "/oauth/callback";
const REDIRECT_URI: &str = "http://127.0.0.1:1456/oauth/callback";
const TOKEN_EXPIRY_SKEW_MS: f64 = 60_000.0;
const LOGIN_METHOD_BROWSER: &str = "browser";
const LOGIN_METHOD_DEVICE_CODE: &str = "device-code";
const OAUTH_CLIENT_ID: &str = "pi-gateway";
const OAUTH_SCOPE: &str = "gateway offline_access";
const OAUTH_DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

pub struct RadiusOAuthOptions {
    pub name: String,
    pub gateway: String,
}

pub struct RadiusOAuth {
    name: String,
    gateway: String,
    fetch: Arc<dyn Fetch>,
}

enum TokenFailure {
    Response {
        oauth_error: Option<String>,
        error: AuthError,
    },
    Other(AuthError),
}

impl TokenFailure {
    fn into_error(self) -> AuthError {
        match self {
            Self::Response { error, .. } | Self::Other(error) => error,
        }
    }
}

impl From<AuthError> for TokenFailure {
    fn from(error: AuthError) -> Self {
        Self::Other(error)
    }
}

struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: f64,
    interval: Option<f64>,
}

pub fn normalize_radius_gateway_url(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        value.to_owned()
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_owned()
}

fn gateway_url(gateway: &str, path: &str) -> AuthResultValue<String> {
    Url::parse(gateway)
        .and_then(|base| base.join(path))
        .map(|url| url.to_string())
        .map_err(|error| AuthError::oauth(format!("Invalid URL: {error}")))
}

impl RadiusOAuth {
    pub fn new(options: RadiusOAuthOptions, fetch: Arc<dyn Fetch>) -> Self {
        Self {
            name: options.name,
            gateway: normalize_radius_gateway_url(&options.gateway),
            fetch,
        }
    }

    pub fn system(options: RadiusOAuthOptions) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(options, Arc::new(fetch)))
    }

    async fn load_discovery(&self, signal: &CancellationToken) -> AuthResultValue<String> {
        let url = gateway_url(&self.gateway, "/v1/oauth")?;
        let request = get_request(&url, headers(&[("accept", "application/json")]));
        let reply = send(&*self.fetch, &request, signal, None).await?;
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "Could not load Radius OAuth config from {}: {} {}",
                self.gateway, reply.status, reply.body
            )));
        }
        let discovery = reply
            .json()
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        trusted_url_string(discovery.get("authorizationEndpoint")).ok_or_else(|| {
            AuthError::oauth(format!("Invalid Radius OAuth config from {}", self.gateway))
        })
    }

    async fn request_oauth_token(
        &self,
        pairs: &[(&str, &str)],
        signal: &CancellationToken,
    ) -> Result<OAuthCredential, TokenFailure> {
        let url = gateway_url(&self.gateway, "/v1/oauth/token")?;
        let request = form_request(
            "POST",
            &url,
            headers(&[("accept", "application/json")]),
            pairs,
        );
        let reply = send(&*self.fetch, &request, signal, None).await?;
        if !reply.ok() {
            return Err(read_oauth_response_error(
                &reply.body,
                reply.status,
                "Radius OAuth token request failed",
            ));
        }
        let data = reply
            .json()
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        let text = |name: &str| data.get(name).and_then(Value::as_str);
        let (Some(access), Some(refresh), Some(expires_in)) = (
            text("access_token"),
            text("refresh_token"),
            data.get("expires_in").and_then(Value::as_f64),
        ) else {
            return Err(
                AuthError::oauth("Radius OAuth token response is missing required fields").into(),
            );
        };
        let mut extra = serde_json::Map::new();
        if let Some(scope) = text("scope") {
            extra.insert("scope".into(), Value::String(scope.into()));
        }
        Ok(OAuthCredential {
            access: access.into(),
            refresh: refresh.into(),
            expires: now_ms() as f64 + expires_in * 1000.0 - TOKEN_EXPIRY_SKEW_MS,
            extra,
        })
    }

    async fn login_with_browser(
        &self,
        authorization_endpoint: &str,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let pkce = generate_pkce();
        let state = super::http::random_uuid();
        let mut authorize_url = Url::parse(authorization_endpoint)
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        authorize_url.set_query(None);
        authorize_url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", OAUTH_CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("scope", OAUTH_SCOPE),
            ("code_challenge", &pkce.challenge),
            ("code_challenge_method", "S256"),
            ("handoff", "url"),
            ("state", &state),
        ]);
        let exchanger = Arc::new(RadiusOAuth {
            name: self.name.clone(),
            gateway: self.gateway.clone(),
            fetch: self.fetch.clone(),
        });
        let verifier = pkce.verifier.clone();
        let exchange_signal = signal.clone();
        let callback = start_oauth_callback_server(
            OAuthCallbackServerOptions {
                provider_name: "Radius".into(),
                host: CALLBACK_HOST.into(),
                port: CALLBACK_PORT,
                path: CALLBACK_PATH.into(),
                redirect_host: None,
                state: Some(state.clone()),
                signal: signal.clone(),
                timeout: None,
            },
            move |code| {
                let exchanger = exchanger.clone();
                let verifier = verifier.clone();
                let signal = exchange_signal.clone();
                async move {
                    exchanger
                        .request_oauth_token(
                            &[
                                ("grant_type", "authorization_code"),
                                ("client_id", OAUTH_CLIENT_ID),
                                ("redirect_uri", REDIRECT_URI),
                                ("code", &code),
                                ("code_verifier", &verifier),
                            ],
                            &signal,
                        )
                        .await
                        .map_err(TokenFailure::into_error)
                }
            },
        )
        .await?;
        interaction.notify(AuthEvent::Progress {
            message: format!("Listening for OAuth callback on {REDIRECT_URI}"),
        });
        interaction.notify(AuthEvent::AuthUrl {
            url: authorize_url.to_string(),
            instructions: Some("Continue in your browser.".into()),
        });
        callback
            .wait()
            .await?
            .ok_or_else(|| AuthError::oauth("OAuth callback did not complete."))
    }

    async fn request_device_authorization(
        &self,
        signal: &CancellationToken,
    ) -> AuthResultValue<DeviceAuthorization> {
        let url = gateway_url(&self.gateway, "/v1/oauth/device")?;
        let request = form_request(
            "POST",
            &url,
            headers(&[("accept", "application/json")]),
            &[("client_id", OAUTH_CLIENT_ID), ("scope", OAUTH_SCOPE)],
        );
        let reply = send(&*self.fetch, &request, signal, None).await?;
        if !reply.ok() {
            return Err(read_oauth_response_error(
                &reply.body,
                reply.status,
                "Radius OAuth device authorization failed",
            )
            .into_error());
        }
        let data = reply
            .json()
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        let text = |name: &str| {
            data.get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        };
        let expires_in = data
            .get("expires_in")
            .and_then(Value::as_f64)
            .filter(|value| *value != 0.0);
        let (Some(device_code), Some(user_code), Some(verification_uri), Some(expires_in)) = (
            text("device_code"),
            text("user_code"),
            text("verification_uri"),
            expires_in,
        ) else {
            return Err(AuthError::oauth(
                "Radius OAuth device authorization response is missing required fields",
            ));
        };
        let verification_uri = trusted_url_string(Some(&Value::String(verification_uri.into())))
            .ok_or_else(|| {
                AuthError::oauth(
                    "Untrusted verification_uri in Radius OAuth device authorization response",
                )
            })?;
        Ok(DeviceAuthorization {
            device_code: device_code.into(),
            user_code: user_code.into(),
            verification_uri,
            expires_in,
            interval: data.get("interval").and_then(Value::as_f64),
        })
    }

    async fn login_with_device_code(
        &self,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let device = self.request_device_authorization(signal).await?;
        interaction.notify(AuthEvent::DeviceCode {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: device.interval,
            expires_in_seconds: Some(device.expires_in as u64),
        });
        poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
            interval_seconds: device.interval,
            expires_in_seconds: Some(device.expires_in),
            wait_before_first_poll: false,
            signal,
            poll: || async {
                match self
                    .request_oauth_token(
                        &[
                            ("grant_type", OAUTH_DEVICE_CODE_GRANT_TYPE),
                            ("client_id", OAUTH_CLIENT_ID),
                            ("device_code", &device.device_code),
                        ],
                        signal,
                    )
                    .await
                {
                    Ok(credential) => Ok(OAuthDeviceCodePollResult::Complete(credential)),
                    Err(TokenFailure::Other(error)) => Err(error),
                    Err(TokenFailure::Response { oauth_error, error }) => {
                        match oauth_error.as_deref() {
                            Some("authorization_pending") => Ok(OAuthDeviceCodePollResult::Pending),
                            Some("slow_down") => Ok(OAuthDeviceCodePollResult::SlowDown {
                                interval_seconds: None,
                            }),
                            Some("expired_token") => Ok(OAuthDeviceCodePollResult::Failed {
                                message: "Device authorization expired.".into(),
                            }),
                            Some("access_denied") => Ok(OAuthDeviceCodePollResult::Failed {
                                message: "Device authorization was denied.".into(),
                            }),
                            _ => Err(error),
                        }
                    }
                }
            },
        })
        .await
    }
}

fn read_oauth_response_error(text: &str, status: u16, message: &str) -> TokenFailure {
    let mut oauth_error = None;
    let mut description = None;
    if !text.is_empty() {
        match serde_json::from_str::<Value>(text) {
            Ok(data) => {
                oauth_error = data.get("error").and_then(Value::as_str).map(str::to_owned);
                description = data
                    .get("error_description")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Err(_) => description = Some(text.to_owned()),
        }
    }
    let detail = match (&oauth_error, &description) {
        (Some(error), Some(description)) if !description.is_empty() => {
            format!("{error}: {description}")
        }
        (Some(error), _) => error.clone(),
        (None, Some(description)) if !description.is_empty() => description.clone(),
        (None, _) => status.to_string(),
    };
    TokenFailure::Response {
        oauth_error,
        error: AuthError::oauth(format!("{message}: {detail}")),
    }
}

impl OAuthAuth for RadiusOAuth {
    fn name(&self) -> &str {
        &self.name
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
                        message: format!("Sign in to {}:", self.name),
                        options: [
                            (LOGIN_METHOD_BROWSER, "Sign in with browser (recommended)"),
                            (
                                LOGIN_METHOD_DEVICE_CODE,
                                "Sign in with device code (when signing in from another device)",
                            ),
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
                LOGIN_METHOD_DEVICE_CODE => self.login_with_device_code(interaction, signal).await,
                LOGIN_METHOD_BROWSER => {
                    let endpoint = self.load_discovery(signal).await?;
                    self.login_with_browser(&endpoint, interaction, signal)
                        .await
                }
                method => Err(AuthError::oauth(format!(
                    "Unknown {} sign-in method: {method}",
                    self.name
                ))),
            }
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.request_oauth_token(
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", OAUTH_CLIENT_ID),
                    ("refresh_token", &credential.refresh),
                ],
                signal,
            )
            .await
            .map_err(TokenFailure::into_error)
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
