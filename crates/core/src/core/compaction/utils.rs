use indexmap::IndexSet;
use serde_json::Value;

use crate::{
    core::{
        messages::{AgentMessage, content_text},
        tools::{FileOperation, ToolName, truncate::slice_head},
    },
    utils::json::{ordered, stringify_compact},
};

pub const SUMMARIZATION_SYSTEM_PROMPT: &str = r#"You are a context summarization assistant. Your task is to read a conversation between a user and an AI assistant, then produce a structured summary following the exact format specified.

Do NOT continue the conversation. Do NOT respond to any questions in the conversation. ONLY output the structured summary."#;

const TOOL_RESULT_MAX_CHARS: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileOperations {
    pub read: IndexSet<String>,
    pub written: IndexSet<String>,
    pub edited: IndexSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileLists {
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

pub fn create_file_ops() -> FileOperations {
    FileOperations::default()
}

pub fn extract_file_ops_from_message(message: &Value, file_ops: &mut FileOperations) {
    match message["role"].as_str() {
        Some("toolResult") => {
            for call in message["nestedCalls"]["calls"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if let Some(name) = call["name"].as_str() {
                    add_file_op(name, &call["arguments"], file_ops);
                }
            }
        }
        Some("assistant") => {
            for block in message["content"].as_array().into_iter().flatten() {
                let Some(block) = block.as_object() else {
                    continue;
                };
                if block.get("type").and_then(Value::as_str) != Some("toolCall") {
                    continue;
                }
                let (Some(arguments), Some(name)) = (block.get("arguments"), block.get("name"))
                else {
                    continue;
                };
                if let Some(name) = name.as_str() {
                    add_file_op(name, arguments, file_ops);
                }
            }
        }
        _ => {}
    }
}

fn add_file_op(tool_name: &str, arguments: &Value, file_ops: &mut FileOperations) {
    let Some(path) = arguments["path"].as_str().filter(|path| !path.is_empty()) else {
        return;
    };
    let paths = match ToolName::parse(tool_name).and_then(ToolName::file_operation) {
        Some(FileOperation::Read) => &mut file_ops.read,
        Some(FileOperation::Write) => &mut file_ops.written,
        Some(FileOperation::Edit) => &mut file_ops.edited,
        None => return,
    };
    paths.insert(path.to_owned());
}

fn js_sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    values
}

pub fn compute_file_lists(file_ops: &FileOperations) -> FileLists {
    let modified: IndexSet<&String> = file_ops.edited.iter().chain(&file_ops.written).collect();
    let read_files = js_sorted(
        file_ops
            .read
            .iter()
            .filter(|file| !modified.contains(file))
            .cloned()
            .collect(),
    );
    let modified_files = js_sorted(modified.into_iter().cloned().collect());
    FileLists {
        read_files,
        modified_files,
    }
}

pub fn format_file_operations(read_files: &[String], modified_files: &[String]) -> String {
    let mut sections = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            read_files.join("\n")
        ));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    if sections.is_empty() {
        return String::new();
    }
    format!("\n\n{}", sections.join("\n\n"))
}

pub(crate) fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_for_summary(text: &str, max_chars: usize) -> String {
    let length = js_len(text);
    if length <= max_chars {
        return text.to_owned();
    }
    let truncated_chars = length - max_chars;
    format!(
        "{}\n\n[... {truncated_chars} more characters truncated]",
        slice_head(text, max_chars)
    )
}

pub fn serialize_conversation(messages: &[AgentMessage]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for message in messages {
        match message["role"].as_str() {
            Some("user") => {
                let content = content_text(&message["content"], "");
                if !content.is_empty() {
                    parts.push(format!("[User]: {content}"));
                }
            }
            Some("assistant") => {
                let blocks = message["content"].as_array().map_or(&[][..], Vec::as_slice);
                let tool_calls: Vec<String> = blocks
                    .iter()
                    .filter(|block| block["type"] == "toolCall")
                    .map(|block| {
                        let arguments = block["arguments"]
                            .as_object()
                            .map(|arguments| {
                                ordered(arguments)
                                    .into_iter()
                                    .map(|(key, value)| {
                                        format!(
                                            "{key}={}",
                                            stringify_compact(value).unwrap_or_default()
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        format!(
                            "{}({arguments})",
                            block["name"].as_str().unwrap_or_default()
                        )
                    })
                    .collect();
                if blocks.iter().any(|block| block["type"] == "text") {
                    parts.push(format!(
                        "[Assistant]: {}",
                        content_text(&message["content"], "\n")
                    ));
                }
                if !tool_calls.is_empty() {
                    parts.push(format!("[Assistant tool calls]: {}", tool_calls.join("; ")));
                }
            }
            Some("toolResult") => {
                let content = content_text(&message["content"], "");
                if !content.is_empty() {
                    parts.push(format!(
                        "[Tool result]: {}",
                        truncate_for_summary(&content, TOOL_RESULT_MAX_CHARS)
                    ));
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}
