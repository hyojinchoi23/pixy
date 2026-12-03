//! The size limit of the model-facing text of MCP results. Longer text keeps its start and end with the
//! middle cut out, like Codex does, and the caller may save the full text where the model can read it.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::protocol::content::LlmContent;

/// Model-facing text of an MCP result beyond this is cut in the middle.
pub const MCP_OUTPUT_MAX_BYTES: usize = 20 * 1024;

/// What an {@link McpOutputSaver} is asked to save.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveData {
    Text(String),
    Bytes(Vec<u8>),
}

/// Saves data the model cannot get in full, such as the full text of a truncated result, and returns
/// where it was saved (a path the model can read) or why it could not. `extension` includes the dot,
/// for example `.txt`.
pub type McpOutputSaver =
    Arc<dyn Fn(SaveData, String) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// Model-facing content within the limit, and where the full text went when it was saved.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitedMcpContent {
    pub content: Vec<LlmContent>,
    pub full_output_path: Option<String>,
}

/// Keep model-facing text within {@link MCP_OUTPUT_MAX_BYTES}. Longer text becomes one text block in
/// Codex's truncation format, followed by the path of the file with the full text when `save_output`
/// is given; images follow it. Content within the limit is returned as it is.
pub async fn limit_mcp_content(
    content: Vec<LlmContent>,
    save_output: Option<&McpOutputSaver>,
) -> LimitedMcpContent {
    let combined = content
        .iter()
        .filter_map(|block| match block {
            LlmContent::Text { text } => Some(text.as_str()),
            LlmContent::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let Some(truncation) = truncate_middle(&combined, MCP_OUTPUT_MAX_BYTES) else {
        return LimitedMcpContent {
            content,
            full_output_path: None,
        };
    };
    let mut full_output_path = None;
    let mut location = String::new();
    if let Some(save_output) = save_output {
        match save_output(SaveData::Text(combined.clone()), ".txt".into()).await {
            Ok(path) => {
                location = format!("\n\n[Full output: {path} (read it with offset/limit)]");
                full_output_path = Some(path);
            }
            Err(message) => {
                location = format!("\n\n[Could not save the full output: {message}]");
            }
        }
    }
    let tokens = truncation.total_bytes.div_ceil(4);
    let text = format!(
        "Warning: truncated output (original token count: {tokens})\nTotal output lines: {}\n\n{}{location}",
        truncation.total_lines, truncation.content
    );
    let mut limited = vec![LlmContent::Text { text }];
    limited.extend(
        content
            .into_iter()
            .filter(|block| matches!(block, LlmContent::Image { .. })),
    );
    LimitedMcpContent {
        content: limited,
        full_output_path,
    }
}

struct MiddleTruncation {
    content: String,
    total_bytes: usize,
    total_lines: usize,
}

fn truncate_middle(text: &str, max_bytes: usize) -> Option<MiddleTruncation> {
    let bytes = text.as_bytes();
    if bytes.len() <= max_bytes {
        return None;
    }
    let is_boundary = |index: usize| index >= bytes.len() || (bytes[index] & 0xc0) != 0x80;
    let mut head_end = max_bytes / 2;
    while head_end > 0 && !is_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = bytes.len() - (max_bytes - max_bytes / 2);
    while tail_start < bytes.len() && !is_boundary(tail_start) {
        tail_start += 1;
    }
    let head = &text[..head_end];
    let tail = &text[tail_start..];
    let removed_chars = text[head_end..tail_start].chars().count();
    let lines = text.split('\n').count() - usize::from(text.ends_with('\n'));
    Some(MiddleTruncation {
        content: format!("{head}…{removed_chars} chars truncated…{tail}"),
        total_bytes: bytes.len(),
        total_lines: lines,
    })
}
