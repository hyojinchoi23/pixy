use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use indexmap::IndexMap;
use rand::Rng;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    types::{Model, ProviderHeaders},
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpHeaders, HttpRequest, HttpResponse},
        identity::{ClientIdentity, UserAgentMode, UserAgentName},
        provider_retry::abortable,
    },
};

use super::{
    BedrockOptions,
    credentials::{
        Context, container_keys, environment_web_identity, imds_default, profile_keys,
        profile_region,
    },
    error::BedrockError,
    request::{Environments, configured_region},
    sigv4::{SigningKeys, SigningRequest, SigningScope, encode_path_segment, sign},
};

const SDK_VERSION: &str = "3.1127.0";
const MAX_ATTEMPTS: u32 = 3;
const SERVICE: &str = "bedrock";

pub(super) struct ClientConfig {
    pub profile: Option<String>,
    pub region: Option<String>,
    pub endpoint: Option<String>,
    pub credentials: Option<SigningKeys>,
    pub token: Option<String>,
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|value| !value.is_empty()).map(str::to_owned)
}

fn arn_region(model_id: &str) -> Option<String> {
    let mut parts = model_id.splitn(5, ':');
    let (Some("arn"), Some(partition), Some("bedrock"), Some(region), Some(_)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    let partition_ok = partition == "aws"
        || partition.strip_prefix("aws-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
    let region_ok = !region.is_empty()
        && region
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (partition_ok && region_ok).then(|| region.to_owned())
}

pub(super) fn standard_endpoint_region(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    let host = url.host_str()?.to_lowercase();
    let rest = host.strip_prefix("bedrock-runtime")?;
    let rest = rest.strip_prefix("-fips").unwrap_or(rest);
    let rest = rest.strip_prefix('.')?;
    let region = rest
        .strip_suffix(".amazonaws.com.cn")
        .or_else(|| rest.strip_suffix(".amazonaws.com"))?;
    (!region.is_empty()
        && region
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    .then(|| region.to_owned())
}

pub(super) fn resolve_client_config(model: &Model, options: &BedrockOptions) -> ClientConfig {
    let env = &Environments::of(options);
    let explicit_profile = non_empty(options.profile.as_deref())
        .or_else(|| non_empty(env.explicit_value("AWS_PROFILE")));
    let ambient_profile = env.value("AWS_PROFILE");
    let configured = configured_region(options);
    let has_ambient_profile = env.session_value("AWS_PROFILE").is_some();
    let endpoint_region = standard_endpoint_region(&model.base_url);
    let use_explicit_endpoint =
        endpoint_region.is_none() || (configured.is_none() && !has_ambient_profile);
    let skip_auth = env.value("AWS_BEDROCK_SKIP_AUTH") == Some("1");
    let bearer = non_empty(options.bearer_token.as_deref())
        .or_else(|| non_empty(options.stream.api_key.as_deref()))
        .or_else(|| non_empty(env.value("AWS_BEARER_TOKEN_BEDROCK")));
    let region = if let Some(region) = arn_region(&model.id) {
        Some(region)
    } else if let Some(region) = configured {
        Some(region)
    } else if let (Some(region), true) = (&endpoint_region, use_explicit_endpoint) {
        Some(region.clone())
    } else if !has_ambient_profile {
        Some("us-east-1".into())
    } else {
        None
    };
    let mut credentials = skip_auth.then(|| SigningKeys {
        access_key_id: "dummy-access-key".into(),
        secret_access_key: "dummy-secret-key".into(),
        session_token: None,
    });
    if !skip_auth
        && explicit_profile.is_none()
        && let (Some(access_key_id), Some(secret_access_key)) = (
            env.value("AWS_ACCESS_KEY_ID"),
            env.value("AWS_SECRET_ACCESS_KEY"),
        )
    {
        credentials = Some(SigningKeys {
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: non_empty(env.value("AWS_SESSION_TOKEN")),
        });
    }
    ClientConfig {
        profile: explicit_profile.or_else(|| ambient_profile.map(str::to_owned)),
        region,
        endpoint: use_explicit_endpoint
            .then(|| non_empty(Some(&model.base_url)))
            .flatten(),
        credentials,
        token: bearer.filter(|_| !skip_auth),
    }
}

pub(super) enum Auth {
    Bearer(String),
    Keys(SigningKeys),
}

pub(super) async fn resolve_auth(
    config: &ClientConfig,
    env: &Environments<'_>,
    fetch: &dyn Fetch,
    signal: Option<&CancellationToken>,
    region: &str,
    resources: &crate::session_resources::SessionResources,
) -> Result<Auth, BedrockError> {
    if let Some(token) = &config.token {
        return Ok(Auth::Bearer(token.clone()));
    }
    if let Some(keys) = &config.credentials {
        return Ok(Auth::Keys(keys.clone()));
    }
    let cx = Context {
        resources,
        env,
        fetch,
        signal,
        region: Some(region),
    };
    if let Some(profile) = &config.profile {
        return profile_keys(&cx, profile)
            .await?
            .map(Auth::Keys)
            .ok_or_else(|| {
                BedrockError::plain(format!(
                    "Could not resolve credentials using profile: [{profile}]"
                ))
            });
    }
    if let Some(keys) = profile_keys(&cx, "default").await? {
        return Ok(Auth::Keys(keys));
    }
    if let Some(keys) = environment_web_identity(&cx).await? {
        return Ok(Auth::Keys(keys));
    }
    if let Some(keys) = container_keys(&cx).await? {
        return Ok(Auth::Keys(keys));
    }
    if let Some(keys) = imds_default(&cx).await {
        return Ok(Auth::Keys(keys));
    }
    Err(BedrockError::plain(
        "Could not load credentials from any providers",
    ))
}

pub(super) struct Target {
    pub url: reqwest::Url,
    pub region: String,
}

pub(super) fn resolve_target(
    config: &ClientConfig,
    env: &Environments<'_>,
) -> Result<Target, BedrockError> {
    let region = config
        .region
        .clone()
        .or_else(|| profile_region(env, config.profile.as_deref()))
        .or_else(|| env.value("AWS_REGION").map(str::to_owned))
        .ok_or_else(|| BedrockError::plain("Region is missing"))?;
    if !crate::utils::credential_http::valid_host_label(&region) {
        return Err(BedrockError::plain(
            "Region not accepted: it must be a valid host label",
        ));
    }
    let endpoint = config.endpoint.clone().unwrap_or_else(|| {
        let suffix = if region.starts_with("cn-") { ".cn" } else { "" };
        format!("https://bedrock-runtime.{region}.amazonaws.com{suffix}")
    });
    let url = reqwest::Url::parse(&endpoint)
        .map_err(|_| BedrockError::plain(format!("Invalid endpoint: {endpoint}")))?;
    Ok(Target { url, region })
}

fn user_agent(identity: &ClientIdentity) -> String {
    let product = match &identity.user_agent {
        Some(UserAgentMode::Named(UserAgentName::Short)) => "pi".to_owned(),
        Some(UserAgentMode::Custom { custom }) => custom.clone(),
        _ => format!("pi/{}", identity.version.as_deref().unwrap_or("1.7.0")),
    };
    format!("aws-sdk-js/{SDK_VERSION} ua/2.1 api/bedrock-runtime#{SDK_VERSION} {product}")
}

fn invocation_id() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn is_reserved_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("x-amz-") || lower == "authorization" || lower == "host"
}

pub(super) fn custom_headers(headers: &ProviderHeaders) -> IndexMap<String, String> {
    let mut merged: IndexMap<String, String> = IndexMap::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        merged.shift_remove(&lower);
        if let Some(value) = value {
            merged.insert(lower, value.clone());
        }
    }
    merged
}

pub(super) struct Call<'a> {
    pub target: &'a Target,
    pub model_id: &'a str,
    pub body: Bytes,
    pub headers: &'a IndexMap<String, String>,
    pub identity: &'a ClientIdentity,
    pub auth: &'a Auth,
    pub fetch: &'a dyn Fetch,
    pub signal: Option<&'a CancellationToken>,
}

fn build_request(
    call: &Call<'_>,
    attempt: u32,
    payload: &Value,
) -> Result<HttpRequest, BedrockError> {
    let base_path = call.target.url.path().trim_end_matches('/');
    let path = format!(
        "{base_path}/model/{}/converse-stream",
        encode_path_segment(call.model_id)
    );
    let mut url = call.target.url.clone();
    url.set_path(&path);
    url.set_query(None);
    let mut headers = HttpHeaders::new();
    headers.insert("content-type".into(), "application/json".into());
    headers.insert("user-agent".into(), user_agent(call.identity));
    headers.insert(
        "x-amz-user-agent".into(),
        format!("aws-sdk-js/{SDK_VERSION}"),
    );
    headers.insert("amz-sdk-invocation-id".into(), invocation_id());
    headers.insert(
        "amz-sdk-request".into(),
        format!("attempt={attempt}; max={MAX_ATTEMPTS}"),
    );
    for (name, value) in call.headers {
        if !is_reserved_header(name) {
            headers.insert(name.clone(), value.clone());
        }
    }
    let headers = match call.auth {
        Auth::Bearer(token) => {
            headers.insert("authorization".into(), format!("Bearer {token}"));
            headers
        }
        Auth::Keys(keys) => {
            let host = match (url.host_str(), url.port()) {
                (Some(host), Some(port)) => format!("{host}:{port}"),
                (Some(host), None) => host.to_owned(),
                _ => String::new(),
            };
            sign(
                &SigningRequest {
                    method: "POST",
                    host: &host,
                    path: url.path(),
                    query: None,
                    headers: &headers,
                    body: &call.body,
                },
                keys,
                &SigningScope {
                    region: &call.target.region,
                    service: SERVICE,
                    now_ms: now_ms(),
                },
            )
            .headers
        }
    };
    Ok(HttpRequest {
        method: "POST".into(),
        url: url.into(),
        headers,
        body: payload.clone(),
        body_bytes: Some(call.body.clone()),
    })
}

fn retry_delay_ms(attempt: u32, throttling: bool) -> u64 {
    let base = if throttling { 500.0 } else { 100.0 };
    let ceiling = (f64::from(2_u32.pow(attempt.min(10))) * base).min(20_000.0);
    (rand::rng().random::<f64>() * ceiling).floor() as u64
}

pub(super) async fn send(call: &Call<'_>, payload: &Value) -> Result<HttpResponse, BedrockError> {
    let mut attempt = 1;
    loop {
        let request = build_request(call, attempt, payload)?;
        let outcome = abortable(call.signal, call.fetch.fetch(&request))
            .await
            .map_err(BedrockError::from)?;
        let error = match outcome {
            Ok(response) if (200..300).contains(&response.info.status) => return Ok(response),
            Ok(mut response) => {
                let mut body = Vec::new();
                if let Some(stream) = &mut response.body {
                    while let Some(chunk) = abortable(call.signal, stream.next())
                        .await
                        .map_err(BedrockError::from)?
                    {
                        match chunk {
                            Ok(chunk) => body.extend_from_slice(&chunk),
                            Err(_) => break,
                        }
                    }
                }
                BedrockError::from_http(response.info.status, &response.info.headers, &body)
            }
            Err(error) => {
                let retryable = error.name.starts_with("APIConnection");
                let mut error = BedrockError::from(error);
                if retryable {
                    error.name = "TimeoutError".into();
                }
                error
            }
        };
        if attempt >= MAX_ATTEMPTS || !error.is_retryable() {
            return Err(error);
        }
        abortable(
            call.signal,
            tokio::time::sleep(Duration::from_millis(retry_delay_ms(
                attempt,
                error.is_throttling(),
            ))),
        )
        .await
        .map_err(BedrockError::from)?;
        attempt += 1;
    }
}
