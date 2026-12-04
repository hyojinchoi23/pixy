use indexmap::IndexMap;
use pixy_mcp::config::{McpServerConfigOptions, validate_oauth};
use serde_json::{Map, Value};
use url::Url;

use super::RegisteredMcpServer;

pub(super) fn check_owner(
    servers: &IndexMap<String, RegisteredMcpServer>,
    server: &RegisteredMcpServer,
) -> Result<(), String> {
    let name = &server.name;
    if let Some(existing) = servers.get(name)
        && existing.extension_path != server.extension_path
    {
        return Err(format!(
            "MCP server \"{name}\" is already registered by extension \"{}\"",
            existing.extension_path.display()
        ));
    }
    let namespace = name.replace('-', "_");
    if let Some(clash) = servers
        .keys()
        .find(|other| *other != name && other.replace('-', "_") == namespace)
    {
        return Err(format!(
            "MCP server \"{name}\" conflicts with registered server \"{clash}\""
        ));
    }
    Ok(())
}

pub(super) fn validate(name: &str, raw: Value) -> Result<Map<String, Value>, String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(format!(
            "invalid server name \"{name}\" (use letters, digits, \"_\" and \"-\")"
        ));
    }
    let Value::Object(mut config) = raw else {
        return Err(format!("server \"{name}\" must be an object"));
    };
    validate_fields(&mut config).map_err(|error| format!("server \"{name}\": {error}"))?;
    Ok(config)
}

fn validate_fields(config: &mut Map<String, Value>) -> Result<(), String> {
    field(config, "enabled", Value::is_boolean, "a boolean")?;
    field(
        config,
        "protocol",
        |value| matches!(value.as_str(), Some("auto" | "2026-07-28")),
        "\"auto\" or \"2026-07-28\"",
    )?;
    field(config, "description", Value::is_string, "a string")?;
    field(
        config,
        "timeout",
        |value| value.as_f64().is_some_and(|value| value > 0.0),
        "a positive number of seconds",
    )?;

    let transport = config.get("type");
    if transport.is_some_and(|kind| kind == "sse") {
        return Err("legacy SSE transport is not supported; use the streamable HTTP URL".into());
    }
    let url = if let Some(url) = config.get("url").and_then(Value::as_str)
        && transport.is_none_or(|kind| kind == "http" || kind == "streamable-http")
    {
        let url = Url::parse(url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or("url must be an http or https URL")?;
        string_map(config, "headers")?;
        if let Some(error) = validate_oauth(config.get("oauth"), &McpServerConfigOptions::default())
        {
            return Err(error);
        }
        Some(url)
    } else if config.get("command").is_some_and(Value::is_string)
        && transport.is_none_or(|kind| kind == "stdio")
    {
        field(
            config,
            "args",
            |value| {
                value
                    .as_array()
                    .is_some_and(|args| args.iter().all(Value::is_string))
            },
            "an array of strings",
        )?;
        string_map(config, "env")?;
        field(config, "cwd", Value::is_string, "a string")?;
        None
    } else {
        return Err("needs either \"command\" (stdio) or \"url\" (streamable HTTP)".into());
    };
    if let Some(exposure) = config.get_mut("exposure")
        && !normalize_exposure(exposure)
    {
        return Err(format!("exposure must be one of {EXPOSURES}"));
    }
    if let Some(overrides) = config.get_mut("toolExposure") {
        let overrides = overrides
            .as_object_mut()
            .ok_or("toolExposure must map tool names to exposures")?;
        for (tool, exposure) in overrides {
            if !normalize_exposure(exposure) {
                return Err(format!(
                    "toolExposure \"{tool}\" must be one of {EXPOSURES}"
                ));
            }
        }
    }
    if let (Some(url), Some(auth)) = (url, config.get("auth")) {
        if auth
            .get("provider")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err("auth.provider must be a provider name".into());
        }
        if !is_secure_or_loopback(&url) {
            return Err(
                "auth requires an https URL, or http on localhost, 127.0.0.1, or [::1]".into(),
            );
        }
    }
    Ok(())
}

const EXPOSURES: &str = "\"codemode\", \"deferred\", \"direct\", \"hidden\"";

fn normalize_exposure(value: &mut Value) -> bool {
    if *value == "codemode-deferred" {
        *value = Value::String("codemode".into());
    }
    matches!(
        value.as_str(),
        Some("codemode" | "deferred" | "direct" | "hidden")
    )
}

fn field(
    config: &Map<String, Value>,
    name: &str,
    validate: impl FnOnce(&Value) -> bool,
    expected: &str,
) -> Result<(), String> {
    if config.get(name).is_none_or(validate) {
        Ok(())
    } else {
        Err(format!("{name} must be {expected}"))
    }
}

fn is_string_record(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.values().all(Value::is_string))
}

fn string_map(config: &Map<String, Value>, name: &str) -> Result<(), String> {
    if config.get(name).is_none_or(is_string_record) {
        Ok(())
    } else {
        Err(format!("{name} must map names to strings"))
    }
}

fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn is_secure_or_loopback(url: &Url) -> bool {
    url.scheme() == "https" || is_loopback(url)
}
