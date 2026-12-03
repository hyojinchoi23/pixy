use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{
    core::mcp_servers::validate_mcp_server_config,
    extensions::mcp::config::{LoadMcpConfigOptions, config_to_value, load_mcp_config},
};

fn normalize_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

pub struct RadiusMcpPlan {
    pub path: PathBuf,
    pub name: String,
    pub config: pixy_mcp::config::McpServerConfig,
}

pub fn plan_radius_mcp_server(
    provider_id: &str,
    agent_dir: &Path,
    cwd: &Path,
    config_dir_name: &str,
    gateway: &str,
) -> Option<RadiusMcpPlan> {
    let mcp_url = format!("{}/mcp", normalize_url(gateway));
    let loaded = load_mcp_config(&LoadMcpConfigOptions {
        agent_dir: agent_dir.to_owned(),
        cwd: cwd.to_owned(),
        project_trusted: false,
        config_dir_name: config_dir_name.to_owned(),
    });
    let existing = loaded.servers.iter().find(|server| {
        config_to_value(&server.config)
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| normalize_url(url) == normalize_url(&mcp_url))
    });
    if let Some(existing) = existing
        && crate::extensions::mcp::config::config_auth_provider(&existing.config).as_deref()
            == Some(provider_id)
    {
        return None;
    }
    let mut name = existing
        .map(|server| server.name.clone())
        .unwrap_or_else(|| "radius".to_owned());
    if existing.is_none() {
        let namespaces: Vec<String> = loaded
            .servers
            .iter()
            .map(|server| pixy_mcp::naming::mcp_namespace(&server.name))
            .collect();
        let mut suffix = 1;
        while namespaces.contains(&pixy_mcp::naming::mcp_namespace(&name)) {
            name = if suffix == 1 {
                "radius-mcp".to_owned()
            } else {
                format!("radius-mcp-{suffix}")
            };
            suffix += 1;
        }
    }
    let mut value = existing
        .map(|server| config_to_value(&server.config))
        .unwrap_or_else(|| serde_json::json!({ "url": mcp_url }));
    let object = value.as_object_mut()?;
    object.insert(
        "auth".into(),
        serde_json::json!({ "provider": provider_id }),
    );
    object.remove("oauth");
    let config = validate_mcp_server_config(&name, &value).ok()?;
    Some(RadiusMcpPlan {
        path: agent_dir.join("mcp.json"),
        name,
        config,
    })
}
