use serde_json::{Value, json};

use crate::{
    api::openai_responses_shared::json_stringify,
    types::{AssistantContent, Content, InputContent, Message},
    utils::text::{get_system_message_text, render_system_message_update},
};

fn data_url(mime_type: &str, data: &str) -> String {
    format!("data:{mime_type};base64,{data}")
}

fn tool_result_text(text: &str, has_images: bool, supports_images: bool, is_error: bool) -> String {
    let trimmed = text.trim();
    let error_prefix = if is_error { "[tool error] " } else { "" };
    if !trimmed.is_empty() {
        let suffix = if has_images && !supports_images {
            "\n[tool image omitted: model does not support images]"
        } else {
            ""
        };
        return format!("{error_prefix}{trimmed}{suffix}");
    }
    if has_images {
        return if supports_images {
            format!("{error_prefix}(see attached image)")
        } else {
            format!("{error_prefix}(image omitted: model does not support images)")
        };
    }
    format!("{error_prefix}(no tool output)")
}

pub(super) fn to_chat_messages(messages: &[Message], supports_images: bool) -> Vec<Value> {
    let mut result = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        match message {
            Message::System(message) => {
                let text = if index == 0 {
                    get_system_message_text(message)
                } else {
                    render_system_message_update(message)
                };
                if !text.is_empty() {
                    result.push(json!({ "role": "system", "content": text }));
                }
            }
            Message::User(message) | Message::Developer(message) => match &message.content {
                Content::Text(text) => result.push(json!({ "role": "user", "content": text })),
                Content::Blocks(blocks) => {
                    let had_images = blocks
                        .iter()
                        .any(|block| matches!(block, InputContent::Image(_)));
                    let content: Vec<Value> = blocks
                        .iter()
                        .filter_map(|block| match block {
                            InputContent::Text(block) => {
                                Some(json!({ "type": "text", "text": block.text }))
                            }
                            InputContent::Image(image) if supports_images => Some(json!({
                                "type": "image_url",
                                "imageUrl": data_url(&image.mime_type, &image.data),
                            })),
                            InputContent::Image(_) => None,
                        })
                        .collect();
                    if !content.is_empty() {
                        result.push(json!({ "role": "user", "content": content }));
                    } else if had_images && !supports_images {
                        result.push(json!({
                            "role": "user",
                            "content": "(image omitted: model does not support images)",
                        }));
                    }
                }
            },
            Message::Assistant(message) => {
                let mut parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in &message.content {
                    match block {
                        AssistantContent::Text(block) => {
                            if !block.text.trim().is_empty() {
                                parts.push(json!({ "type": "text", "text": block.text }));
                            }
                        }
                        AssistantContent::Thinking(block) => {
                            if !block.thinking.trim().is_empty() {
                                parts.push(json!({
                                    "type": "thinking",
                                    "thinking": [{ "type": "text", "text": block.thinking }],
                                }));
                            }
                        }
                        AssistantContent::ToolCall(block) => {
                            let arguments = if block.arguments.is_null() {
                                json!({})
                            } else {
                                block.arguments.clone()
                            };
                            tool_calls.push(json!({
                                "id": block.id,
                                "type": "function",
                                "function": {
                                    "name": block.name,
                                    "arguments": json_stringify(&arguments),
                                },
                                "index": 0,
                            }));
                        }
                    }
                }
                let mut assistant = json!({ "role": "assistant", "prefix": false });
                let has_content = !parts.is_empty();
                let has_calls = !tool_calls.is_empty();
                if has_content {
                    assistant["content"] = json!(parts);
                }
                if has_calls {
                    assistant["toolCalls"] = json!(tool_calls);
                }
                if has_content || has_calls {
                    result.push(assistant);
                }
            }
            Message::ToolResult(message) => {
                let text = message
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        InputContent::Text(part) => Some(part.text.as_str()),
                        InputContent::Image(_) => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let has_images = message
                    .content
                    .iter()
                    .any(|part| matches!(part, InputContent::Image(_)));
                let mut content = vec![json!({
                    "type": "text",
                    "text": tool_result_text(&text, has_images, supports_images, message.is_error),
                })];
                if supports_images {
                    for part in &message.content {
                        if let InputContent::Image(image) = part {
                            content.push(json!({
                                "type": "image_url",
                                "imageUrl": data_url(&image.mime_type, &image.data),
                            }));
                        }
                    }
                }
                result.push(json!({
                    "role": "tool",
                    "toolCallId": message.tool_call_id,
                    "name": message.tool_name,
                    "content": content,
                }));
            }
        }
    }
    result
}
