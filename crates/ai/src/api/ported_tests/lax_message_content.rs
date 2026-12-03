use serde_json::{Value, json};

use super::model;
use crate::api::transform_messages::transform_messages;
use crate::types::Message;

#[test]
fn normalizes_null_missing_content_to_an_empty_array_instead_of_crashing() {
    let messages: Vec<Message> = serde_json::from_value(json!([
        {"role": "user", "content": null, "timestamp": 1},
        {
            "role": "assistant",
            "content": null,
            "api": "openai-completions",
            "provider": "openai",
            "model": "test-model",
            "usage": {
                "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
            },
            "stopReason": "stop",
            "timestamp": 2,
        },
        {
            "role": "toolResult",
            "toolCallId": "call_1",
            "toolName": "web_search",
            "isError": false,
            "timestamp": 3,
        },
    ]))
    .expect("lax messages");

    let result = transform_messages(&messages, &model(json!({})));

    assert_eq!(result.len(), 3);
    for message in &result {
        let value = serde_json::to_value(message).expect("message");
        assert_eq!(value["content"], Value::Array(vec![]), "{value}");
    }
}
