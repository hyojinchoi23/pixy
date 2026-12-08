use crate::types::{
    AssistantContent, Content, InputContent, Message, StopReason, TranscriptContext, Usage,
};

use super::text::get_system_message_text;

fn tokens(chars: usize) -> i64 {
    i64::try_from(chars.saturating_mul(2).div_ceil(7)).unwrap_or(i64::MAX)
}

fn content_chars(blocks: &[InputContent]) -> usize {
    blocks
        .iter()
        .map(|block| match block {
            InputContent::Text(block) => block.text.encode_utf16().count(),
            InputContent::Image(_) => 4800,
        })
        .sum()
}

fn estimate_tools<T: serde::Serialize>(tools: &[T]) -> i64 {
    if tools.is_empty() {
        return 0;
    }
    serde_json::to_string(tools).map_or_else(
        |_| tokens("[unserializable]".len()),
        |text| tokens(text.encode_utf16().count()),
    )
}

fn estimate_message(message: &Message) -> i64 {
    match message {
        Message::System(message) => {
            tokens(get_system_message_text(message).encode_utf16().count())
                + estimate_tools(&message.tools_added)
                + estimate_tools(&message.tools_removed)
        }
        Message::User(message) | Message::Developer(message) => tokens(match &message.content {
            Content::Text(text) => text.encode_utf16().count(),
            Content::Blocks(blocks) => content_chars(blocks),
        }),
        Message::ToolResult(message) => tokens(content_chars(&message.content)),
        Message::Assistant(message) => tokens(
            message
                .content
                .iter()
                .map(|block| match block {
                    AssistantContent::Text(block) => block.text.encode_utf16().count(),
                    AssistantContent::Thinking(block) => block.thinking.encode_utf16().count(),
                    AssistantContent::ToolCall(block) => {
                        block.name.encode_utf16().count()
                            + block.arguments.to_string().encode_utf16().count()
                    }
                })
                .sum(),
        ),
    }
}

fn usage_tokens(usage: &Usage) -> i64 {
    if usage.total_tokens != 0 {
        usage.total_tokens
    } else {
        usage.input + usage.output + usage.cache_read + usage.cache_write
    }
}

pub(crate) fn estimate_context_tokens(context: &TranscriptContext) -> i64 {
    let mut latest_prefix = i64::MIN;
    let mut applicable_usage = None;
    for (index, message) in context.messages.iter().enumerate() {
        let timestamp = match message {
            Message::System(message) => message.timestamp,
            Message::User(message) | Message::Developer(message) => message.timestamp,
            Message::ToolResult(message) => message.timestamp,
            Message::Assistant(message) => {
                if message.timestamp >= latest_prefix
                    && !matches!(message.stop_reason, StopReason::Error | StopReason::Aborted)
                    && usage_tokens(&message.usage) > 0
                {
                    applicable_usage = Some((index + 1, usage_tokens(&message.usage)));
                }
                message.timestamp
            }
        };
        latest_prefix = latest_prefix.max(timestamp);
    }
    let (first, used) = applicable_usage.unwrap_or_default();
    used + context.messages[first..]
        .iter()
        .map(estimate_message)
        .sum::<i64>()
}
