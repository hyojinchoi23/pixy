use std::{sync::Arc, time::Duration};

use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::utils::{
    event_stream::now_ms,
    http::{Fetch, ReqwestFetch},
};

use super::{
    device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, poll_oauth_device_code_flow,
    },
    http::{HttpReply, form_request, headers, json_request, send, trusted_url_string},
};
use crate::auth::types::{
    AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthResultValue,
    LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
};

const CLIENT_ID: &str = "1031625952748946";
const DEVICE_AUTHORIZATION_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
const DEVICE_TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
const API_KEY_MINT_URL: &str = "https://api.meta.ai/muse-code/key";
const API_KEY_LIFETIME_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub struct MetaOAuth {
    fetch: Arc<dyn Fetch>,
}

struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval_seconds: Option<f64>,
    expires_in_seconds: Option<f64>,
}

fn read_json(reply: &HttpReply) -> Option<Map<String, Value>> {
    reply.json_object()
}

fn error_detail(json: Option<&Map<String, Value>>) -> String {
    for key in ["error_description", "detail", "message", "error"] {
        if let Some(value) = json
            .and_then(|json| json.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return format!(": {value}");
        }
    }
    String::new()
}

fn positive_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
}

impl MetaOAuth {
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        Self { fetch }
    }

    pub fn system() -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(Arc::new(fetch)))
    }

    async fn start_device_authorization(
        &self,
        signal: &CancellationToken,
    ) -> AuthResultValue<DeviceAuthorization> {
        let request = form_request(
            "POST",
            DEVICE_AUTHORIZATION_URL,
            headers(&[("accept", "application/json")]),
            &[("client_id", CLIENT_ID)],
        );
        let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
        let json = read_json(&reply);
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "Meta device authorization failed with status {}{}",
                reply.status,
                error_detail(json.as_ref())
            )));
        }
        let field = |name: &str| json.as_ref().and_then(|json| json.get(name));
        let device_code = field("device_code")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let user_code = field("user_code")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let verification_uri = trusted_url_string(field("verification_uri_complete"))
            .or_else(|| trusted_url_string(field("verification_uri")));
        let (Some(device_code), Some(user_code), Some(verification_uri)) =
            (device_code, user_code, verification_uri)
        else {
            return Err(AuthError::oauth(format!(
                "Invalid Meta device authorization response: {}",
                json.map_or(Value::Null, Value::Object)
            )));
        };
        Ok(DeviceAuthorization {
            device_code: device_code.into(),
            user_code: user_code.into(),
            verification_uri,
            interval_seconds: positive_number(field("interval")),
            expires_in_seconds: positive_number(field("expires_in")),
        })
    }

    async fn poll_for_identity_token(
        &self,
        device: &DeviceAuthorization,
        signal: &CancellationToken,
    ) -> AuthResultValue<String> {
        poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
            interval_seconds: device.interval_seconds,
            expires_in_seconds: device.expires_in_seconds,
            wait_before_first_poll: true,
            signal,
            poll: || async {
                let request = form_request(
                    "POST",
                    DEVICE_TOKEN_URL,
                    headers(&[("accept", "application/json")]),
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("device_code", &device.device_code),
                        ("client_id", CLIENT_ID),
                    ],
                );
                let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
                let json = read_json(&reply);
                if reply.ok()
                    && let Some(token) = json
                        .as_ref()
                        .and_then(|json| json.get("access_token"))
                        .and_then(Value::as_str)
                        .filter(|token| !token.is_empty())
                {
                    return Ok(OAuthDeviceCodePollResult::Complete(token.to_owned()));
                }
                Ok(
                    match json
                        .as_ref()
                        .and_then(|json| json.get("error"))
                        .and_then(Value::as_str)
                    {
                        Some("authorization_pending") => OAuthDeviceCodePollResult::Pending,
                        Some("slow_down") => OAuthDeviceCodePollResult::SlowDown {
                            interval_seconds: positive_number(
                                json.as_ref().and_then(|json| json.get("interval")),
                            ),
                        },
                        Some("access_denied") => OAuthDeviceCodePollResult::Failed {
                            message: "Meta login was denied.".into(),
                        },
                        Some("expired_token") => OAuthDeviceCodePollResult::Failed {
                            message: "Meta device authorization expired. Please restart login."
                                .into(),
                        },
                        _ => OAuthDeviceCodePollResult::Failed {
                            message: format!(
                                "Meta device token request failed with status {}{}",
                                reply.status,
                                error_detail(json.as_ref())
                            ),
                        },
                    },
                )
            },
        })
        .await
    }

    async fn mint_api_key(
        &self,
        identity_token: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let request = json_request(
            "POST",
            API_KEY_MINT_URL,
            headers(&[
                ("accept", "application/json"),
                ("authorization", &format!("Bearer {identity_token}")),
                ("x-api-version", "1.0.0"),
            ]),
            json!({}),
        );
        let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
        let json = read_json(&reply);
        if matches!(reply.status, 401 | 403) {
            return Err(AuthError::oauth(format!(
                "Meta session expired (status {}). Run `/login meta` to sign in again.{}",
                reply.status,
                error_detail(json.as_ref())
            )));
        }
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "Meta API key mint failed with status {}{}",
                reply.status,
                error_detail(json.as_ref())
            )));
        }
        let Some(api_key) = json
            .as_ref()
            .and_then(|json| json.get("api_key"))
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
        else {
            let action = trusted_url_string(json.as_ref().and_then(|json| json.get("action_url")));
            return Err(AuthError::oauth(format!(
                "Meta did not issue an API key.{}",
                action.map_or_else(String::new, |url| format!(" Complete setup at {url}"))
            )));
        };
        Ok(OAuthCredential {
            refresh: identity_token.into(),
            access: api_key.into(),
            expires: now_ms() as f64 + API_KEY_LIFETIME_MS,
            extra: Default::default(),
        })
    }

    async fn login_meta(
        &self,
        interaction: &dyn AuthInteraction,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let device = self.start_device_authorization(signal).await?;
        interaction.notify(AuthEvent::DeviceCode {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
            open_browser_on_confirm: None,
            copy_code_on_confirm: None,
            interval_seconds: device.interval_seconds,
            expires_in_seconds: device.expires_in_seconds.map(|value| value as u64),
        });
        let identity_token = self.poll_for_identity_token(&device, signal).await?;
        interaction.notify(AuthEvent::Progress {
            message: "Enabling Meta Model API access...".into(),
        });
        self.mint_api_key(&identity_token, signal).await
    }
}

impl OAuthAuth for MetaOAuth {
    fn name(&self) -> &str {
        "Meta (Muse subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with Meta")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.login_meta(interaction, signal).await.map_err(|error| {
                if signal.is_cancelled() {
                    AuthError::cancelled()
                } else {
                    error
                }
            })
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move { self.mint_api_key(&credential.refresh, signal).await })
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
