use serde::Deserialize;

use crate::types::{Model, ProviderHeaders};

use super::openrouter_cost::is_openrouter_target;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientIdentity {
    pub user_agent: Option<UserAgentMode>,
    pub attribution: Option<ClientAttribution>,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum UserAgentMode {
    Named(UserAgentName),
    Custom { custom: String },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserAgentName {
    Short,
    Detailed,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClientAttribution {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub categories: Vec<String>,
}

pub(crate) fn get_identity_headers(model: &Model, identity: &ClientIdentity) -> ProviderHeaders {
    get_identity_headers_for(&model.provider, &model.base_url, identity)
}

pub(crate) fn get_identity_headers_for(
    provider: &str,
    base_url: &str,
    identity: &ClientIdentity,
) -> ProviderHeaders {
    let agent = match &identity.user_agent {
        Some(UserAgentMode::Named(UserAgentName::Short)) => "pi".into(),
        Some(UserAgentMode::Custom { custom }) => custom.clone(),
        _ => format!(
            "pi/{} ({}; rust; {})",
            identity.version.as_deref().unwrap_or("1.7.0"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    };
    let mut headers = ProviderHeaders::from([("user-agent".into(), Some(agent))]);
    if let Some(attribution) = &identity.attribution {
        let url = reqwest::Url::parse(base_url).ok();
        let host = url.as_ref().and_then(reqwest::Url::host_str);
        if is_openrouter_target(provider, base_url) {
            headers.insert("http-referer".into(), Some(attribution.url.clone()));
            headers.insert("x-openrouter-title".into(), Some(attribution.name.clone()));
            if !attribution.categories.is_empty() {
                headers.insert(
                    "x-openrouter-categories".into(),
                    Some(attribution.categories.join(",")),
                );
            }
        } else if provider == "nvidia" || host == Some("integrate.api.nvidia.com") {
            let mut chars = attribution.name.chars();
            let name = chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().to_string() + chars.as_str()
            });
            headers.insert("x-billing-invoke-origin".into(), Some(name));
        } else if matches!(provider, "opencode" | "opencode-go") || host == Some("opencode.ai") {
            headers.insert("x-opencode-client".into(), Some(attribution.name.clone()));
        }
    }
    headers
}

pub fn merge_client_identity(base: &ClientIdentity, overrides: &ClientIdentity) -> ClientIdentity {
    ClientIdentity {
        user_agent: overrides
            .user_agent
            .clone()
            .or_else(|| base.user_agent.clone()),
        attribution: overrides
            .attribution
            .clone()
            .or_else(|| base.attribution.clone()),
        version: overrides.version.clone().or_else(|| base.version.clone()),
    }
}

pub fn get_open_code_session_headers(model: &Model, session_id: Option<&str>) -> ProviderHeaders {
    get_open_code_session_headers_for(&model.provider, &model.base_url, session_id)
}

pub fn get_open_code_session_headers_for(
    provider: &str,
    base_url: &str,
    session_id: Option<&str>,
) -> ProviderHeaders {
    let mut headers = ProviderHeaders::new();
    let Some(session_id) = session_id.filter(|id| !id.is_empty()) else {
        return headers;
    };
    let host = reqwest::Url::parse(base_url).ok();
    let is_opencode = matches!(provider, "opencode" | "opencode-go")
        || host.as_ref().and_then(reqwest::Url::host_str) == Some("opencode.ai");
    if is_opencode {
        headers.insert("x-opencode-session".into(), Some(session_id.into()));
    }
    headers
}
