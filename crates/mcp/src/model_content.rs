//! The model-facing content of an MCP result as pi's coding agent shows it: text and images, embedded text resources
//! as text, binary resources saved where the model can read them, and resource links that name the tool reading them.

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde_json::Number;

use crate::output_limit::{McpOutputSaver, SaveData};
use crate::protocol::content::{
    CallToolResult, ContentBlock, EmbeddedResource, LlmContent, to_llm_content,
};

/// How {@link to_mcp_model_content} handles what the model cannot read inline.
#[derive(Clone, Default)]
pub struct McpModelContentOptions {
    /// Saves binary resources other than images where the model can read them. Without it they are left out.
    pub save_output: Option<McpOutputSaver>,
    /// The tool that reads the server's resources, which resource links then name.
    pub read_resource_tool: Option<String>,
}

/// Model-facing content of `server`'s result, before the output limit. A result without content
/// blocks becomes its structured content as JSON, as in {@link to_llm_content}.
pub async fn to_mcp_model_content(
    server: &str,
    result: &CallToolResult,
    options: &McpModelContentOptions,
) -> Vec<LlmContent> {
    if result.content.is_empty() {
        return to_llm_content(result);
    }
    let mut content = Vec::new();
    for block in &result.content {
        content.extend(block_to_content(server, block, options).await);
    }
    content
}

fn single(block: &ContentBlock) -> Vec<LlmContent> {
    to_llm_content(&CallToolResult {
        content: vec![block.clone()],
        ..CallToolResult::default()
    })
}

async fn block_to_content(
    server: &str,
    block: &ContentBlock,
    options: &McpModelContentOptions,
) -> Vec<LlmContent> {
    match block {
        ContentBlock::ResourceLink(link) => {
            let mut details = Vec::new();
            if let Some(mime) = link.mime_type.as_deref().filter(|mime| !mime.is_empty()) {
                details.push(mime.to_owned());
            }
            if let Some(size) = &link.size {
                details.push(format_size(size));
            }
            let read = options
                .read_resource_tool
                .as_ref()
                .map_or_else(String::new, |tool| {
                    format!(". Read it with {tool} (server \"{server}\")")
                });
            let description = link
                .description
                .as_deref()
                .filter(|description| !description.is_empty())
                .map_or_else(String::new, |description| format!(": {description}"));
            let title = link.title.as_deref().unwrap_or(&link.name);
            let details = if details.is_empty() {
                String::new()
            } else {
                format!(" ({})", details.join(", "))
            };
            vec![LlmContent::text(format!(
                "[Resource {} \"{title}\"{details}{description}{read}]",
                link.uri
            ))]
        }
        ContentBlock::Resource(resource) => {
            let EmbeddedResource::Blob(blob) = &resource.resource else {
                return single(block);
            };
            if blob
                .mime_type
                .as_deref()
                .is_some_and(|mime| mime.starts_with("image/"))
            {
                return single(block);
            }
            let data = decode_base64(&blob.blob);
            if is_text_mime_type(blob.mime_type.as_deref()) {
                return vec![LlmContent::text(
                    String::from_utf8_lossy(&data).into_owned(),
                )];
            }
            let Some(save_output) = &options.save_output else {
                return single(block);
            };
            let kind = format!(
                "{}, {}",
                blob.mime_type.as_deref().unwrap_or("unknown type"),
                format_byte_count(data.len() as u64)
            );
            match save_output(SaveData::Bytes(data), extension_of(&blob.uri)).await {
                Ok(path) => vec![LlmContent::text(format!(
                    "[Binary resource {} ({kind}) saved to {path}]",
                    blob.uri
                ))],
                Err(reason) => vec![LlmContent::text(format!(
                    "[Binary resource {} ({kind}) could not be saved: {reason}]",
                    blob.uri
                ))],
            }
        }
        _ => single(block),
    }
}

fn format_size(size: &Number) -> String {
    match size.as_u64() {
        Some(bytes) => format_byte_count(bytes),
        None => {
            let bytes = size.as_f64().unwrap_or(0.0);
            if bytes < 1024.0 {
                format!("{}B", crate::js::js_number_string(bytes))
            } else {
                format_byte_count(bytes as u64)
            }
        }
    }
}

/// A byte count as pi's coding agent shows sizes: `512B`, `2.0KB`, `1.5MB`.
fn format_byte_count(bytes: u64) -> String {
    let tenths = |unit: u64| (bytes * 10 + unit / 2) / unit;
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    if bytes < 1024 * 1024 {
        let value = tenths(1024);
        return format!("{}.{}KB", value / 10, value % 10);
    }
    let value = tenths(1024 * 1024);
    format!("{}.{}MB", value / 10, value % 10)
}

fn is_text_mime_type(mime_type: Option<&str>) -> bool {
    let Some(mime_type) = mime_type else {
        return false;
    };
    let kind = crate::js::js_trim(mime_type.split(';').next().unwrap_or("")).to_lowercase();
    kind.starts_with("text/")
        || kind == "application/json"
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

fn extension_of(uri: &str) -> String {
    let path = url::Url::parse(uri).map_or_else(|_| uri.to_owned(), |url| url.path().to_owned());
    if let Some(dot) = path.rfind('.') {
        let suffix = &path[dot + 1..];
        if (1..=8).contains(&suffix.len()) && suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
            return path[dot..].to_owned();
        }
    }
    ".bin".to_owned()
}

fn decode_base64(text: &str) -> Vec<u8> {
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let mut cleaned: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    if cleaned.len() % 4 == 1 {
        cleaned.pop();
    }
    engine.decode(cleaned).unwrap_or_default()
}
