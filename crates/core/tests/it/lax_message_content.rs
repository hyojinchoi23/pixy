use pixy_core::core::session_manager::session_entry_to_context_messages;
use serde_json::{Value, json};

fn message_entry(message: Value) -> Value {
    json!({
        "type": "message", "id": "entry-1", "parentId": null,
        "timestamp": "2026-01-01T00:00:00.000Z", "message": message,
    })
}

fn first(entry: &Value) -> Value {
    let messages = session_entry_to_context_messages(&std::sync::Arc::new(entry.clone()));
    (**messages.first().expect("one message")).clone()
}

#[test]
fn normalizes_null_or_missing_content_when_loading_session_message_entries() {
    let usage = json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    });
    let bad_messages = [
        json!({"role": "user", "content": null, "timestamp": 1}),
        json!({
            "role": "assistant", "content": null, "api": "openai-completions", "provider": "openai",
            "model": "test-model", "usage": usage, "stopReason": "stop", "timestamp": 2,
        }),
        json!({
            "role": "toolResult", "toolCallId": "call_1", "toolName": "web_search",
            "isError": false, "timestamp": 3,
        }),
    ];
    for bad in bad_messages {
        let message = first(&message_entry(bad.clone()));
        assert_eq!(message["role"], bad["role"]);
        assert_eq!(message["content"], json!([]), "{bad}");
    }
}

#[test]
fn normalizes_null_content_when_loading_custom_message_entries() {
    let entry = json!({
        "type": "custom_message", "id": "entry-1", "parentId": null,
        "timestamp": "2026-01-01T00:00:00.000Z", "customType": "test",
        "content": null, "display": false,
    });
    let message = first(&entry);
    assert_eq!(message["role"], "custom");
    assert_eq!(message["content"], json!([]));
}

#[test]
fn keeps_valid_message_content_untouched_when_loading_session_entries() {
    let message = first(&message_entry(
        json!({"role": "user", "content": "hello", "timestamp": 1}),
    ));
    assert_eq!(message["role"], "user");
    assert_eq!(message["content"], "hello");
}
