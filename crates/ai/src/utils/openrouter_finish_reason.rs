use crate::types::{AssistantContent, AssistantMessage, StopReason};

pub(crate) fn apply_openrouter_native_finish_reason(
    message: &mut AssistantMessage,
    finish: &str,
    native: &str,
) {
    if native == finish {
        return;
    }
    message.raw_stop_reason = Some(format!("{finish}.{native}"));
    if message.stop_reason == StopReason::Error
        && let Some(error) = &mut message.error_message
    {
        error.push_str(&format!(" (native_finish_reason: {native})"));
    }
}

pub(crate) fn flag_openrouter_empty_stop(message: &mut AssistantMessage, native: &str) {
    if message.stop_reason == StopReason::Stop
        && native.eq_ignore_ascii_case("malformed_response")
        && !message.content.iter().any(|block| match block {
            AssistantContent::ToolCall(_) => true,
            AssistantContent::Text(text) => !text.text.trim().is_empty(),
            AssistantContent::Thinking(_) => false,
        })
    {
        message.stop_reason = StopReason::Error;
        message.error_message = Some(format!(
            "OpenRouter returned an empty response (native_finish_reason: {native})"
        ));
    }
}

pub(crate) fn read_openrouter_native_finish_reason(choice: &serde_json::Value) -> Option<&str> {
    choice["native_finish_reason"]
        .as_str()
        .filter(|native| !native.is_empty())
}
