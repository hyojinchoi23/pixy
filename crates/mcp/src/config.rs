//! The `mcpServers` configuration shape that MCP clients share, so configurations can be copied between
//! them: stdio servers (`command`, `args`, `env`, `cwd`), Streamable HTTP servers (`url`, `headers`,
//! `oauth`), and `enabled`, `description`, `timeout` and `protocol` for both.
//!
//! Applications add fields of their own: {@link validate_mcp_server_config} keeps fields it does not know
//! for the caller to check afterwards.
//!
//! The shape itself lives in `config_schema.rs`: a JSON Schema the configuration types derive from,
//! whose parts applications compose into published schemas for their config files.

use serde_json::{Map, Value};

pub use crate::config_schema::{
    McpHttpServerConfig, McpOAuthConfig, McpServerConfig, McpStdioServerConfig,
};
use crate::protocol::types::STATELESS_PROTOCOL_VERSION;

/// A validated server entry, tagged with its transport, or why it is invalid. The config is the entry
/// as given: fields the validator does not know are kept, unchecked, for the caller to check.
#[derive(Clone, Debug, PartialEq)]
pub enum McpServerConfigResult {
    Stdio { config: Box<McpStdioServerConfig> },
    Http { config: Box<McpHttpServerConfig> },
    Invalid { error: String },
}

pub type MetadataCallbackCheck<'a> = dyn Fn(Option<&str>) -> Option<String> + 'a;

/// What the application adds to the validation of server entries.
#[derive(Default)]
pub struct McpServerConfigOptions<'a> {
    /// Checks the `oauth.callbackUrl` (None: none configured) of an entry with
    /// `oauth.clientRegistration: "cimd"`: the application's Client ID Metadata Documents must list it.
    /// Returns an error message. Without this check, `"cimd"` is refused.
    pub check_metadata_document_callback: Option<&'a MetadataCallbackCheck<'a>>,
}

fn is_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Validate one entry of the `mcpServers` shape (configuration files are a trust boundary). Server
/// names are letters, digits, `_` and `-`, which tool names and namespaces are built from.
pub fn validate_mcp_server_config(
    name: &str,
    raw: &Value,
    options: &McpServerConfigOptions<'_>,
) -> McpServerConfigResult {
    let invalid = |error: String| McpServerConfigResult::Invalid { error };
    if !is_server_name(name) {
        return invalid(format!(
            "invalid server name \"{name}\" (use letters, digits, \"_\" and \"-\")"
        ));
    }
    let Value::Object(entry) = raw else {
        return invalid(format!("server \"{name}\" must be an object"));
    };
    if let Some(error) = validate_base_fields(entry) {
        return invalid(format!("server \"{name}\": {error}"));
    }
    let kind = entry.get("type");
    let kind_is = |expected: &[&str]| matches!(kind, Some(Value::String(kind)) if expected.contains(&kind.as_str()));
    if kind_is(&["sse"]) {
        return invalid(format!(
            "server \"{name}\": legacy SSE transport is not supported; use the streamable HTTP URL"
        ));
    }
    if let Some(Value::String(url)) = entry.get("url")
        && (kind.is_none() || kind_is(&["http", "streamable-http"]))
    {
        if let Some(error) = validate_http_fields(entry, url, options) {
            return invalid(format!("server \"{name}\": {error}"));
        }
        return match serde_json::from_value(raw.clone()) {
            Ok(config) => McpServerConfigResult::Http {
                config: Box::new(config),
            },
            Err(error) => invalid(format!("server \"{name}\": {error}")),
        };
    }
    if let Some(Value::String(_)) = entry.get("command")
        && (kind.is_none() || kind_is(&["stdio"]))
    {
        if let Some(error) = validate_stdio_fields(entry) {
            return invalid(format!("server \"{name}\": {error}"));
        }
        return match serde_json::from_value(raw.clone()) {
            Ok(config) => McpServerConfigResult::Stdio {
                config: Box::new(config),
            },
            Err(error) => invalid(format!("server \"{name}\": {error}")),
        };
    }
    invalid(format!(
        "server \"{name}\" needs either \"command\" (stdio) or \"url\" (streamable HTTP)"
    ))
}

fn validate_base_fields(entry: &Map<String, Value>) -> Option<String> {
    if entry
        .get("enabled")
        .is_some_and(|enabled| !enabled.is_boolean())
    {
        return Some("enabled must be a boolean".into());
    }
    if let Some(protocol) = entry.get("protocol")
        && protocol.as_str() != Some("auto")
        && protocol.as_str() != Some(STATELESS_PROTOCOL_VERSION)
    {
        return Some(format!(
            "protocol must be \"auto\" or \"{STATELESS_PROTOCOL_VERSION}\""
        ));
    }
    if entry
        .get("description")
        .is_some_and(|description| !description.is_string())
    {
        return Some("description must be a string".into());
    }
    if let Some(timeout) = entry.get("timeout")
        && !timeout.as_f64().is_some_and(|timeout| timeout > 0.0)
    {
        return Some("timeout must be a positive number of seconds".into());
    }
    None
}

fn http_url_ok(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn validate_http_fields(
    entry: &Map<String, Value>,
    url: &str,
    options: &McpServerConfigOptions<'_>,
) -> Option<String> {
    if !http_url_ok(url) {
        return Some("url must be an http or https URL".into());
    }
    if entry
        .get("headers")
        .is_some_and(|headers| !is_string_record(headers))
    {
        return Some("headers must map names to strings".into());
    }
    validate_oauth(entry.get("oauth"), options)
}

fn validate_stdio_fields(entry: &Map<String, Value>) -> Option<String> {
    if let Some(args) = entry.get("args")
        && !args
            .as_array()
            .is_some_and(|args| args.iter().all(Value::is_string))
    {
        return Some("args must be an array of strings".into());
    }
    if entry.get("env").is_some_and(|env| !is_string_record(env)) {
        return Some("env must map names to strings".into());
    }
    if entry.get("cwd").is_some_and(|cwd| !cwd.is_string()) {
        return Some("cwd must be a string".into());
    }
    None
}

fn is_string_record(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.values().all(Value::is_string))
}

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

pub fn validate_oauth(
    value: Option<&Value>,
    options: &McpServerConfigOptions<'_>,
) -> Option<String> {
    let value = value?;
    let Value::Object(value) = value else {
        return Some("oauth must be an object".into());
    };
    if value.get("clientId").is_some_and(|id| !id.is_string()) {
        return Some("oauth.clientId must be a string".into());
    }
    if value
        .get("clientSecret")
        .is_some_and(|secret| !secret.is_string())
    {
        return Some("oauth.clientSecret must be a string".into());
    }
    let port = value.get("callbackPort");
    let port_number = port.and_then(Value::as_f64);
    if let Some(port) = port
        && !port
            .as_f64()
            .is_some_and(|port| port.fract() == 0.0 && (1.0..=65535.0).contains(&port))
    {
        return Some("oauth.callbackPort must be a port number".into());
    }
    if let Some(callback_url) = value.get("callbackUrl") {
        let Some(callback_url) = callback_url
            .as_str()
            .filter(|url| is_loopback_redirect_uri(url))
        else {
            return Some("oauth.callbackUrl must be an http URI on localhost, 127.0.0.1, or [::1] without query or fragment".into());
        };
        let url_port = url::Url::parse(callback_url)
            .ok()
            .and_then(|url| url.port());
        if let (Some(url_port), Some(port)) = (url_port, port_number)
            && f64::from(url_port) != port
        {
            return Some("oauth.callbackUrl and oauth.callbackPort name different ports".into());
        }
    }
    if value.get("scope").is_some_and(|scope| !scope.is_string()) {
        return Some("oauth.scope must be a string".into());
    }
    if let Some(client_name) = value.get("clientName")
        && !client_name
            .as_str()
            .is_some_and(|name| !crate::js::js_trim(name).is_empty())
    {
        return Some("oauth.clientName must be a non-empty string".into());
    }
    let registration = value.get("clientRegistration");
    if let Some(registration) = registration
        && registration.as_str() != Some("auto")
        && registration.as_str() != Some("dcr")
    {
        if registration.as_str() != Some("cimd") {
            return Some("oauth.clientRegistration must be \"auto\", \"dcr\", or \"cimd\"".into());
        }
        if value.contains_key("clientId") || value.contains_key("clientName") {
            return Some(
                "oauth.clientRegistration \"cimd\" cannot be combined with oauth.clientId or oauth.clientName"
                    .into(),
            );
        }
        let Some(check) = options.check_metadata_document_callback else {
            return Some(
                "oauth.clientRegistration \"cimd\" is not supported: there are no Client ID Metadata Documents"
                    .into(),
            );
        };
        if let Some(error) = check(value.get("callbackUrl").and_then(Value::as_str)) {
            return Some(error);
        }
    }
    if let Some(metadata_url) = value.get("authServerMetadataUrl") {
        let url = metadata_url
            .as_str()
            .and_then(|url| url::Url::parse(url).ok());
        let allowed = url.is_some_and(|url| {
            url.scheme() == "https"
                || (url.scheme() == "http"
                    && url
                        .host_str()
                        .is_some_and(|host| LOOPBACK_HOSTS.contains(&host)))
        });
        if !allowed {
            return Some("oauth.authServerMetadataUrl must be an https URL, or http on localhost, 127.0.0.1, or [::1]".into());
        }
    }
    None
}

fn is_loopback_redirect_uri(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host))
        && url.query().is_none_or(str::is_empty)
        && url.fragment().is_none_or(str::is_empty)
}

/// Whether an entry overrides a server defined elsewhere instead of defining one: it has no `command`,
/// `url` or `type`. Applications let a less trusted file (a project's) override a few fields, such as
/// `enabled`, of a server a trusted file defines; which fields is theirs to decide.
pub fn is_mcp_server_override(entry: &Map<String, Value>) -> bool {
    !entry.contains_key("command") && !entry.contains_key("url") && !entry.contains_key("type")
}
