use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::utils::http::{Fetch, HttpHeaders, HttpRequest, ReqwestFetch};

use super::{
    device_code::{
        OAuthDeviceCodePollOptions, OAuthDeviceCodePollResult, abortable_sleep,
        poll_oauth_device_code_flow,
    },
    http::{HttpReply, form_request, get_request, headers, json_request, send, trusted_url_string},
};
use crate::auth::{
    helpers::cancelable,
    types::{
        AuthError, AuthErrorKind, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
        AuthResultValue, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, check_cancelled,
    },
};

const CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const USER_AGENT: &str = "GitHubCopilotChat/0.35.0";
const COPILOT_HEADERS: [(&str, &str); 4] = [
    ("user-agent", USER_AGENT),
    ("editor-version", "vscode/1.107.0"),
    ("editor-plugin-version", "copilot-chat/0.35.0"),
    ("copilot-integration-id", "vscode-chat"),
];
const COPILOT_API_VERSION: &str = "2026-06-01";
const INDIVIDUAL_BASE_URL: &str = "https://api.individual.githubcopilot.com";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const EXPIRY_MARGIN_MS: f64 = 5.0 * 60.0 * 1000.0;

type KnownModel = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub struct GitHubCopilotOAuth {
    fetch: Arc<dyn Fetch>,
    is_known_model: KnownModel,
}

#[derive(Clone, Copy)]
struct RetryPolicy {
    max_retries: u32,
    max_elapsed: Duration,
}

struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: Option<f64>,
    expires_in: f64,
}

struct ModelCatalog {
    available_model_ids: Vec<String>,
    classifier_model_ids: Vec<String>,
    policy_model_ids: Vec<String>,
}

pub fn normalize_domain(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = if trimmed.contains("://") {
        Url::parse(trimmed)
    } else {
        Url::parse(&format!("https://{trimmed}"))
    };
    url.ok()?.host_str().map(str::to_owned)
}

fn base_url_from_token(token: &str) -> Option<String> {
    let host = token
        .match_indices("proxy-ep=")
        .map(|(index, marker)| {
            token[index + marker.len()..]
                .split(';')
                .next()
                .unwrap_or_default()
        })
        .find(|host| !host.is_empty())?;
    let api_host = match host.strip_prefix("proxy.") {
        Some(rest) => format!("api.{rest}"),
        None => host.to_owned(),
    };
    Some(format!("https://{api_host}"))
}

pub fn github_copilot_base_url(token: Option<&str>, enterprise_domain: Option<&str>) -> String {
    if let Some(url) = token
        .filter(|token| !token.is_empty())
        .and_then(base_url_from_token)
    {
        return url;
    }
    match enterprise_domain.filter(|domain| !domain.is_empty()) {
        Some(domain) => format!("https://copilot-api.{domain}"),
        None => INDIVIDUAL_BASE_URL.into(),
    }
}

fn js_parse_float(value: &str) -> Option<f64> {
    let text = value.trim_start();
    let bytes = text.as_bytes();
    let mut end = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end += 1;
    }
    if text[end..].starts_with("Infinity") {
        let infinity = if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        return Some(infinity);
    }
    let digits_start = end;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    let mut digit_count = end - digits_start;
    if bytes.get(end) == Some(&b'.') {
        let fraction_start = end + 1;
        let mut fraction_end = fraction_start;
        while bytes.get(fraction_end).is_some_and(u8::is_ascii_digit) {
            fraction_end += 1;
        }
        digit_count += fraction_end - fraction_start;
        if digit_count > 0 {
            end = fraction_end;
        }
    }
    if digit_count == 0 {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let exponent_digits = exponent;
        while bytes.get(exponent).is_some_and(u8::is_ascii_digit) {
            exponent += 1;
        }
        if exponent > exponent_digits {
            end = exponent;
        }
    }
    text[..end].parse().ok()
}

fn retry_after_delay_ms(value: &str) -> f64 {
    if let Some(seconds) = js_parse_float(value) {
        return seconds * 1000.0;
    }
    match httpdate::parse_http_date(value) {
        Ok(date) => {
            let now = SystemTime::now();
            match date.duration_since(now) {
                Ok(ahead) => ahead.as_secs_f64() * 1000.0,
                Err(behind) => -(behind.duration().as_secs_f64() * 1000.0),
            }
        }
        Err(_) => f64::NAN,
    }
}

fn parse_model_catalog(
    raw: &Value,
    allow_policy_fallback: bool,
    is_known_model: &dyn Fn(&str) -> bool,
) -> AuthResultValue<ModelCatalog> {
    let Some(data) = raw.get("data").and_then(Value::as_array) else {
        return Err(AuthError::oauth("Invalid Copilot models response"));
    };
    struct Account<'a> {
        id: &'a str,
        decisions: bool,
        picker_enabled: bool,
        policy_state: Option<&'a str>,
    }
    let accounts: Vec<Account> = data
        .iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?;
            let capabilities = item.get("capabilities").filter(|value| value.is_object());
            let supports = capabilities
                .and_then(|value| value.get("supports"))
                .filter(|value| value.is_object());
            if supports.and_then(|value| value.get("tool_calls")) == Some(&Value::Bool(false)) {
                return None;
            }
            Some(Account {
                id,
                decisions: capabilities
                    .and_then(|value| value.get("type"))
                    .and_then(Value::as_str)
                    == Some("decisions"),
                picker_enabled: item.get("model_picker_enabled") == Some(&Value::Bool(true)),
                policy_state: item
                    .get("policy")
                    .filter(|value| value.is_object())
                    .and_then(|value| value.get("state"))
                    .and_then(Value::as_str),
            })
        })
        .collect();
    let ids = |keep: &dyn Fn(&Account) -> bool| -> Vec<String> {
        accounts
            .iter()
            .filter(|account| keep(account))
            .map(|account| account.id.to_owned())
            .collect()
    };
    let classifier_model_ids =
        ids(&|account| account.decisions && account.policy_state != Some("disabled"));
    let picker_model_ids =
        ids(&|account| account.picker_enabled && account.policy_state != Some("disabled"));
    let use_policy_fallback = allow_policy_fallback && picker_model_ids.is_empty();
    let available_model_ids = if !picker_model_ids.is_empty() || !allow_policy_fallback {
        picker_model_ids
    } else {
        ids(&|account| account.policy_state == Some("enabled"))
    };
    let policy_model_ids = ids(&|account| {
        account.policy_state == Some("unconfigured")
            && is_known_model(account.id)
            && (account.picker_enabled || use_policy_fallback)
    });
    Ok(ModelCatalog {
        available_model_ids,
        classifier_model_ids,
        policy_model_ids,
    })
}

fn string_array(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

fn with_model_ids(
    mut credential: OAuthCredential,
    available: &[String],
    classifier: &[String],
) -> OAuthCredential {
    credential
        .extra
        .insert("availableModelIds".into(), string_array(available));
    credential.extra.insert(
        "availableClassifierModelIds".into(),
        string_array(classifier),
    );
    credential
}

fn copilot_enterprise_domain(credential: &OAuthCredential) -> Option<String> {
    let url = credential.extra.get("enterpriseUrl")?.as_str()?;
    if url.is_empty() {
        return None;
    }
    normalize_domain(url)
}

fn failure(reply: &HttpReply) -> AuthError {
    AuthError::oauth(format!(
        "{} {}: {}",
        reply.status,
        reply.status_text(),
        reply.body
    ))
}

fn copilot_headers(extra: &[(&str, &str)]) -> HttpHeaders {
    let mut map = headers(&COPILOT_HEADERS);
    map.extend(headers(extra));
    map
}

impl GitHubCopilotOAuth {
    pub fn new(fetch: Arc<dyn Fetch>, is_known_model: KnownModel) -> Self {
        Self {
            fetch,
            is_known_model,
        }
    }

    pub fn system(is_known_model: KnownModel) -> AuthResultValue<Self> {
        let fetch = ReqwestFetch::new().map_err(|error| {
            AuthError::with_cause(AuthErrorKind::OAuth, error.message.clone(), error)
        })?;
        Ok(Self::new(Arc::new(fetch), is_known_model))
    }

    async fn fetch_with_rate_limit_retry(
        &self,
        request: &HttpRequest,
        signal: &CancellationToken,
        policy: RetryPolicy,
    ) -> AuthResultValue<HttpReply> {
        let budget = (policy.max_retries > 0 && !policy.max_elapsed.is_zero())
            .then(|| Instant::now() + policy.max_elapsed);
        let mut retry = 0u32;
        loop {
            let now = Instant::now();
            let mut limit = REQUEST_TIMEOUT;
            if let Some(deadline) = budget {
                limit = limit.min(deadline.saturating_duration_since(now));
            }
            let reply = send(&*self.fetch, request, signal, Some(limit)).await?;
            if reply.status != 429 || retry == policy.max_retries {
                return Ok(reply);
            }
            let mut delay_ms = 500.0 * 2f64.powi(retry as i32);
            if let Some(retry_after) = reply
                .header("retry-after")
                .filter(|value| !value.is_empty())
            {
                delay_ms = retry_after_delay_ms(retry_after);
                if !delay_ms.is_finite() {
                    return Ok(reply);
                }
            }
            delay_ms = delay_ms.max(0.0);
            if let Some(deadline) = budget
                && delay_ms
                    >= deadline
                        .saturating_duration_since(Instant::now())
                        .as_secs_f64()
                        * 1000.0
            {
                return Ok(reply);
            }
            let delay = Duration::try_from_secs_f64(delay_ms / 1000.0).unwrap_or(Duration::MAX);
            abortable_sleep(delay, signal).await?;
            retry += 1;
        }
    }

    async fn fetch_json(
        &self,
        request: &HttpRequest,
        signal: &CancellationToken,
    ) -> AuthResultValue<Value> {
        let reply = send(&*self.fetch, request, signal, None).await?;
        if !reply.ok() {
            return Err(failure(&reply));
        }
        reply
            .json()
            .map_err(|error| AuthError::oauth(error.to_string()))
    }

    async fn fetch_models(
        &self,
        copilot_token: &str,
        enterprise_domain: Option<&str>,
        signal: &CancellationToken,
        policy: RetryPolicy,
    ) -> AuthResultValue<ModelCatalog> {
        let base_url = github_copilot_base_url(Some(copilot_token), enterprise_domain);
        let allow_policy_fallback = base_url == INDIVIDUAL_BASE_URL;
        let request = get_request(
            &format!("{base_url}/models"),
            copilot_headers(&[
                ("accept", "application/json"),
                ("authorization", &format!("Bearer {copilot_token}")),
                ("x-github-api-version", COPILOT_API_VERSION),
            ]),
        );
        let reply = self
            .fetch_with_rate_limit_retry(&request, signal, policy)
            .await?;
        if !reply.ok() {
            return Err(failure(&reply));
        }
        let raw = reply
            .json()
            .map_err(|error| AuthError::oauth(error.to_string()))?;
        parse_model_catalog(&raw, allow_policy_fallback, &*self.is_known_model)
    }

    async fn start_device_flow(
        &self,
        domain: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<DeviceCode> {
        let request = form_request(
            "POST",
            &format!("https://{domain}/login/device/code"),
            headers(&[("accept", "application/json"), ("user-agent", USER_AGENT)]),
            &[("client_id", CLIENT_ID), ("scope", "read:user")],
        );
        let data = self.fetch_json(&request, signal).await?;
        if !data.is_object() {
            return Err(AuthError::oauth("Invalid device code response"));
        }
        let text = |name: &str| data.get(name).and_then(Value::as_str);
        let interval = match data.get("interval") {
            None => Some(None),
            Some(value) => value.as_f64().map(Some),
        };
        let (
            Some(device_code),
            Some(user_code),
            Some(verification_uri),
            Some(interval),
            Some(expires_in),
        ) = (
            text("device_code"),
            text("user_code"),
            text("verification_uri"),
            interval,
            data.get("expires_in").and_then(Value::as_f64),
        )
        else {
            return Err(AuthError::oauth("Invalid device code response fields"));
        };
        let verification_uri = trusted_url_string(Some(&Value::String(verification_uri.into())))
            .ok_or_else(|| {
                AuthError::oauth("Untrusted verification_uri in device code response")
            })?;
        Ok(DeviceCode {
            device_code: device_code.into(),
            user_code: user_code.into(),
            verification_uri,
            interval,
            expires_in,
        })
    }

    async fn poll_for_access_token(
        &self,
        domain: &str,
        device: &DeviceCode,
        signal: &CancellationToken,
    ) -> AuthResultValue<String> {
        poll_oauth_device_code_flow(OAuthDeviceCodePollOptions {
            interval_seconds: device.interval,
            expires_in_seconds: Some(device.expires_in),
            wait_before_first_poll: true,
            signal,
            poll: || async {
                let request = form_request(
                    "POST",
                    &format!("https://{domain}/login/oauth/access_token"),
                    headers(&[("accept", "application/json"), ("user-agent", USER_AGENT)]),
                    &[
                        ("client_id", CLIENT_ID),
                        ("device_code", &device.device_code),
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ],
                );
                let raw = self.fetch_json(&request, signal).await?;
                if let Some(token) = raw.get("access_token").and_then(Value::as_str) {
                    return Ok(OAuthDeviceCodePollResult::Complete(token.to_owned()));
                }
                if let Some(error) = raw.get("error").and_then(Value::as_str) {
                    return Ok(match error {
                        "authorization_pending" => OAuthDeviceCodePollResult::Pending,
                        "slow_down" => OAuthDeviceCodePollResult::SlowDown {
                            interval_seconds: raw.get("interval").and_then(Value::as_f64),
                        },
                        _ => {
                            let suffix = raw
                                .get("error_description")
                                .and_then(Value::as_str)
                                .filter(|description| !description.is_empty())
                                .map_or_else(String::new, |description| format!(": {description}"));
                            OAuthDeviceCodePollResult::Failed {
                                message: format!("Device flow failed: {error}{suffix}"),
                            }
                        }
                    });
                }
                Ok(OAuthDeviceCodePollResult::Failed {
                    message: "Invalid device token response".into(),
                })
            },
        })
        .await
    }

    async fn refresh_access_token(
        &self,
        refresh_token: &str,
        enterprise_domain: Option<&str>,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let domain = enterprise_domain
            .filter(|domain| !domain.is_empty())
            .unwrap_or("github.com");
        let request = get_request(
            &format!("https://api.{domain}/copilot_internal/v2/token"),
            copilot_headers(&[
                ("accept", "application/json"),
                ("authorization", &format!("Bearer {refresh_token}")),
            ]),
        );
        let raw = self.fetch_json(&request, signal).await?;
        if !raw.is_object() {
            return Err(AuthError::oauth("Invalid Copilot token response"));
        }
        let (Some(token), Some(expires_at)) = (
            raw.get("token").and_then(Value::as_str),
            raw.get("expires_at").and_then(Value::as_f64),
        ) else {
            return Err(AuthError::oauth("Invalid Copilot token response fields"));
        };
        let mut extra = Map::new();
        if let Some(domain) = enterprise_domain {
            extra.insert("enterpriseUrl".into(), Value::String(domain.into()));
        }
        Ok(OAuthCredential {
            refresh: refresh_token.into(),
            access: token.into(),
            expires: expires_at * 1000.0 - EXPIRY_MARGIN_MS,
            extra,
        })
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        enterprise_domain: Option<&str>,
        signal: &CancellationToken,
    ) -> AuthResultValue<OAuthCredential> {
        let credential = self
            .refresh_access_token(refresh_token, enterprise_domain, signal)
            .await?;
        let catalog = self
            .fetch_models(
                &credential.access,
                enterprise_domain,
                signal,
                RetryPolicy {
                    max_retries: 0,
                    max_elapsed: Duration::ZERO,
                },
            )
            .await?;
        Ok(with_model_ids(
            credential,
            &catalog.available_model_ids,
            &catalog.classifier_model_ids,
        ))
    }

    async fn enable_model(
        &self,
        token: &str,
        model_id: &str,
        enterprise_domain: Option<&str>,
        signal: &CancellationToken,
    ) -> AuthResultValue<bool> {
        let base_url = github_copilot_base_url(Some(token), enterprise_domain);
        let request = json_request(
            "POST",
            &format!("{base_url}/models/{model_id}/policy"),
            copilot_headers(&[
                ("authorization", &format!("Bearer {token}")),
                ("openai-intent", "chat-policy"),
                ("x-interaction-type", "chat-policy"),
            ]),
            json!({ "state": "enabled" }),
        );
        let reply = match self
            .fetch_with_rate_limit_retry(
                &request,
                signal,
                RetryPolicy {
                    max_retries: 2,
                    max_elapsed: Duration::from_millis(5000),
                },
            )
            .await
        {
            Ok(reply) => reply,
            Err(error) => {
                if signal.is_cancelled() {
                    return Err(error);
                }
                return Ok(false);
            }
        };
        if reply.status == 429 {
            return Err(failure(&reply));
        }
        Ok(reply.ok())
    }

    async fn enable_models(
        &self,
        token: &str,
        model_ids: &[String],
        enterprise_domain: Option<&str>,
        signal: &CancellationToken,
    ) -> AuthResultValue<Vec<String>> {
        let mut enabled = Vec::new();
        for model_id in model_ids {
            match self
                .enable_model(token, model_id, enterprise_domain, signal)
                .await
            {
                Ok(true) => enabled.push(model_id.clone()),
                Ok(false) => {}
                Err(error) => {
                    if signal.is_cancelled() {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        Ok(enabled)
    }
}

impl OAuthAuth for GitHubCopilotOAuth {
    fn name(&self) -> &str {
        "GitHub Copilot"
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
            let input = cancelable(
                signal,
                interaction.prompt(
                    AuthPrompt::Text {
                        message: "GitHub Enterprise URL/domain (blank for github.com)".into(),
                        placeholder: Some("company.ghe.com".into()),
                    },
                    signal.clone(),
                ),
            )
            .await?;
            check_cancelled(signal)?;
            let enterprise_domain = normalize_domain(&input);
            if !input.trim().is_empty() && enterprise_domain.is_none() {
                return Err(AuthError::oauth("Invalid GitHub Enterprise URL/domain"));
            }
            let domain = enterprise_domain.as_deref().unwrap_or("github.com");
            let device = self.start_device_flow(domain, signal).await?;
            interaction.notify(AuthEvent::DeviceCode {
                user_code: device.user_code.clone(),
                verification_uri: device.verification_uri.clone(),
                open_browser_on_confirm: None,
                copy_code_on_confirm: None,
                interval_seconds: device.interval,
                expires_in_seconds: Some(device.expires_in as u64),
            });
            let github_access_token = self.poll_for_access_token(domain, &device, signal).await?;
            let credential = self
                .refresh_access_token(&github_access_token, enterprise_domain.as_deref(), signal)
                .await?;
            let catalog = self
                .fetch_models(
                    &credential.access,
                    enterprise_domain.as_deref(),
                    signal,
                    RetryPolicy {
                        max_retries: 2,
                        max_elapsed: Duration::from_millis(5000),
                    },
                )
                .await?;
            let mut enabled = Vec::new();
            if !catalog.policy_model_ids.is_empty() {
                interaction.notify(AuthEvent::Progress {
                    message: "Enabling models...".into(),
                });
                enabled = self
                    .enable_models(
                        &credential.access,
                        &catalog.policy_model_ids,
                        enterprise_domain.as_deref(),
                        signal,
                    )
                    .await?;
            }
            let mut available = catalog.available_model_ids.clone();
            for id in enabled {
                if !available.contains(&id) {
                    available.push(id);
                }
            }
            Ok(with_model_ids(
                credential,
                &available,
                &catalog.classifier_model_ids,
            ))
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.refresh_token(
                &credential.refresh,
                copilot_enterprise_domain(credential).as_deref(),
                signal,
            )
            .await
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                base_url: Some(github_copilot_base_url(
                    Some(&credential.access),
                    copilot_enterprise_domain(credential).as_deref(),
                )),
                ..Default::default()
            })
        })
    }
}
