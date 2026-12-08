use std::sync::Arc;

use indexmap::IndexMap;
use pixy_agent::types::AgentMessage;
use pixy_ai::types::{AssistantMessage, Message};
use serde_json::Value;

use crate::core::messages::AgentMessage as CoreMessage;

pub(super) fn to_core(message: &AgentMessage) -> CoreMessage {
    CoreMessage::new(serde_json::to_value(message).unwrap_or(Value::Null))
}

pub(super) fn from_core(message: &CoreMessage) -> Option<AgentMessage> {
    serde_json::from_value((**message).clone()).ok()
}

pub(super) fn from_value(value: Value) -> Option<AgentMessage> {
    serde_json::from_value(value).ok()
}

pub(super) fn role(message: &AgentMessage) -> String {
    match message {
        AgentMessage::Llm(Message::System(_)) => "system".into(),
        AgentMessage::Llm(Message::User(_)) => "user".into(),
        AgentMessage::Llm(Message::Developer(_)) => "developer".into(),
        AgentMessage::Llm(Message::Assistant(_)) | AgentMessage::Partial(_) => "assistant".into(),
        AgentMessage::Llm(Message::ToolResult(_)) => "toolResult".into(),
        AgentMessage::Custom(value) => value["role"].as_str().unwrap_or_default().to_owned(),
    }
}

pub(super) fn message_ptr(message: &AgentMessage) -> Option<usize> {
    match message {
        AgentMessage::Llm(Message::System(message)) => Some(Arc::as_ptr(message) as usize),
        AgentMessage::Llm(Message::User(message) | Message::Developer(message)) => {
            Some(Arc::as_ptr(message) as usize)
        }
        AgentMessage::Llm(Message::Assistant(message)) => Some(Arc::as_ptr(message) as usize),
        AgentMessage::Llm(Message::ToolResult(message)) => Some(Arc::as_ptr(message) as usize),
        AgentMessage::Custom(value) => Some(Arc::as_ptr(value) as usize),
        AgentMessage::Partial(_) => None,
    }
}

pub(super) fn as_assistant(message: &AgentMessage) -> Option<Arc<AssistantMessage>> {
    match message {
        AgentMessage::Llm(Message::Assistant(message)) => Some(message.clone()),
        _ => None,
    }
}

pub(super) fn message_text(message: &AgentMessage) -> String {
    match message {
        AgentMessage::Llm(Message::User(message) | Message::Developer(message)) => {
            match &message.content {
                pixy_ai::types::Content::Text(text) => text.clone(),
                pixy_ai::types::Content::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(|block| match block {
                        pixy_ai::types::InputContent::Text(text) => Some(text.text.as_str()),
                        pixy_ai::types::InputContent::Image(_) => None,
                    })
                    .collect::<Vec<_>>()
                    .join(""),
            }
        }
        AgentMessage::Custom(value) => crate::core::messages::content_text(&value["content"], ""),
        _ => String::new(),
    }
}

pub(super) fn current_sections(messages: &[AgentMessage]) -> IndexMap<String, Option<String>> {
    let mut sections: IndexMap<String, Option<String>> = IndexMap::new();
    for message in messages {
        if let AgentMessage::Llm(Message::System(system)) = message {
            for (name, value) in &system.sections {
                match value {
                    Some(text) => {
                        sections.insert(name.clone(), Some(text.clone()));
                    }
                    None => {
                        sections.shift_remove(name);
                    }
                }
            }
        }
    }
    sections
}
