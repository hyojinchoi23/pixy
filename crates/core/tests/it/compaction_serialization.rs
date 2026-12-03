use pixy_core::core::{compaction::serialize_conversation, messages::AgentMessage};
use serde_json::json;

use crate::summary_support::mock_usage;

fn tool_result(text: &str) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "toolResult", "toolCallId": "tc1", "toolName": "read",
        "content": [{"type": "text", "text": text}], "isError": false, "timestamp": 1,
    }))
}

#[test]
fn should_truncate_long_tool_results() {
    let result = serialize_conversation(&[tool_result(&"x".repeat(5000))]);
    assert!(result.contains("[Tool result]:"));
    assert!(result.contains("[... 3000 more characters truncated]"));
    assert!(!result.contains(&"x".repeat(3000)));
    assert!(result.contains(&"x".repeat(2000)));
}

#[test]
fn should_not_truncate_short_tool_results() {
    let short_content = "x".repeat(1500);
    let result = serialize_conversation(&[tool_result(&short_content)]);
    assert_eq!(result, format!("[Tool result]: {short_content}"));
    assert!(!result.contains("truncated"));
}

#[test]
fn should_not_truncate_assistant_or_user_messages() {
    let long_text = "y".repeat(5000);
    let messages = [
        AgentMessage::new(json!({
            "role": "user", "content": [{"type": "text", "text": long_text}], "timestamp": 1,
        })),
        AgentMessage::new(json!({
            "role": "assistant", "content": [{"type": "text", "text": long_text}],
            "api": "anthropic", "provider": "anthropic", "model": "test",
            "usage": mock_usage(0, 0, 0, 0), "stopReason": "stop", "timestamp": 1,
        })),
    ];
    let result = serialize_conversation(&messages);
    assert!(!result.contains("truncated"));
    assert!(result.contains(&long_text));
}

#[test]
fn should_omit_thinking() {
    let messages = [AgentMessage::new(json!({
        "role": "assistant",
        "content": [
            {"type": "thinking", "thinking": "private reasoning", "thinkingSignature": "sig"},
            {"type": "text", "text": "visible reply"},
            {"type": "toolCall", "id": "tc1", "name": "read", "arguments": {"path": "a.ts"}},
        ],
        "api": "anthropic", "provider": "anthropic", "model": "test",
        "usage": mock_usage(0, 0, 0, 0), "stopReason": "toolUse", "timestamp": 1,
    }))];
    assert_eq!(
        serialize_conversation(&messages),
        "[Assistant]: visible reply\n\n[Assistant tool calls]: read(path=\"a.ts\")"
    );
}
