use crate::types::{Content, InputContent, SystemMessage};

pub(crate) fn content_text(content: &Content) -> String {
    match content {
        Content::Text(text) => text.clone(),
        Content::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                InputContent::Text(block) => Some(block.text.as_str()),
                InputContent::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

pub fn get_system_message_text(message: &SystemMessage) -> String {
    let base = content_text(&message.content);
    std::iter::once(base.as_str())
        .chain(message.sections.values().filter_map(Option::as_deref))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(crate) fn render_system_message_update(message: &SystemMessage) -> String {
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
