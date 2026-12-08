use pixy_mcp::naming::{mcp_namespace, mcp_server_summary};

use super::{
    config::McpExposure, config::McpServerEntry, configured_exposures, has_indirect_tools,
};
use crate::{core::tools::truncate::slice_head, extensions::codemode::tool::locale_compare};

pub const MCP_SERVERS_SECTION: &str = "mcp_servers";
const MAX_SERVER_DESCRIPTION_CHARS: usize = 250;
pub const MAX_SERVERS_SECTION_CHARS: usize = 4096;

#[derive(Clone, Debug)]
pub struct McpServerListing {
    pub entry: McpServerEntry,
    pub instructions: Option<String>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(PartialEq, Eq)]
enum ServerReach {
    Codemode,
    ToolSearch,
}

fn serves_intro(reaches: &[ServerReach]) -> String {
    let mut intro = "MCP servers whose tools are not declared to you.".to_owned();
    if reaches.contains(&ServerReach::Codemode) {
        intro.push_str(" Call the tools of `codemode` servers from codemode scripts.");
    }
    if reaches.contains(&ServerReach::ToolSearch) {
        intro.push_str(" Load the tools of `tool_search` servers with `tool_search`.");
    }
    intro
}

fn truncate(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return String::new();
    }
    format!("{}…", trim_js_end(&slice_head(text, max - 1)))
}

fn trim_js_end(text: &str) -> &str {
    text.trim_end_matches(crate::utils::text::is_js_whitespace)
}

pub fn render_servers_section(servers: &[McpServerListing]) -> Option<String> {
    render_servers_section_with_shell(servers, None)
}

pub(super) fn render_servers_section_with_shell(
    servers: &[McpServerListing],
    via_shell: Option<&str>,
) -> Option<String> {
    let mut listed: Vec<&McpServerListing> = servers
        .iter()
        .filter(|server| {
            super::config::config_enabled(&server.entry.config) != Some(false)
                && has_indirect_tools(&server.entry)
        })
        .collect();
    listed.sort_by(|a, b| locale_compare(&a.entry.name, &b.entry.name));
    if listed.is_empty() {
        return None;
    }
    let reaches: Vec<ServerReach> = listed
        .iter()
        .map(|server| {
            if configured_exposures(&server.entry).contains(&McpExposure::Codemode) {
                ServerReach::Codemode
            } else {
                ServerReach::ToolSearch
            }
        })
        .collect();
    let intro = match via_shell {
        Some(shell) => format!(
            "MCP servers whose tools are not declared to you. Call their tools from {shell} with the mcp command described in the {shell} tool."
        ),
        None => serves_intro(&reaches),
    };
    let heads: Vec<String> = listed
        .iter()
        .zip(&reaches)
        .map(|(server, reach)| {
            if via_shell.is_some() {
                return format!("- {}", server.entry.name);
            }
            let reach = match reach {
                ServerReach::Codemode => "codemode",
                ServerReach::ToolSearch => "tool_search",
            };
            format!("- {} ({reach})", mcp_namespace(&server.entry.name))
        })
        .collect();
    let omitted = |count: usize| -> Vec<String> {
        if count > 0 {
            vec![format!(
                "- … {count} more server{}; find their tools with {}",
                if count == 1 { "" } else { "s" },
                if via_shell.is_some() {
                    "mcp list"
                } else {
                    "searchTools()"
                },
            )]
        } else {
            Vec::new()
        }
    };
    let size = |kept: usize| -> usize {
        let mut lines = vec![intro.clone()];
        lines.extend(heads[..kept].iter().cloned());
        lines.extend(omitted(listed.len() - kept));
        utf16_len(&lines.join("\n"))
    };
    let mut kept = listed.len();
    while kept > 0 && size(kept) > MAX_SERVERS_SECTION_CHARS {
        kept -= 1;
    }
    let per_server: i64 = if kept == 0 {
        0
    } else {
        (MAX_SERVER_DESCRIPTION_CHARS as i64).min(
            ((MAX_SERVERS_SECTION_CHARS as i64 - size(kept) as i64) as f64 / kept as f64).floor()
                as i64
                - 2,
        )
    };
    let mut lines = vec![intro.clone()];
    for (index, server) in listed.iter().take(kept).enumerate() {
        let summary = if per_server > 0 {
            truncate(
                &mcp_server_summary(
                    super::config::config_description(&server.entry.config),
                    server.instructions.as_deref(),
                ),
                per_server as usize,
            )
        } else {
            String::new()
        };
        if summary.is_empty() {
            lines.push(heads[index].clone());
        } else {
            lines.push(format!("{}: {summary}", heads[index]));
        }
    }
    lines.extend(omitted(listed.len() - kept));
    Some(lines.join("\n"))
}
