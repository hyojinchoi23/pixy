use std::sync::Arc;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::utils::{
    event_stream::now_ms,
    http::{Fetch, ReqwestFetch},
};

use super::{
    device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, poll_oauth_device_code_flow,
    },
    http::{form_request, headers, send},
};
use crate::auth::types::{
    AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthResultValue,
    LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
};

const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
const REFRESH_SKEW_MS: f64 = 5.0 * 60.0 * 1000.0;
const DEFAULT_TOKEN_LIFETIME_SECONDS: f64 = 3600.0;

type JsonObject = Map<String, Value>;

pub struct XaiOAuth {
    fetch: Arc<dyn Fetch>,
}

struct OAuthHttpResponse {
    ok: bool,
    status: u16,
    body: JsonObject,
}

struct XaiDeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval_seconds: Option<f64>,
    expires_in_seconds: f64,
}

fn required_string<'a>(body: &'a JsonObject, field: &str) -> AuthResultValue<&'a str> {
    body.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AuthError::oauth(format!("Invalid xAI OAuth response field: {field}")))
}

fn positive_number(body: &JsonObject, field: &str) -> AuthResultValue<f64> {
    body.get(field)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| AuthError::oauth(format!("Invalid xAI OAuth response field: {field}")))
}

fn validate_verification_uri(raw: &str) -> AuthResultValue<String> {
    Url::parse(raw)
        .ok()
        .filter(|url| url.scheme() == "https")
        .map(|url| url.to_string())
        .ok_or_else(|| AuthError::oauth("Untrusted verification URI in xAI OAuth response"))
}

fn request_failure(action: &str, response: &OAuthHttpResponse) -> AuthError {
    let text = |name: &str| response.body.get(name).and_then(Value::as_str);
    let detail = [text("error"), text("error_description")]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(": ");
    AuthError::oauth(format!(
        "xAI OAuth {action} failed (HTTP {}){}",
        response.status,
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        }
    ))
}

fn parse_device_code(body: &JsonObject) -> AuthResultValue<XaiDeviceCode> {
    let interval_seconds = body
        .get("interval")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0);
    let verification_uri_complete = match body
        .get("verification_uri_complete")
        .and_then(Value::as_str)
    {
        Some(value) if !value.is_empty() => Some(validate_verification_uri(value)?),
        _ => None,
    };
    Ok(XaiDeviceCode {
        device_code: required_string(body, "device_code")?.into(),
        user_code: required_string(body, "user_code")?.into(),
        verification_uri: validate_verification_uri(required_string(body, "verification_uri")?)?,
        verification_uri_complete,
        interval_seconds,
        expires_in_seconds: positive_number(body, "expires_in")?,
    })
}

fn credentials_from_token_response(
    body: &JsonObject,
    previous_refresh_token: Option<&str>,
) -> AuthResultValue<OAuthCredential> {
    let access = required_string(body, "access_token")?;
    let refresh = match previous_refresh_token {
        Some(previous) if !previous.is_empty() && !body.contains_key("refresh_token") => previous,
        _ => required_string(body, "refresh_token")?,
    };
    let expires_in = if body.contains_key("expires_in") {
        positive_number(body, "expires_in")?
    } else {
        DEFAULT_TOKEN_LIFETIME_SECONDS
    };
    Ok(OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: now_ms() as f64 + expires_in * 1000.0 - REFRESH_SKEW_MS,
        extra: Default::default(),
    })
}

impl XaiOAuth {
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        Self { fetch }
    }

    pub fn system() -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(Arc::new(fetch)))
    }

    async fn post_form(
        &self,
        url: &str,
        fields: &[(&str, &str)],
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthHttpResponse> {
        let request = form_request(
            "POST",
            url,
            headers(&[("accept", "application/json")]),
            fields,
        );
        let reply = send(&*self.fetch, &request, signal, None).await?;
        let body = match reply.json() {
            Ok(Value::Object(map)) => map,
            Ok(_) => JsonObject::new(),
            Err(_) => {
                return Err(AuthError::oauth(format!(
                    "xAI OAuth returned invalid JSON (HTTP {})",
                    reply.status
                )));
            }
        };
        Ok(OAuthHttpResponse {
            ok: reply.ok(),
            status: reply.status,
            body,
        })
    }

    async fn request_device_code(
        &self,
        signal: &CancellationToken,
    ) -> AuthResultValue<XaiDeviceCode> {
        let response = self
            .post_form(
                DEVICE_CODE_URL,
                &[
                    ("client_id", CLIENT_ID),
                    ("scope", SCOPE),
                    ("referrer", "pi"),
                ],
                signal,
            )
            .await?;
        if !response.ok {
            return Err(request_failure("device authorization", &response));
        }
        parse_device_code(&response.body)
    }

    async fn poll_for_tokens(
        &self,
        device: &XaiDeviceCode,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
            interval_seconds: device.interval_seconds,
            expires_in_seconds: Some(device.expires_in_seconds),
            wait_before_first_poll: true,
            signal,
            poll: || async {
                let response = self
                    .post_form(
                        TOKEN_URL,
                        &[
                            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                            ("client_id", CLIENT_ID),
                            ("device_code", &device.device_code),
                        ],
                        signal,
                    )
                    .await?;
                if response.ok {
                    return Ok(OAuthDeviceCodePollResult::Complete(
                        credentials_from_token_response(&response.body, None)?,
                    ));
                }
                Ok(match response.body.get("error").and_then(Value::as_str) {
                    Some("authorization_pending") => OAuthDeviceCodePollResult::Pending,
                    Some("slow_down") => OAuthDeviceCodePollResult::SlowDown {
                        interval_seconds: response.body.get("interval").and_then(Value::as_f64),
                    },
                    Some("access_denied" | "authorization_denied") => {
                        OAuthDeviceCodePollResult::Failed {
                            message: "xAI device authorization was denied".into(),
                        }
                    }
                    Some("expired_token") => OAuthDeviceCodePollResult::Failed {
                        message: "xAI device code expired".into(),
                    },
                    _ => OAuthDeviceCodePollResult::Failed {
                        message: request_failure("device token polling", &response).message,
                    },
                })
            },
        })
        .await
    }
}

impl OAuthAuth for XaiOAuth {
    fn name(&self) -> &str {
        "xAI (Grok/X subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with SuperGrok or X Premium")
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        _options: LoginOptions<'a>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let device = self.request_device_code(signal).await?;
            interaction.notify(AuthEvent::DeviceCode {
                user_code: device.user_code.clone(),
                verification_uri: device
                    .verification_uri_complete
                    .clone()
                    .unwrap_or_else(|| device.verification_uri.clone()),
                open_browser_on_confirm: None,
                copy_code_on_confirm: None,
                interval_seconds: device.interval_seconds,
                expires_in_seconds: Some(device.expires_in_seconds as u64),
            });
            self.poll_for_tokens(&device, signal).await
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            let response = self
                .post_form(
                    TOKEN_URL,
                    &[
                        ("grant_type", "refresh_token"),
                        ("client_id", CLIENT_ID),
                        ("refresh_token", &credential.refresh),
                    ],
                    signal,
                )
                .await?;
            if !response.ok {
                return Err(request_failure("token refresh", &response));
            }
            credentials_from_token_response(&response.body, Some(&credential.refresh))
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
