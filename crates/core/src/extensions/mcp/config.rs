use std::{
    fs,
    path::{Path, PathBuf},
};

use indexmap::IndexMap;
use pixy_mcp::{config::is_mcp_server_override, naming::mcp_namespace};
use serde::Serialize;
use serde_json::{Map, Value};

pub use crate::core::mcp_servers::{McpExposure, McpServerConfig, get_mcp_tool_exposure};
use crate::{core::mcp_servers::validate_mcp_server_config, utils::text::strip_bom};

pub const OVERRIDE_KEYS: [&str; 3] = ["enabled", "exposure", "toolExposure"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpScope {
    Global,
    Project,
    Extension,
}

impl McpScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Extension => "extension",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpServerEntry {
    pub name: String,
    pub config: McpServerConfig,
    pub source: String,
    pub scope: Option<McpScope>,
    pub override_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadedMcpConfig {
    pub servers: Vec<McpServerEntry>,
    pub auto_enable_codemode: Option<bool>,
    pub errors: Vec<String>,
    pub project_config: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct LoadMcpConfigOptions {
    pub agent_dir: PathBuf,
    pub cwd: PathBuf,
    pub project_trusted: bool,
    pub config_dir_name: String,
}

pub fn config_to_value(config: &McpServerConfig) -> Value {
    let value = match config {
        McpServerConfig::Stdio(config) => serde_json::to_value(config.as_ref()),
        McpServerConfig::Http(config) => serde_json::to_value(config.as_ref()),
    };
    value.expect("INFALLIBLE: server configs hold only JSON values")
}

pub fn config_is_http(config: &McpServerConfig) -> bool {
    matches!(config, McpServerConfig::Http(_))
}

pub fn config_enabled(config: &McpServerConfig) -> Option<bool> {
    match config {
        McpServerConfig::Stdio(config) => config.enabled,
        McpServerConfig::Http(config) => config.enabled,
    }
}

pub fn config_description(config: &McpServerConfig) -> Option<&str> {
    match config {
        McpServerConfig::Stdio(config) => config.description.as_deref(),
        McpServerConfig::Http(config) => config.description.as_deref(),
    }
}

pub fn config_timeout(config: &McpServerConfig) -> Option<f64> {
    match config {
        McpServerConfig::Stdio(config) => {
            config.timeout.as_ref().and_then(|number| number.as_f64())
        }
        McpServerConfig::Http(config) => config.timeout.as_ref().and_then(|number| number.as_f64()),
    }
}

pub fn config_protocol(config: &McpServerConfig) -> Option<&str> {
    match config {
        McpServerConfig::Stdio(config) => config.protocol.as_deref(),
        McpServerConfig::Http(config) => config.protocol.as_deref(),
    }
}

pub fn config_auth_provider(config: &McpServerConfig) -> Option<String> {
    let McpServerConfig::Http(config) = config else {
        return None;
    };
    config
        .extra
        .get("auth")
        .and_then(|auth| auth.get("provider"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn config_has_auth(config: &McpServerConfig) -> bool {
    matches!(config, McpServerConfig::Http(config) if config.extra.get("auth").is_some_and(|auth| !auth.is_null()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpServerConfigPatch {
    pub enabled: Option<bool>,
    pub exposure: Option<McpExposure>,
}

pub fn patched_config(config: &McpServerConfig, patch: &McpServerConfigPatch) -> McpServerConfig {
    let mut config = config.clone();
    if let Some(enabled) = patch.enabled {
        match &mut config {
            McpServerConfig::Stdio(config) => config.enabled = Some(enabled),
            McpServerConfig::Http(config) => config.enabled = Some(enabled),
        }
    }
    if let Some(exposure) = patch.exposure {
        let extra = match &mut config {
            McpServerConfig::Stdio(config) => &mut config.extra,
            McpServerConfig::Http(config) => &mut config.extra,
        };
        extra.insert("exposure".into(), Value::String(exposure.as_str().into()));
    }
    config
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[derive(Default)]
struct McpConfigState {
    servers: IndexMap<String, McpServerEntry>,
    auto_enable_codemode: Option<bool>,
    errors: Vec<String>,
}

fn read_config_file(path: &Path, scope: McpScope, state: &mut McpConfigState) {
    if !path.exists() {
        return;
    }
    let display = path_text(path);
    let parsed: Value = match fs::read_to_string(path)
        .map_err(|error| error.to_string())
        .and_then(|text| serde_json::from_str(strip_bom(&text)).map_err(|error| error.to_string()))
    {
        Ok(parsed) => parsed,
        Err(error) => {
            state.errors.push(format!("{display}: {error}"));
            return;
        }
    };
    let Some(object) = parsed.as_object() else {
        state.errors.push(format!(
            "{display}: expected an object with an \"mcpServers\" object"
        ));
        return;
    };
    let servers = match object.get("mcpServers") {
        None => Map::new(),
        Some(Value::Object(servers)) => servers.clone(),
        Some(_) => {
            state.errors.push(format!(
                "{display}: expected an object with an \"mcpServers\" object"
            ));
            return;
        }
    };
    match object.get("autoEnableCodemode") {
        Some(Value::Bool(value)) => state.auto_enable_codemode = Some(*value),
        Some(_) => state
            .errors
            .push(format!("{display}: autoEnableCodemode must be a boolean")),
        None => {}
    }
    for (name, value) in servers {
        if scope == McpScope::Project
            && let Value::Object(entry) = &value
            && is_mcp_server_override(entry)
        {
            let extra: Vec<&String> = entry
                .keys()
                .filter(|key| !OVERRIDE_KEYS.contains(&key.as_str()))
                .collect();
            let Some(base) = state.servers.get(&name).cloned() else {
                state.errors.push(format!(
                    "{display}: server \"{name}\" needs \"command\" or \"url\", or a global server to override"
                ));
                continue;
            };
            if !extra.is_empty() {
                state.errors.push(format!(
                    "{display}: server \"{name}\": an override can only set {}",
                    OVERRIDE_KEYS.join(", ")
                ));
                continue;
            }
            let mut merged = match config_to_value(&base.config) {
                Value::Object(merged) => merged,
                _ => Map::new(),
            };
            for (key, value) in entry {
                merged.insert(key.clone(), value.clone());
            }
            match validate_mcp_server_config(&name, &Value::Object(merged)) {
                Err(error) => state.errors.push(format!("{display}: {error}")),
                Ok(config) => {
                    state.servers.insert(
                        name.clone(),
                        McpServerEntry {
                            config,
                            override_path: Some(display.clone()),
                            ..base
                        },
                    );
                }
            }
            continue;
        }
        let config = match validate_mcp_server_config(&name, &value) {
            Ok(config) => config,
            Err(error) => {
                state.errors.push(format!("{display}: {error}"));
                continue;
            }
        };
        let namespace = mcp_namespace(&name);
        if let Some(clash) = state
            .servers
            .keys()
            .find(|other| **other != name && mcp_namespace(other) == namespace)
        {
            state.errors.push(format!(
                "{display}: server \"{name}\" conflicts with \"{clash}\""
            ));
            continue;
        }
        if scope == McpScope::Project && config_has_auth(&config) {
            state.errors.push(format!(
                "{display}: server \"{name}\": auth is only allowed in the global mcp.json"
            ));
            continue;
        }
        state.servers.insert(
            name.clone(),
            McpServerEntry {
                name,
                config,
                source: display.clone(),
                scope: Some(scope),
                override_path: None,
            },
        );
    }
}

pub fn load_mcp_config(options: &LoadMcpConfigOptions) -> LoadedMcpConfig {
    let mut state = McpConfigState::default();
    read_config_file(
        &options.agent_dir.join("mcp.json"),
        McpScope::Global,
        &mut state,
    );
    let project_config = options
        .project_trusted
        .then(|| options.cwd.join(&options.config_dir_name).join("mcp.json"));
    if let Some(project_config) = &project_config {
        read_config_file(project_config, McpScope::Project, &mut state);
    }
    LoadedMcpConfig {
        servers: state.servers.into_values().collect(),
        auto_enable_codemode: state.auto_enable_codemode,
        errors: state.errors,
        project_config,
    }
}

fn edit_mcp_servers(
    path: &Path,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<bool, String>,
) -> Result<(), String> {
    let text = if path.exists() {
        Some(
            fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .map(|text| strip_bom(&text).to_owned())?,
        )
    } else {
        None
    };
    let parsed: Value = match &text {
        None => Value::Object(Map::new()),
        Some(text) => serde_json::from_str(text).map_err(|error| error.to_string())?,
    };
    let shape = format!(
        "{}: expected an object with an \"mcpServers\" object",
        path_text(path)
    );
    let Value::Object(mut root) = parsed else {
        return Err(shape);
    };
    match root.get_mut("mcpServers") {
        Some(Value::Object(servers)) => {
            if !edit(servers)? {
                return Ok(());
            }
        }
        Some(_) => return Err(shape),
        None => {
            let mut servers = Map::new();
            if !edit(&mut servers)? {
                return Ok(());
            }
            root.insert("mcpServers".into(), Value::Object(servers));
        }
    }
    let indent = text
        .as_deref()
        .and_then(detect_indent)
        .unwrap_or_else(|| "  ".to_owned());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut output = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut output, formatter);
    Value::Object(root)
        .serialize(&mut serializer)
        .map_err(|error| error.to_string())?;
    output.push(b'\n');
    fs::write(path, output).map_err(|error| error.to_string())
}

fn detect_indent(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.len() != line.len()
            && !trimmed.is_empty()
            && !trimmed.starts_with(char::is_whitespace)
        {
            return Some(line[..line.len() - trimmed.len()].to_owned());
        }
    }
    None
}

pub fn update_mcp_server_config(
    path: &Path,
    name: &str,
    patch: &McpServerConfigPatch,
    override_missing: bool,
) -> Result<(), String> {
    let display = path_text(path);
    edit_mcp_servers(path, |servers| {
        if !servers.contains_key(name) && override_missing {
            servers.insert(name.to_owned(), Value::Object(Map::new()));
        }
        let Some(Value::Object(server)) = servers.get_mut(name) else {
            return Err(format!("{display} does not define MCP server \"{name}\""));
        };
        let keep_defaults = is_mcp_server_override(server);
        if let Some(enabled) = patch.enabled {
            if enabled && !keep_defaults {
                server.shift_remove("enabled");
            } else {
                server.insert("enabled".into(), Value::Bool(enabled));
            }
        }
        if let Some(exposure) = patch.exposure {
            if exposure == McpExposure::Codemode && !keep_defaults {
                server.shift_remove("exposure");
            } else {
                server.insert("exposure".into(), Value::String(exposure.as_str().into()));
            }
        }
        Ok(true)
    })
}

pub fn add_mcp_server_config(
    path: &Path,
    name: &str,
    config: &McpServerConfig,
) -> Result<bool, String> {
    let mut replaced = false;
    edit_mcp_servers(path, |servers| {
        replaced = servers.contains_key(name);
        servers.insert(name.to_owned(), config_to_value(config));
        Ok(true)
    })?;
    Ok(replaced)
}

pub fn remove_mcp_server_config(path: &Path, name: &str) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let mut removed = false;
    edit_mcp_servers(path, |servers| {
        if servers.shift_remove(name).is_none() {
            return Ok(false);
        }
        removed = true;
        Ok(true)
    })?;
    Ok(removed)
}
