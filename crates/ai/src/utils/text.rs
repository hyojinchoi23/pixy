use crate::types::{AssistantContent, Content, InputContent, SystemMessage};

pub fn content_text(content: &Content) -> String {
    content_text_with_separator(content, "\n")
}

pub fn content_text_with_separator(content: &Content, separator: &str) -> String {
    match content {
        Content::Text(text) => text.clone(),
        Content::Blocks(blocks) => input_content_text(blocks, separator),
    }
}

pub fn input_content_text(blocks: &[InputContent], separator: &str) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            InputContent::Text(block) => Some(block.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join(separator)
}

pub fn assistant_content_text(blocks: &[AssistantContent], separator: &str) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            AssistantContent::Text(block) => Some(block.text.as_str()),
            AssistantContent::Thinking(_) | AssistantContent::ToolCall(_) => None,
        })
        .collect::<Vec<_>>()
        .join(separator)
}

pub fn owned_slice(text: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = end.unwrap_or(units.len()).min(units.len());
    let start = start.min(end);
    String::from_utf16_lossy(&units[start..end])
}

pub fn get_system_message_text(message: &SystemMessage) -> String {
    let base = content_text(&message.content);
    std::iter::once(base.as_str())
        .chain(message.sections.values().filter_map(Option::as_deref))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn render_system_message_update(message: &SystemMessage) -> String {
    let mut parts = Vec::new();
    let text = content_text(&message.content);
    if !text.is_empty() {
        parts.push(text);
    }
    for (name, value) in &message.sections {
        parts.push(match value {
            Some(value) => format!("Updated system prompt section \"{name}\":\n\n{value}"),
            None => format!("Removed system prompt section \"{name}\"."),
        });
    }
    parts.join("\n\n")
}
