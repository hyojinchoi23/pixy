use std::collections::HashMap;

use serde::Deserialize;
use url::Url;

use crate::types::{ProviderEnv, StreamError};

const DEFAULT_AZURE_API_VERSION: &str = "v1";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AzureEndpointOptions {
    pub azure_api_version: Option<String>,
    pub azure_resource_name: Option<String>,
    pub azure_base_url: Option<String>,
    pub azure_deployment_name: Option<String>,
}

pub(crate) fn env_value<'a>(env: &'a ProviderEnv, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

fn parse_deployment_name_map(value: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(value) = value else {
        return map;
    };
    for entry in value.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split('=');
        let (Some(model_id), Some(deployment)) = (parts.next(), parts.next()) else {
            continue;
        };
        if model_id.is_empty() || deployment.is_empty() {
            continue;
        }
        map.insert(model_id.trim().to_owned(), deployment.trim().to_owned());
    }
    map
}

pub fn resolve_deployment_name(
    model_id: &str,
    options: &AzureEndpointOptions,
    env: &ProviderEnv,
) -> String {
    if let Some(name) = options
        .azure_deployment_name
        .as_deref()
        .filter(|name| !name.is_empty())
    {
        return name.to_owned();
    }
    parse_deployment_name_map(env_value(env, "AZURE_OPENAI_DEPLOYMENT_NAME_MAP"))
        .get(model_id)
        .filter(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| model_id.to_owned())
}

fn normalize_azure_base_url(base_url: &str) -> Result<String, StreamError> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let mut url = Url::parse(trimmed)
        .map_err(|_| StreamError::new(format!("Invalid Azure OpenAI base URL: {base_url}")))?;
    let host = url.host_str().unwrap_or_default().to_owned();
    let is_azure_host = host.ends_with(".openai.azure.com")
        || host.ends_with(".cognitiveservices.azure.com")
        || host.ends_with(".ai.azure.com");
    let path = url.path().trim_end_matches('/').to_owned();
    if is_azure_host && matches!(path.as_str(), "" | "/openai" | "/openai/v1/responses") {
        url.set_path("/openai/v1");
        url.set_query(None);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub fn resolve_azure_base_url(
    model_base_url: &str,
    options: &AzureEndpointOptions,
    env: &ProviderEnv,
) -> Result<String, StreamError> {
    let configured = options
        .azure_base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or_else(|| {
            env_value(env, "AZURE_OPENAI_BASE_URL")
                .map(str::trim)
                .filter(|url| !url.is_empty())
        });
    let resource_name = options
        .azure_resource_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| env_value(env, "AZURE_OPENAI_RESOURCE_NAME"));
    let resolved = match (configured, resource_name) {
        (Some(url), _) => url.to_owned(),
        (None, Some(resource)) => format!("https://{resource}.openai.azure.com/openai/v1"),
        (None, None) if !model_base_url.is_empty() => model_base_url.to_owned(),
        (None, None) => {
            return Err(StreamError::new(
                "Azure OpenAI base URL is required. Set AZURE_OPENAI_BASE_URL or AZURE_OPENAI_RESOURCE_NAME, or pass azureBaseUrl, azureResourceName, or model.baseUrl.",
            ));
        }
    };
    normalize_azure_base_url(&resolved)
}

pub struct AzureConfig {
    pub base_url: String,
    pub api_version: String,
}

pub fn resolve_azure_config(
    model_base_url: &str,
    options: &AzureEndpointOptions,
    env: &ProviderEnv,
) -> Result<AzureConfig, StreamError> {
    Ok(AzureConfig {
        base_url: resolve_azure_base_url(model_base_url, options, env)?,
        api_version: options
            .azure_api_version
            .as_deref()
            .filter(|version| !version.is_empty())
            .or_else(|| env_value(env, "AZURE_OPENAI_API_VERSION"))
            .unwrap_or(DEFAULT_AZURE_API_VERSION)
            .to_owned(),
    })
}
