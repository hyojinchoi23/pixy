use std::{sync::Arc, time::Duration};

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    env_api_keys::provider_env_value,
    types::ProviderEnv,
    utils::{
        event_stream::now_ms,
        http::{Fetch, ReqwestFetch},
    },
};

use super::{
    device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, abortable_sleep,
        poll_oauth_device_code_flow,
    },
    http::{HttpReply, form_request, headers, send, trusted_url_string},
};
use crate::auth::types::{
    AuthContext, AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthResultValue,
    LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, check_cancelled,
};

const CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const DEFAULT_OAUTH_HOST: &str = "https://auth.kimi.com";
const DEVICE_CODE_TIMEOUT_SECONDS: f64 = 15.0 * 60.0;
const DEFAULT_POLL_INTERVAL_SECONDS: f64 = 5.0;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const REFRESH_MAX_RETRIES: u32 = 3;

pub struct KimiCodingOAuth {
    context: Arc<dyn AuthContext>,
    fetch: Arc<dyn Fetch>,
}

struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri_complete: String,
    interval_seconds: f64,
    expires_in_seconds: f64,
}

struct TokenResponse {
    access: String,
    refresh: String,
    expires: f64,
}

impl TokenResponse {
    fn into_credential(self) -> OAuthCredential {
        OAuthCredential {
            access: self.access,
            refresh: self.refresh,
            expires: self.expires,
            extra: Default::default(),
        }
    }
}

fn read_json(reply: &HttpReply) -> Option<Map<String, Value>> {
    reply.json_object()
}

fn json_text(json: &Option<Map<String, Value>>) -> String {
    json.as_ref().map_or_else(
        || "null".into(),
        |json| Value::Object(json.clone()).to_string(),
    )
}

fn parse_token_response(
    json: Option<&Map<String, Value>>,
    operation: &str,
) -> AuthResultValue<TokenResponse> {
    let field = |name: &str| json.and_then(|json| json.get(name));
    let access = field("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let refresh = field("refresh_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let expires_in = field("expires_in")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0);
    let (Some(access), Some(refresh), Some(expires_in)) = (access, refresh, expires_in) else {
        return Err(AuthError::oauth(format!(
            "Kimi Code token {operation} response missing fields: {}",
            json.map_or_else(
                || "null".into(),
                |json| Value::Object(json.clone()).to_string()
            )
        )));
    };
    Ok(TokenResponse {
        access: access.into(),
        refresh: refresh.into(),
        expires: now_ms() as f64 + expires_in * 1000.0,
    })
}

fn description_suffix(json: Option<&Map<String, Value>>) -> String {
    json.and_then(|json| json.get("error_description"))
        .and_then(Value::as_str)
        .map_or_else(String::new, |description| format!(": {description}"))
}

impl KimiCodingOAuth {
    pub fn new(context: Arc<dyn AuthContext>, fetch: Arc<dyn Fetch>) -> Self {
        Self { context, fetch }
    }

    pub fn system(context: Arc<dyn AuthContext>) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(context, Arc::new(fetch)))
    }

    fn oauth_host(&self) -> String {
        let env = ProviderEnv::new();
        let override_host = provider_env_value(&*self.context, &env, "KIMI_CODE_OAUTH_HOST")
            .or_else(|| provider_env_value(&*self.context, &env, "KIMI_OAUTH_HOST"));
        override_host
            .unwrap_or_else(|| DEFAULT_OAUTH_HOST.into())
            .trim_end_matches('/')
            .to_owned()
    }

    async fn start_device_authorization(
        &self,
        oauth_host: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<DeviceAuthorization> {
        let request = form_request(
            "POST",
            &format!("{oauth_host}/api/oauth/device_authorization"),
            headers(&[("accept", "application/json")]),
            &[("client_id", CLIENT_ID)],
        );
        let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
        if !reply.ok() {
            return Err(AuthError::oauth(format!(
                "Kimi Code device authorization failed with status {}{}",
                reply.status,
                if reply.body.is_empty() {
                    String::new()
                } else {
                    format!(": {}", reply.body)
                }
            )));
        }
        let json = read_json(&reply);
        let field = |name: &str| json.as_ref().and_then(|json| json.get(name));
        let device_code = field("device_code").and_then(Value::as_str);
        let user_code = field("user_code").and_then(Value::as_str);
        let verification_uri = trusted_url_string(field("verification_uri"));
        let verification_uri_complete = trusted_url_string(field("verification_uri_complete"));
        let (Some(device_code), Some(user_code), Some(_), Some(verification_uri_complete)) = (
            device_code,
            user_code,
            verification_uri,
            verification_uri_complete,
        ) else {
            return Err(AuthError::oauth(format!(
                "Invalid Kimi Code device authorization response: {}",
                json_text(&json)
            )));
        };
        let positive = |name: &str, default: f64| {
            field(name)
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(default)
        };
        Ok(DeviceAuthorization {
            device_code: device_code.into(),
            user_code: user_code.into(),
            verification_uri_complete,
            interval_seconds: positive("interval", DEFAULT_POLL_INTERVAL_SECONDS),
            expires_in_seconds: positive("expires_in", DEVICE_CODE_TIMEOUT_SECONDS),
        })
    }

    async fn poll_for_token(
        &self,
        oauth_host: &str,
        device: &DeviceAuthorization,
        signal: &CancellationToken,
    ) -> AuthResultValue<TokenResponse> {
        poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
            interval_seconds: Some(device.interval_seconds),
            expires_in_seconds: Some(device.expires_in_seconds),
            wait_before_first_poll: true,
            signal,
            poll: || async {
                let request = form_request(
                    "POST",
                    &format!("{oauth_host}/api/oauth/token"),
                    headers(&[("accept", "application/json")]),
                    &[
                        ("client_id", CLIENT_ID),
                        ("device_code", &device.device_code),
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ],
                );
                let reply = send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await?;
                if reply.status >= 500 {
                    return Ok(OAuthDeviceCodePollResult::Failed {
                        message: format!(
                            "Kimi Code device token request failed with status {}{}",
                            reply.status,
                            if reply.body.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", reply.body)
                            }
                        ),
                    });
                }
                let json = read_json(&reply);
                if reply.ok()
                    && json
                        .as_ref()
                        .and_then(|json| json.get("access_token"))
                        .is_some_and(Value::is_string)
                {
                    return Ok(match parse_token_response(json.as_ref(), "poll") {
                        Ok(token) => OAuthDeviceCodePollResult::Complete(token),
                        Err(error) => OAuthDeviceCodePollResult::Failed {
                            message: error.message,
                        },
                    });
                }
                let error = json
                    .as_ref()
                    .and_then(|json| json.get("error"))
                    .and_then(Value::as_str);
                Ok(match error {
                    Some("authorization_pending") => OAuthDeviceCodePollResult::Pending,
                    Some("slow_down") => OAuthDeviceCodePollResult::SlowDown {
                        interval_seconds: json
                            .as_ref()
                            .and_then(|json| json.get("interval"))
                            .and_then(Value::as_f64)
                            .filter(|value| *value > 0.0),
                    },
                    Some("expired_token") => OAuthDeviceCodePollResult::Failed {
                        message: "Kimi Code device authorization expired. Please restart login."
                            .into(),
                    },
                    Some("access_denied") => OAuthDeviceCodePollResult::Failed {
                        message: "Kimi Code login was denied.".into(),
                    },
                    _ => OAuthDeviceCodePollResult::Failed {
                        message: format!(
                            "Kimi Code device token request failed (status {}){}",
                            reply.status,
                            error.map_or_else(String::new, |error| format!(
                                ": {error}{}",
                                description_suffix(json.as_ref())
                            ))
                        ),
                    },
                })
            },
        })
        .await
    }

    async fn refresh_token(
        &self,
        oauth_host: &str,
        refresh_token: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<TokenResponse> {
        let mut last_error = None;
        for attempt in 0..=REFRESH_MAX_RETRIES {
            if attempt > 0 {
                abortable_sleep(Duration::from_millis(1000 * 2u64.pow(attempt - 1)), signal)
                    .await?;
            }
            check_cancelled(signal)?;
            let request = form_request(
                "POST",
                &format!("{oauth_host}/api/oauth/token"),
                headers(&[("accept", "application/json")]),
                &[
                    ("client_id", CLIENT_ID),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh_token),
                ],
            );
            let reply = match send(&*self.fetch, &request, signal, Some(REQUEST_TIMEOUT)).await {
                Ok(reply) => reply,
                Err(error) if error.kind == AuthErrorKind::Cancelled => return Err(error),
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let json = read_json(&reply);
            if reply.ok() {
                return parse_token_response(json.as_ref(), "refresh");
            }
            if matches!(reply.status, 401 | 403)
                || json
                    .as_ref()
                    .and_then(|json| json.get("error"))
                    .and_then(Value::as_str)
                    == Some("invalid_grant")
            {
                return Err(AuthError::oauth(format!(
                    "Kimi Code token refresh unauthorized (status {}){}",
                    reply.status,
                    description_suffix(json.as_ref())
                )));
            }
            if (reply.status == 429 || reply.status >= 500) && attempt < REFRESH_MAX_RETRIES {
                last_error = Some(AuthError::oauth(format!(
                    "Kimi Code token refresh failed with status {}",
                    reply.status
                )));
                continue;
            }
            return Err(AuthError::oauth(format!(
                "Kimi Code token refresh failed with status {}: {}",
                reply.status,
                json_text(&json)
            )));
        }
        Err(last_error.unwrap_or_else(|| AuthError::oauth("Kimi Code token refresh failed")))
    }
}

impl OAuthAuth for KimiCodingOAuth {
    fn name(&self) -> &str {
        "Kimi Code (subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with Kimi Code")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let oauth_host = self.oauth_host();
            let device = self.start_device_authorization(&oauth_host, signal).await?;
            interaction.notify(AuthEvent::DeviceCode {
                user_code: device.user_code.clone(),
                verification_uri: device.verification_uri_complete.clone(),
                open_browser_on_confirm: None,
                copy_code_on_confirm: None,
                interval_seconds: Some(device.interval_seconds),
                expires_in_seconds: Some(device.expires_in_seconds as u64),
            });
            Ok(self
                .poll_for_token(&oauth_host, &device, signal)
                .await?
                .into_credential())
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            Ok(self
                .refresh_token(&self.oauth_host(), &credential.refresh, signal)
                .await?
                .into_credential())
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                headers: [(
                    "Authorization".to_owned(),
                    Some(format!("Bearer {}", credential.access)),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })
        })
    }
}
