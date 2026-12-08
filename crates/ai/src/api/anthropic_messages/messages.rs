use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    api::transform_messages::{split_error_tool_result_images, transform_messages_with},
    types::{
        AssistantContent, Content, ImageContent, InputContent, Message, Model, StreamError, Tool,
    },
    utils::text::render_system_message_update,
};

use super::request::{Compat, convert_tool, text_with_cache};

const CLAUDE_CODE_TOOLS: &[&str] = &[
    "Read",
    "Write",
    "Edit",
    "Bash",
    "Grep",
    "Glob",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "KillShell",
    "NotebookEdit",
    "Skill",
    "Task",
    "TaskOutput",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
];

pub(super) fn claude_code_name(name: &str) -> &str {
    let lower = name.to_lowercase();
    CLAUDE_CODE_TOOLS
        .iter()
        .copied()
        .find(|tool| lower.eq_ignore_ascii_case(tool))
        .unwrap_or(name)
}

fn normalize_tool_id(id: &str, _: &Model, _: &crate::types::AssistantMessage) -> String {
    id.encode_utf16()
        .take(64)
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                char::from(byte)
            }
            _ => '_',
        })
        .collect()
}

fn image_block(image: &ImageContent) -> Value {
    json!({"type":"image","source":{"type":"base64","media_type":image.mime_type,"data":image.data}})
}

fn input_block(block: &InputContent) -> Value {
    match block {
        InputContent::Text(text) => text_with_cache(&text.text, None),
        InputContent::Image(image) => image_block(image),
    }
}

fn tool_content(content: &[InputContent]) -> Value {
    if content
        .iter()
        .any(|block| matches!(block, InputContent::Image(_)))
    {
        let mut blocks = Vec::new();
        if !content
            .iter()
            .any(|block| matches!(block, InputContent::Text(_)))
        {
            blocks.push(text_with_cache("(see attached image)", None));
        }
        blocks.extend(content.iter().map(input_block));
        Value::Array(blocks)
    } else {
        let text = content
            .iter()
            .filter_map(|block| match block {
                InputContent::Text(text) => Some(text.text.as_str()),
                InputContent::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        Value::String(text)
    }
}

pub(super) struct Conversion<'a> {
    pub oauth: bool,
    pub compat: &'a Compat<'a>,
    pub downgrade: bool,
    pub managed_provider: Option<&'a str>,
    pub native_tools: bool,
    pub preferred_strict: bool,
}

impl Conversion<'_> {
    fn tool_name<'a>(&self, name: &'a str) -> &'a str {
        if self.oauth {
            claude_code_name(name)
        } else {
            name
        }
    }

    pub fn tools(
        &mut self,
        tools: &[Arc<Tool>],
        cache: Option<&Value>,
    ) -> Result<Vec<Value>, StreamError> {
        let mut definitions = Vec::with_capacity(tools.len());
        for tool in tools {
            let (definition, preferred) =
                convert_tool(tool, self.oauth, self.compat, self.downgrade)?;
            self.preferred_strict |= preferred;
            definitions.push(definition);
        }
        if let Some((last, cache)) = definitions.last_mut().zip(cache) {
            last["cache_control"] = cache.clone();
        }
        Ok(definitions)
    }

    pub fn messages(
        &mut self,
        model: &Model,
        messages: &[Message],
        cache: Option<&Value>,
    ) -> Result<Vec<Value>, StreamError> {
        let transformed = transform_messages_with(messages, model, normalize_tool_id);
        let mut messages = transformed.iter().peekable();
        let mut output = Vec::new();
        let mut pending_system = Vec::new();

        while let Some(message) = messages.next() {
            match message {
                Message::System(system) => {
                    let mut blocks = Vec::new();
                    let text = render_system_message_update(system);
                    if !text.is_empty() {
                        blocks.push(text_with_cache(&text, None));
                    }
                    if self.native_tools {
                        blocks.extend(system.tools_removed.iter()
                            .filter(|tool| !system.tools_added.iter().any(|added| added.name == tool.name))
                            .map(|tool| json!({"type":"tool_removal","tool":{"type":"tool_reference","name":self.tool_name(&tool.name)}})));
                        blocks.extend(self.tools(&system.tools_added, None)?.into_iter()
                            .map(|definition| json!({"type":"tool_addition","tool":{"type":"tool_definition","definition":definition}})));
                    }
                    if !blocks.is_empty() {
                        pending_system.push(json!({"role":"system","content":blocks}));
                    }
                }
                Message::User(user) | Message::Developer(user) => {
                    let content = match &user.content {
                        Content::Text(text) if !text.trim().is_empty() => Value::String(text.clone()),
                        Content::Blocks(blocks) => Value::Array(blocks.iter().filter(|block| {
                            !matches!(block, InputContent::Text(text) if text.text.trim().is_empty())
                        }).map(input_block).collect()),
                        _ => continue,
                    };
                    if !content.as_array().is_some_and(Vec::is_empty) {
                        output.push(json!({"role":"user","content":content}));
                    }
                }
                Message::Assistant(assistant) => {
                    let blocks = assistant
                        .content
                        .iter()
                        .filter_map(|block| self.assistant_block(block))
                        .collect::<Vec<_>>();
                    if blocks.is_empty() {
                        continue;
                    }
                    output.append(&mut pending_system);
                    if self.managed_provider == Some(assistant.provider.as_str())
                        && assistant.api == "anthropic-messages"
                        && let Some(effort @ ("low" | "medium" | "high" | "xhigh" | "max")) =
                            assistant
                                .metadata
                                .get("providerThinkingLevel")
                                .and_then(Value::as_str)
                    {
                        output.push(effort_message(effort));
                    }
                    output.push(json!({"role":"assistant","content":blocks}));
                }
                Message::ToolResult(first) => {
                    let mut results = Vec::new();
                    let mut images = Vec::new();
                    let mut current = first;
                    loop {
                        let split = split_error_tool_result_images(current);
                        let content = split
                            .as_ref()
                            .map_or(current.content.as_slice(), |split| &split.content);
                        results.push(json!({"type":"tool_result","tool_use_id":current.tool_call_id,"content":tool_content(content),"is_error":current.is_error}));
                        if let Some(split) = split {
                            images.push(text_with_cache(&split.caption, None));
                            images.extend(split.images.iter().map(image_block));
                        }
                        let Some(Message::ToolResult(next)) = messages.peek() else {
                            break;
                        };
                        current = next;
                        messages.next();
                    }
                    results.extend(images);
                    output.push(json!({"role":"user","content":results}));
                }
            }
        }
        output.append(&mut pending_system);
        if let Some((last, cache)) = output.last_mut().zip(cache)
            && matches!(last["role"].as_str(), Some("user" | "system"))
        {
            let content = &mut last["content"];
            if let Some(text) = content.as_str() {
                *content = json!([text_with_cache(text, Some(cache))]);
            } else if let Some(last) = content.as_array_mut().and_then(|blocks| blocks.last_mut()) {
                last["cache_control"] = cache.clone();
            }
        }
        Ok(output)
    }

    fn assistant_block(&self, block: &AssistantContent) -> Option<Value> {
        match block {
            AssistantContent::Text(text) => {
                (!text.text.trim().is_empty()).then(|| text_with_cache(&text.text, None))
            }
            AssistantContent::Thinking(thought) if thought.redacted == Some(true) => {
                let mut block = json!({"type":"redacted_thinking"});
                if let Some(signature) = &thought.thinking_signature {
                    block["data"] = json!(signature);
                }
                Some(block)
            }
            AssistantContent::Thinking(thought) => {
                let signature = thought
                    .thinking_signature
                    .as_deref()
                    .filter(|signature| !signature.trim().is_empty());
                if signature.is_none() && thought.thinking.trim().is_empty() {
                    return None;
                }
                Some(if signature.is_some() || self.compat.empty_signature {
                    json!({"type":"thinking","thinking":thought.thinking,"signature":signature.unwrap_or_default()})
                } else {
                    text_with_cache(&thought.thinking, None)
                })
            }
            AssistantContent::ToolCall(call) => {
                let input = if call.arguments.is_null() {
                    json!({})
                } else {
                    call.arguments.clone()
                };
                Some(
                    json!({"type":"tool_use","id":call.id,"name":self.tool_name(&call.name),"input":input}),
                )
            }
        }
    }
}

pub(super) fn effort_message(effort: &str) -> Value {
    json!({"role":"system","content":[],"output_config":{"effort":effort}})
}
