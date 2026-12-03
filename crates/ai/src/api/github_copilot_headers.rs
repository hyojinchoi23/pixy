use crate::types::{Content, InputContent, Message, ProviderHeaders};

pub(super) fn build_copilot_dynamic_headers(messages: &[Message]) -> ProviderHeaders {
    let initiator = if messages
        .last()
        .is_none_or(|message| matches!(message, Message::User(_)))
    {
        "user"
    } else {
        "agent"
    };
    let mut headers = ProviderHeaders::from([
        ("x-initiator".into(), Some(initiator.into())),
        ("openai-intent".into(), Some("conversation-edits".into())),
    ]);
    if messages.iter().any(|message| {
        let blocks = match message {
            Message::User(message) => match &message.content {
                Content::Blocks(blocks) => blocks,
                Content::Text(_) => return false,
            },
            Message::ToolResult(message) => &message.content,
            _ => return false,
        };
        blocks
            .iter()
            .any(|block| matches!(block, InputContent::Image(_)))
    }) {
        headers.insert("copilot-vision-request".into(), Some("true".into()));
    }
    headers
}
