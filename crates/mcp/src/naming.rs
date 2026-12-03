//! Names of MCP tools and of their servers' namespaces, and the servers' one-line summaries, as models
//! and code mode scripts see them.

use sha2::{Digest, Sha256};

use crate::js::js_trim;

const MAX_TOOL_NAME_LENGTH: usize = 64;

fn sanitize(name: &str) -> String {
    let mut sanitized = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            sanitized.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                sanitized.push('_');
            }
        }
    }
    sanitized
}

/// `mcp__<server>__<tool>`, sanitized and shortened with a hash suffix when too long. Everything but
/// `[A-Za-z0-9_]` becomes `_`, so the name is also the identifier code mode scripts call it by.
/// `is_taken` reports names used by a different MCP tool: sanitizing can map two tools to one name
/// (`a-b` and `a_b`), which then get the hash suffix.
pub fn create_mcp_tool_name(
    server: &str,
    tool: &str,
    is_taken: Option<&dyn Fn(&str) -> bool>,
) -> String {
    let name = sanitize(&format!("mcp__{server}__{tool}"));
    let taken = is_taken.is_some_and(|is_taken| is_taken(&name));
    if name.len() <= MAX_TOOL_NAME_LENGTH && !taken {
        return name;
    }
    let digest = Sha256::digest(format!("{server}\0{tool}").as_bytes());
    let hash = &hex::encode(digest)[..8];
    let keep = (MAX_TOOL_NAME_LENGTH - hash.len() - 1).min(name.len());
    format!("{}_{hash}", &name[..keep])
}

/// Namespace of a server's tools: `mcp__<server>` with `-` replaced by `_`, like the tool names.
pub fn mcp_namespace(server: &str) -> String {
    format!("mcp__{}", server.replace('-', "_"))
}

/// A server's one-line summary for the system prompt: the first line of its configured `description`,
/// else of the instructions it sent in `initialize`; empty when it has neither.
pub fn mcp_server_summary(description: Option<&str>, instructions: Option<&str>) -> String {
    let text = [description, instructions]
        .into_iter()
        .flatten()
        .map(js_trim)
        .find(|text| !text.is_empty())
        .unwrap_or("");
    js_trim(text.split('\n').next().unwrap_or("")).to_owned()
}
