use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use futures::StreamExt;
use serde_json::{Value, json};

use crate::{
    env_api_keys::{ANTHROPIC_SERVICE_ACCOUNT_ID_ENV, ANTHROPIC_WORKSPACE_ID_ENV},
    providers::{
        anthropic::FEDERATION_REQUIRED,
        registration::{AnthropicKeyAuth, builtin_provider},
    },
    session_resources::SessionResources,
    types::{Model, StreamError, StreamOptions},
    utils::{
        http::{DEFAULT_TIMEOUT_MS, Fetch, HttpHeaders, HttpRequest, build_sdk_url},
        provider_retry::abortable,
    },
};

pub(super) enum RequestAuth {
    ApiKey(String),
    Bearer { token: String, oauth: bool },
    Federated(String),
    Headers,
}

impl RequestAuth {
    pub fn oauth(&self) -> bool {
        matches!(self, Self::Bearer { oauth: true, .. })
    }

    pub fn federated(&self) -> bool {
        matches!(self, Self::Federated(_))
    }

    pub fn apply(&self, headers: &mut HttpHeaders) {
        match self {
            Self::ApiKey(key) => {
                headers.insert("x-api-key".into(), key.clone());
            }
            Self::Bearer { token, .. } | Self::Federated(token) => {
                headers.insert("authorization".into(), format!("Bearer {token}"));
            }
            Self::Headers => {}
        }
    }
}

pub(super) fn request_auth(
    model: &Model,
    options: &StreamOptions,
) -> Result<Option<RequestAuth>, StreamError> {
    if let Some(key) = options.api_key.as_ref().filter(|key| !key.is_empty()) {
        let key_auth = builtin_provider(&model.provider)
            .map_or(AnthropicKeyAuth::ApiKeyOrOAuth, |entry| {
                entry.anthropic_key_auth
            });
        return Ok(Some(match key_auth {
            AnthropicKeyAuth::Bearer => RequestAuth::Bearer {
                token: key.clone(),
                oauth: false,
            },
            AnthropicKeyAuth::ApiKeyOrOAuth if key.contains("sk-ant-oat") => RequestAuth::Bearer {
                token: key.clone(),
                oauth: true,
            },
            AnthropicKeyAuth::ApiKeyOrOAuth => RequestAuth::ApiKey(key.clone()),
        }));
    }
    if has_auth_header(options) {
        return Ok(Some(RequestAuth::Headers));
    }
    if Federation::new(model, options).is_some() {
        return Ok(None);
    }
    Err(StreamError::new(format!(
        "No API key for provider: {}",
        model.provider
    )))
}

pub(super) fn has_auth_header(options: &StreamOptions) -> bool {
    options.headers.iter().any(|(name, value)| {
        ["authorization", "x-api-key", "cf-aig-authorization"]
            .iter()
            .any(|header| name.eq_ignore_ascii_case(header))
            && value.as_ref().is_some_and(|value| !value.trim().is_empty())
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Federation {
    base_url: String,
    rule: String,
    organization: String,
    file: String,
    service_account: Option<String>,
    workspace: Option<String>,
}

pub(crate) struct FederationToken {
    config: Federation,
    fetch: Option<Weak<dyn Fetch>>,
    token: String,
    expires: Instant,
}

impl Federation {
    pub fn new(model: &Model, base: &StreamOptions) -> Option<Self> {
        if !builtin_provider(&model.provider).is_some_and(|entry| entry.anthropic_federation) {
            return None;
        }
        let get = |name: &str| {
            base.env
                .get(name)
                .filter(|value| !value.is_empty())
                .cloned()
        };
        let [rule, organization, file] = FEDERATION_REQUIRED;
        Some(Self {
            base_url: model.base_url.clone(),
            rule: get(rule)?,
            organization: get(organization)?,
            file: get(file)?,
            service_account: get(ANTHROPIC_SERVICE_ACCOUNT_ID_ENV),
            workspace: get(ANTHROPIC_WORKSPACE_ID_ENV),
        })
    }

    pub async fn token(
        &self,
        options: &StreamOptions,
        resources: &SessionResources,
        fetch: &dyn Fetch,
    ) -> Result<String, StreamError> {
        let signal = options.signal.as_ref();
        let mut cached = abortable(signal, resources.anthropic_federation.lock()).await?;
        let fetch_id = options.fetch.as_ref().map(Arc::downgrade);
        if let Some(token) = cached.as_ref()
            && token.config == *self
            && match (&token.fetch, &fetch_id) {
                (None, None) => true,
                (Some(stored), Some(current)) => stored.ptr_eq(current),
                _ => false,
            }
            && token.expires.saturating_duration_since(Instant::now()) > Duration::from_secs(30)
        {
            return Ok(token.token.clone());
        }

        let timeout = Duration::from_millis(options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        let (token, lifetime) =
            abortable(signal, tokio::time::timeout(timeout, self.exchange(fetch)))
                .await?
                .map_err(|_| StreamError::new("Token exchange timed out"))??;
        let now = Instant::now();
        let expires = now.checked_add(lifetime).unwrap_or(now);
        *cached = Some(FederationToken {
            config: self.clone(),
            fetch: fetch_id,
            token: token.clone(),
            expires,
        });
        Ok(token)
    }

    pub async fn invalidate(&self, resources: &SessionResources, current: &str) {
        let mut cached = resources.anthropic_federation.lock().await;
        if cached
            .as_ref()
            .is_some_and(|token| token.config == *self && token.token == current)
        {
            *cached = None;
        }
    }

    async fn exchange(&self, fetch: &dyn Fetch) -> Result<(String, Duration), StreamError> {
        let url = build_sdk_url(&self.base_url, "v1/oauth/token")?;
        let endpoint =
            url::Url::parse(&url).map_err(|_| StreamError::new("Invalid token endpoint"))?;
        if endpoint.scheme() != "https"
            && !(endpoint.scheme() == "http"
                && matches!(
                    endpoint.host_str(),
                    Some("localhost" | "127.0.0.1" | "[::1]")
                ))
        {
            return Err(StreamError::new(
                "Refusing to send credential over a non-HTTPS token endpoint",
            ));
        }
        let file = std::path::PathBuf::from(&self.file);
        if !file.is_absolute() {
            return Err(StreamError::new(
                "Identity token file path must be absolute: relative paths are not resolved against the process working directory",
            ));
        }
        let assertion = tokio::task::spawn_blocking(move || std::fs::read_to_string(file))
            .await
            .map_err(|_| StreamError::new("Failed to read identity token file"))?
            .map_err(|error| {
                StreamError::new(format!("Failed to read identity token file: {error}"))
            })?;
        let assertion = assertion.trim();
        if assertion.is_empty() || assertion.encode_utf16().count() > 16 * 1024 {
            return Err(StreamError::new(
                "Identity token must be nonempty and fit the 16 KiB assertion limit",
            ));
        }
        let mut body = json!({
            "grant_type":"urn:ietf:params:oauth:grant-type:jwt-bearer", "assertion":assertion,
            "federation_rule_id":self.rule,"organization_id":self.organization,
        });
        if let Some(value) = &self.service_account {
            body["service_account_id"] = json!(value);
        }
        if let Some(value) = &self.workspace {
            body["workspace_id"] = json!(value);
        }
        let mut response = fetch
            .fetch(&HttpRequest {
                method: "POST".into(),
                url,
                headers: HttpHeaders::from([
                    ("content-type".into(), "application/json".into()),
                    (
                        "anthropic-beta".into(),
                        "oauth-2025-04-20,oidc-federation-2026-04-01".into(),
                    ),
                ]),
                body,
                body_bytes: None,
            })
            .await
            .map_err(|_| StreamError::new("Failed to reach Anthropic token endpoint"))?;
        if !(200..300).contains(&response.info.status) {
            return Err(StreamError::new(format!(
                "Token exchange failed with status {}",
                response.info.status
            )));
        }
        let mut bytes = Vec::new();
        if let Some(body) = &mut response.body {
            while let Some(chunk) = body.next().await {
                let chunk = chunk
                    .map_err(|_| StreamError::new("Failed to read token exchange response"))?;
                if chunk.len() > (1024 * 1024usize).saturating_sub(bytes.len()) {
                    return Err(StreamError::new("Token exchange response exceeded 1 MiB"));
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| StreamError::new("Token endpoint returned a non-JSON response"))?;
        let token = value["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| StreamError::new("Token endpoint response missing access_token"))?;
        if value["token_type"]
            .as_str()
            .is_some_and(|value| !value.is_empty() && !value.eq_ignore_ascii_case("bearer"))
        {
            return Err(StreamError::new(
                "Token endpoint returned an unsupported token_type",
            ));
        }
        let lifetime = value["expires_in"]
            .as_f64()
            .or_else(|| {
                value["expires_in"]
                    .as_str()
                    .and_then(|value| value.parse().ok())
            })
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .ok_or_else(|| StreamError::new("Token endpoint response missing valid expires_in"))?;
        Ok((token.into(), lifetime))
    }
}
