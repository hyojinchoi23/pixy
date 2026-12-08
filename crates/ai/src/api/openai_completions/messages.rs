use std::collections::HashMap;

use serde_json::{Value, json};

use crate::{
    api::{
        constrained_sampling::{resolve_grammar, strict_tool_parameters},
        openai_completions_reasoning::{ThinkingSignature, resolve_reasoning_replay},
        transform_messages::{developer_message_role, transform_messages},
    },
    providers::compat_schema::ResolvedCompat,
    types::{
        AssistantContent, AssistantMessage, Content, ImageContent, InputContent, Message, Model,
        StreamError, Tool, ToolResultMessage, TranscriptContext,
    },
    utils::{
        text::{get_system_message_text, render_system_message_update},
        transcript::resolve_transcript_tools,
    },
};

const AFTER_TOOL: &str = "I have processed the tool results.";

pub(super) fn convert_messages(
    model: &Model,
    context: &TranscriptContext,
    compat: &ResolvedCompat<'_>,
    properties: &HashMap<String, String>,
    folded_system_messages: usize,
) -> Result<Vec<Value>, StreamError> {
    let messages = transform_messages(&context.messages, model);
    let instruction_role = if model.reasoning && compat.supports_developer_role {
        "developer"
    } else {
        "system"
    };
    let mut converted = Vec::new();
    let mut system_index = 0;
    let mut last_was_tool = false;
    let mut messages = messages.iter().enumerate().peekable();
    while let Some((index, message)) = messages.next() {
        match message {
            Message::System(message) => {
                if system_index >= folded_system_messages && !message.tools_added.is_empty() {
                    converted.push(json!({
                        "role": "system",
                        "tools": convert_tools(message.tools_added.iter().map(AsRef::as_ref), compat)?,
                    }));
                }
                system_index += 1;
                let text = if index == 0 {
                    get_system_message_text(message)
                } else {
                    render_system_message_update(message)
                };
                if !text.is_empty() {
                    converted.push(json!({ "role": instruction_role, "content": text }));
                }
            }
            original @ (Message::User(message) | Message::Developer(message)) => {
                if last_was_tool && compat.requires_assistant_after_tool_result {
                    converted.push(json!({ "role": "assistant", "content": AFTER_TOOL }));
                }
                let content = match &message.content {
                    Content::Text(text) => json!(text),
                    Content::Blocks(blocks) => {
                        let parts: Vec<_> = blocks
                            .iter()
                            .filter_map(|block| match block {
                                InputContent::Text(block) if !block.text.is_empty() => {
                                    Some(json!({ "type": "text", "text": block.text }))
                                }
                                InputContent::Image(block) => Some(image_part(block)),
                                _ => None,
                            })
                            .collect();
                        if parts.is_empty() {
                            continue;
                        }
                        json!(parts)
                    }
                };
                let role = if matches!(original, Message::Developer(_)) {
                    developer_message_role(
                        message.host_context,
                        instruction_role,
                        compat.supports_mid_convo_system_messages,
                    )
                } else {
                    "user"
                };
                converted.push(json!({ "role": role, "content": content }));
            }
            Message::Assistant(message) => {
                let Some(message) = convert_assistant(model, message, compat, properties)? else {
                    continue;
                };
                converted.push(message);
            }
            Message::ToolResult(message) => {
                let mut images = Vec::new();
                converted.push(convert_tool_result(message, compat, &mut images));
                while let Some((_, Message::ToolResult(next))) = messages.peek() {
                    converted.push(convert_tool_result(next, compat, &mut images));
                    messages.next();
                }
                last_was_tool = images.is_empty();
                if !images.is_empty() {
                    if compat.requires_assistant_after_tool_result {
                        converted.push(json!({ "role": "assistant", "content": AFTER_TOOL }));
                    }
                    images.insert(
                        0,
                        json!({ "type": "text", "text": "Attached image(s) from tool result:" }),
                    );
                    converted.push(json!({ "role": "user", "content": images }));
                }
                continue;
            }
        }
        last_was_tool = false;
    }
    Ok(converted)
}

pub(super) fn has_tool_history(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message {
        Message::ToolResult(_) => true,
        Message::Assistant(message) => message
            .content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_))),
        _ => false,
    })
}

fn image_part(image: &ImageContent) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{};base64,{}", image.mime_type, image.data) } })
}

fn convert_assistant(
    model: &Model,
    message: &AssistantMessage,
    compat: &ResolvedCompat<'_>,
    properties: &HashMap<String, String>,
) -> Result<Option<Value>, StreamError> {
    let mut text = Vec::new();
    let mut thinking = Vec::new();
    let mut calls = Vec::new();
    for block in &message.content {
        match block {
            AssistantContent::Text(block) if !block.text.trim().is_empty() => {
                text.push(block.text.as_str())
            }
            AssistantContent::Thinking(block) => thinking.push(block),
            AssistantContent::ToolCall(block) => calls.push(block),
            AssistantContent::Text(_) => {}
        }
    }
    let replay = resolve_reasoning_replay(&thinking, &calls);
    let visible_thinking: Vec<_> = thinking
        .iter()
        .map(|block| block.thinking.as_str())
        .filter(|text| !text.trim().is_empty())
        .collect();
    let default_content = if compat.requires_assistant_after_tool_result
        || compat.requires_non_null_assistant_content
    {
        json!("")
    } else {
        Value::Null
    };
    let content = if !visible_thinking.is_empty() && compat.requires_thinking_as_text {
        let mut parts = vec![json!({ "type": "text", "text": visible_thinking.join("\n\n") })];
        parts.extend(
            text.iter()
                .map(|text| json!({ "type": "text", "text": text })),
        );
        json!(parts)
    } else if text.is_empty() {
        default_content
    } else {
        json!(text.concat())
    };
    if calls.is_empty() && (content.is_null() || content == "") {
        return Ok(None);
    }

    let mut converted = json!({ "role": "assistant", "content": content });
    if !visible_thinking.is_empty()
        && !compat.requires_thinking_as_text
        && let Some(field) = replay.as_ref().and_then(ThinkingSignature::field)
    {
        let field = compat.history.reasoning_field(field);
        converted[field] = json!(visible_thinking.join("\n"));
    }
    if !calls.is_empty() {
        converted["tool_calls"] = json!(calls.into_iter().map(|call| {
            if let Some(property) = properties.get(&call.name) {
                let input = call.arguments[property].as_str().ok_or_else(|| StreamError::new(format!(
                    "Grammar tool call \"{}\" requires argument \"{property}\" to be a string.", call.name
                )))?;
                Ok(json!({ "id": call.id, "type": "custom", "custom": { "name": call.name, "input": input } }))
            } else {
                Ok(json!({ "id": call.id, "type": "function", "function": {
                    "name": call.name, "arguments": call.arguments.to_string(),
                } }))
            }
        }).collect::<Result<Vec<_>, StreamError>>()?);
    }
    match replay {
        Some(ThinkingSignature::Details(details)) => {
            converted["reasoning_details"] = json!(details)
        }
        Some(ThinkingSignature::Opaque { opaque, .. }) => {
            converted["reasoning_opaque"] = json!(opaque)
        }
        _ => {}
    }
    if compat.requires_reasoning_content_on_assistant_messages
        && model.reasoning
        && converted.get("reasoning_content").is_none()
    {
        converted["reasoning_content"] = json!("");
    }
    Ok(Some(converted))
}

fn convert_tool_result(
    message: &ToolResultMessage,
    compat: &ResolvedCompat<'_>,
    images: &mut Vec<Value>,
) -> Value {
    let mut text = Vec::new();
    let mut has_images = false;
    for block in &message.content {
        match block {
            InputContent::Image(image) => {
                has_images = true;
                images.push(image_part(image));
            }
            InputContent::Text(block) => text.push(block.text.as_str()),
        }
    }
    let mut text = text.join("\n");
    if text.trim().is_empty() {
        text = if has_images {
            "(see attached image)"
        } else {
            "(no tool output)"
        }
        .into();
    }
    let mut converted =
        json!({ "role": "tool", "content": text, "tool_call_id": message.tool_call_id });
    if compat.requires_tool_result_name && !message.tool_name.is_empty() {
        converted["name"] = json!(message.tool_name);
    }
    converted
}

pub(super) fn convert_tools<'a>(
    tools: impl IntoIterator<Item = &'a Tool>,
    compat: &ResolvedCompat<'_>,
) -> Result<Vec<Value>, StreamError> {
    tools.into_iter().map(|tool| {
        if let Some(grammar) = resolve_grammar(tool, compat.supports_openai_grammar_tools)? {
            return Ok(json!({ "type": "custom", "custom": {
                "name": tool.name, "description": tool.description,
                "format": { "type": "grammar", "grammar": {
                    "syntax": grammar.syntax, "definition": grammar.definition,
                } },
            } }));
        }
        let strict = strict_tool_parameters(tool, compat.supports_strict_mode)?;
        let mut function = json!({
            "name": tool.name, "description": tool.description, "parameters": strict.as_ref().unwrap_or(&tool.parameters),
        });
        if compat.supports_strict_mode {
            function["strict"] = json!(strict.is_some());
        }
        Ok(json!({ "type": "function", "function": function }))
    }).collect()
}

pub(super) fn folded_system_messages(
    context: &TranscriptContext,
    compat: &ResolvedCompat<'_>,
) -> usize {
    resolve_transcript_tools(&context.messages, compat.tool_additions().into())
        .folded_system_messages
}
