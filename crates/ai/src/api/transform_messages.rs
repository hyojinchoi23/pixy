use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::{
    providers::compat_schema::HistoryCompat,
    types::{
        AssistantContent, AssistantMessage, Content, ImageContent, InputContent, InputModality,
        Message, Model, StopReason, ToolResultMessage,
    },
    utils::{event_stream::now_ms, hash::short_hash},
};

pub(super) fn developer_message_role(
    host_context: bool,
    instruction_role: &'static str,
    supports_mid_convo: bool,
) -> &'static str {
    if host_context && (!supports_mid_convo || instruction_role != "developer") {
        "user"
    } else {
        instruction_role
    }
}

fn normalize_tool_call_id(id: &str, plain_id_limit: Option<usize>) -> String {
    fn sanitize(text: &str) -> String {
        text.encode_utf16()
            .map(|unit| match u8::try_from(unit) {
                Ok(byte) if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') => {
                    char::from(byte)
                }
                _ => '_',
            })
            .collect()
    }

    if let Some((call, item)) = id.split_once('|') {
        let call = sanitize(call);
        let item = sanitize(item);
        let combined = if item.is_empty() {
            call.clone()
        } else {
            format!("{call}_{item}")
        };
        if combined.len() <= 40 {
            return combined;
        }
        let hash = short_hash(id);
        let hash = &hash[..hash.len().min(8)];
        return format!("{}_{hash}", &call[..call.len().min(40 - hash.len() - 1)]);
    }
    if let Some(limit) = plain_id_limit {
        return String::from_utf16_lossy(&id.encode_utf16().take(limit).collect::<Vec<_>>());
    }
    id.into()
}

fn downgrade_images(content: &[InputContent], placeholder: &str) -> Option<Vec<InputContent>> {
    if !content
        .iter()
        .any(|block| matches!(block, InputContent::Image(_)))
    {
        return None;
    }

    let mut result = Vec::new();
    let mut previous_was_placeholder = false;
    for block in content {
        match block {
            InputContent::Image(_) => {
                if !previous_was_placeholder {
                    result.push(InputContent::Text(placeholder.into()));
                }
                previous_was_placeholder = true;
            }
            InputContent::Text(text) => {
                previous_was_placeholder = text.text == placeholder;
                result.push(block.clone());
            }
        }
    }
    Some(result)
}

pub(super) struct SplitErrorToolResult {
    pub content: Vec<InputContent>,
    pub caption: String,
    pub images: Vec<ImageContent>,
}

pub(super) fn split_error_tool_result_images(
    message: &ToolResultMessage,
) -> Option<SplitErrorToolResult> {
    if !message.is_error {
        return None;
    }
    let content = downgrade_images(&message.content, "(image attached after the tool results)")?;
    Some(SplitErrorToolResult {
        content,
        caption: format!(
            "Images from the error result of tool call {} ({}):",
            message.tool_call_id, message.tool_name
        ),
        images: message
            .content
            .iter()
            .filter_map(|block| match block {
                InputContent::Image(image) => Some(image.clone()),
                InputContent::Text(_) => None,
            })
            .collect(),
    })
}

pub(super) fn transform_messages(messages: &[Message], model: &Model) -> Vec<Message> {
    let plain_id_limit =
        HistoryCompat::for_provider(&model.provider).completions_tool_call_id_limit;
    transform_messages_with(messages, model, |id, _, _| {
        normalize_tool_call_id(id, plain_id_limit)
    })
}

pub(super) fn transform_messages_with(
    messages: &[Message],
    model: &Model,
    normalize_id: impl Fn(&str, &Model, &AssistantMessage) -> String,
) -> Vec<Message> {
    let vision = model.input.contains(&InputModality::Image);
    let mut id_map = HashMap::new();
    let mut result = Vec::new();
    let mut pending = None;
    let mut existing = HashSet::new();
    let mut held_systems = Vec::new();

    for message in messages {
        match message {
            Message::Assistant(message) => {
                close_pending(&mut result, pending.take(), &existing, &mut held_systems);
                existing.clear();

                let same_model = message.provider == model.provider
                    && message.api == model.api
                    && message.model == model.id;
                let mut transformed = Arc::clone(message);
                let needs_transform = message.content.iter().any(|block| match block {
                    AssistantContent::Text(block) => !same_model && block.text_signature.is_some(),
                    AssistantContent::Thinking(block) => {
                        !same_model
                            || (block.redacted != Some(true)
                                && block
                                    .thinking_signature
                                    .as_deref()
                                    .is_none_or(str::is_empty)
                                && block.thinking.trim().is_empty())
                    }
                    AssistantContent::ToolCall(_) => !same_model,
                });
                if needs_transform {
                    let content = &mut Arc::make_mut(&mut transformed).content;
                    content.retain_mut(|block| match block {
                        AssistantContent::Text(block) => {
                            if !same_model {
                                block.text_signature = None;
                            }
                            true
                        }
                        AssistantContent::Thinking(block) => {
                            same_model
                                && (block.redacted == Some(true)
                                    || block
                                        .thinking_signature
                                        .as_deref()
                                        .is_some_and(|signature| !signature.is_empty())
                                    || !block.thinking.trim().is_empty())
                        }
                        AssistantContent::ToolCall(block) => {
                            if !same_model {
                                block.thought_signature = None;
                                let id = normalize_id(&block.id, model, message);
                                if block.id != id {
                                    id_map.insert(std::mem::replace(&mut block.id, id.clone()), id);
                                }
                            }
                            true
                        }
                    });
                }
                if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }
                if transformed
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)))
                {
                    pending = Some(Arc::clone(&transformed));
                }
                result.push(Message::Assistant(transformed));
            }
            Message::ToolResult(message) => {
                let mut transformed = Arc::clone(message);
                if let Some(id) = id_map
                    .get(&message.tool_call_id)
                    .filter(|id| !id.is_empty())
                {
                    Arc::make_mut(&mut transformed).tool_call_id.clone_from(id);
                }
                if !vision
                    && let Some(content) = downgrade_images(
                        &message.content,
                        "(tool image omitted: model does not support images)",
                    )
                {
                    Arc::make_mut(&mut transformed).content = content;
                }
                existing.insert(transformed.tool_call_id.clone());
                result.push(Message::ToolResult(transformed));
            }
            Message::System(_) if pending.is_some() => held_systems.push(message.clone()),
            Message::System(_) => result.push(message.clone()),
            Message::Developer(_) => {
                close_pending(&mut result, pending.take(), &existing, &mut held_systems);
                existing.clear();
                result.push(message.clone());
            }
            Message::User(message) => {
                close_pending(&mut result, pending.take(), &existing, &mut held_systems);
                existing.clear();
                let mut transformed = Arc::clone(message);
                if !vision
                    && let Content::Blocks(blocks) = &message.content
                    && let Some(content) =
                        downgrade_images(blocks, "(image omitted: model does not support images)")
                {
                    Arc::make_mut(&mut transformed).content = Content::Blocks(content);
                }
                result.push(Message::User(transformed));
            }
        }
    }
    close_pending(&mut result, pending, &existing, &mut held_systems);
    result
}

fn close_pending(
    result: &mut Vec<Message>,
    pending: Option<Arc<crate::types::AssistantMessage>>,
    existing: &HashSet<String>,
    held_systems: &mut Vec<Message>,
) {
    if let Some(message) = pending {
        for block in &message.content {
            if let AssistantContent::ToolCall(call) = block
                && !existing.contains(&call.id)
            {
                result.push(Message::ToolResult(Arc::new(ToolResultMessage {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: vec![InputContent::Text("No result provided".into())],
                    is_error: true,
                    timestamp: now_ms(),
                    metadata: Default::default(),
                })));
            }
        }
    }
    result.append(held_systems);
}
