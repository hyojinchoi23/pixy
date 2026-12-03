use std::{collections::HashSet, sync::Arc};

use regex::Regex;

pub type ToolNameMatcher = Arc<dyn Fn(&str) -> bool + Send + Sync>;

const MCP_RESOURCE_TOOLS: [&str; 3] = [
    "list_mcp_resources",
    "list_mcp_resource_templates",
    "read_mcp_resource",
];

fn tool_pattern_regex(pattern: &str) -> Regex {
    let source = pattern
        .split('*')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(".*");
    Regex::new(&format!("^{source}$"))
        .expect("INFALLIBLE: escaped parts joined by .* form a valid pattern")
}

pub fn create_tool_name_matcher(entries: &[String]) -> ToolNameMatcher {
    let names: HashSet<String> = entries
        .iter()
        .filter(|entry| !entry.contains('*'))
        .cloned()
        .collect();
    let patterns: Vec<Regex> = entries
        .iter()
        .filter(|entry| entry.contains('*'))
        .map(|entry| tool_pattern_regex(entry))
        .collect();
    Arc::new(move |name| {
        names.contains(name) || patterns.iter().any(|pattern| pattern.is_match(name))
    })
}

pub fn is_mcp_tool_name(name: &str) -> bool {
    name.starts_with("mcp__") || MCP_RESOURCE_TOOLS.contains(&name)
}

pub use pixy_mcp::config::McpServerConfig;
use pixy_mcp::config::{
    McpServerConfigOptions, McpServerConfigResult,
    validate_mcp_server_config as validate_shared_fields,
};
use serde_json::{Map, Value};
use url::Url;

pub const LIST_MCP_RESOURCES_TOOL: &str = "list_mcp_resources";
pub const LIST_MCP_RESOURCE_TEMPLATES_TOOL: &str = "list_mcp_resource_templates";
pub const READ_MCP_RESOURCE_TOOL: &str = "read_mcp_resource";

pub const MCP_EXPOSURES: [&str; 4] = ["codemode", "deferred", "direct", "hidden"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McpExposure {
    Codemode,
    Deferred,
    Direct,
    Hidden,
}

impl McpExposure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codemode => "codemode",
            Self::Deferred => "deferred",
            Self::Direct => "direct",
            Self::Hidden => "hidden",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "codemode" => Some(Self::Codemode),
            "deferred" => Some(Self::Deferred),
            "direct" => Some(Self::Direct),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }
}

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

pub fn is_client_metadata_document_callback(callback_url: Option<&str>) -> bool {
    let Some(callback_url) = callback_url else {
        return true;
    };
    Url::parse(callback_url)
        .is_ok_and(|url| url.host_str() != Some("[::1]") && url.path() == "/callback")
}

fn resolve_exposure_alias(value: &Value) -> Value {
    if value == "codemode-deferred" {
        Value::String("codemode".into())
    } else {
        value.clone()
    }
}

fn resolve_exposure_aliases(entry: &Map<String, Value>) -> Map<String, Value> {
    let mut resolved = entry.clone();
    if let Some(exposure) = entry.get("exposure") {
        resolved.insert("exposure".into(), resolve_exposure_alias(exposure));
    }
    if let Some(Value::Object(overrides)) = entry.get("toolExposure") {
        let overrides = overrides
            .iter()
            .map(|(tool, value)| (tool.clone(), resolve_exposure_alias(value)))
            .collect();
        resolved.insert("toolExposure".into(), Value::Object(overrides));
    }
    resolved
}

fn is_exposure(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|value| McpExposure::parse(value).is_some())
}

fn exposure_list() -> String {
    MCP_EXPOSURES
        .iter()
        .map(|value| format!("\"{value}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn check_exposures(entry: &Map<String, Value>) -> Option<String> {
    if let Some(exposure) = entry.get("exposure")
        && !is_exposure(exposure)
    {
        return Some(format!("exposure must be one of {}", exposure_list()));
    }
    if let Some(overrides) = entry.get("toolExposure") {
        let Value::Object(overrides) = overrides else {
            return Some("toolExposure must map tool names to exposures".into());
        };
        for (tool, value) in overrides {
            if !is_exposure(value) {
                return Some(format!(
                    "toolExposure \"{tool}\" must be one of {}",
                    exposure_list()
                ));
            }
        }
    }
    None
}

fn check_auth(auth: Option<&Value>, url: &str) -> Option<String> {
    let auth = auth?;
    let provider = auth.get("provider").and_then(Value::as_str);
    if !auth.is_object() || provider.is_none_or(str::is_empty) {
        return Some("auth.provider must be a provider name".into());
    }
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        && !parsed
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host))
    {
        return Some(
            "auth requires an https URL, or http on localhost, 127.0.0.1, or [::1]".into(),
        );
    }
    None
}

pub fn validate_mcp_server_config(name: &str, raw: &Value) -> Result<McpServerConfig, String> {
    let resolved = match raw {
        Value::Object(entry) => Value::Object(resolve_exposure_aliases(entry)),
        other => other.clone(),
    };
    let check_callback = |callback_url: Option<&str>| {
        (!is_client_metadata_document_callback(callback_url)).then(|| {
            "oauth.clientRegistration \"cimd\" requires oauth.callbackUrl on localhost or 127.0.0.1 with path /callback".to_owned()
        })
    };
    let options = McpServerConfigOptions {
        check_metadata_document_callback: Some(&check_callback),
    };
    let result = validate_shared_fields(name, &resolved, &options);
    let entry = resolved.as_object().cloned().unwrap_or_default();
    let (config, url) = match result {
        McpServerConfigResult::Invalid { error } => return Err(error),
        McpServerConfigResult::Stdio { config } => (McpServerConfig::Stdio(config), None),
        McpServerConfigResult::Http { config } => {
            let url = config.url.clone();
            (McpServerConfig::Http(config), Some(url))
        }
    };
    let error =
        check_exposures(&entry).or_else(|| url.and_then(|url| check_auth(entry.get("auth"), &url)));
    match error {
        Some(error) => Err(format!("server \"{name}\": {error}")),
        None => Ok(config),
    }
}

pub fn mcp_config_extra(config: &McpServerConfig) -> &Map<String, Value> {
    match config {
        McpServerConfig::Stdio(config) => &config.extra,
        McpServerConfig::Http(config) => &config.extra,
    }
}

pub fn mcp_config_exposure(config: &McpServerConfig) -> Option<McpExposure> {
    mcp_config_extra(config)
        .get("exposure")
        .and_then(Value::as_str)
        .and_then(McpExposure::parse)
}

pub fn mcp_config_tool_exposure(config: &McpServerConfig) -> Vec<(String, McpExposure)> {
    mcp_config_extra(config)
        .get("toolExposure")
        .and_then(Value::as_object)
        .map(|overrides| {
            overrides
                .iter()
                .filter_map(|(tool, value)| {
                    Some((tool.clone(), McpExposure::parse(value.as_str()?)?))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn get_mcp_tool_exposure(config: &McpServerConfig, tool_name: &str) -> McpExposure {
    let overrides = mcp_config_tool_exposure(config);
    if let Some((_, exposure)) = overrides.iter().find(|(tool, _)| tool == tool_name) {
        return *exposure;
    }
    for (pattern, exposure) in &overrides {
        if pattern.contains('*') && tool_pattern_regex(pattern).is_match(tool_name) {
            return *exposure;
        }
    }
    mcp_config_exposure(config).unwrap_or(McpExposure::Codemode)
}
