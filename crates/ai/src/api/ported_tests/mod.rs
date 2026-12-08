use serde_json::{Value, json};

use crate::types::{Model, TranscriptContext};
use crate::utils::transcript::normalize_context;

mod allocation_count;
mod clamp_max_tokens;
mod compat_targets;
mod completions_reasoning;
mod context_estimate;
mod error_body;
mod identity;
mod lax_message_content;
mod openrouter_cost;
mod provider_retry;
mod session_limits;
mod sse_decoder;
mod streaming_json;
mod streaming_json_changes;
mod system_message_replay;
mod text;
mod transcript_tool_boundary;
mod transform_messages;

pub(super) fn model(props: Value) -> Model {
    let mut model = json!({
        "id": "test-model",
        "name": "Test Model",
        "api": "openai-completions",
        "provider": "openai",
        "baseUrl": "https://example.invalid/v1",
        "reasoning": false,
        "input": ["text"],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": 128000,
        "maxTokens": 16000,
    });
    for (key, value) in props.as_object().expect("model props") {
        model[key] = value.clone();
    }
    serde_json::from_value(model).expect("model")
}

pub(super) fn context(value: Value) -> TranscriptContext {
    normalize_context(serde_json::from_value(value).expect("context"))
}

pub(super) fn assistant_with_usage(timestamp: i64, total_tokens: i64) -> Value {
    json!({
        "role": "assistant",
        "content": [{"type": "text", "text": "kept"}],
        "api": "openai-responses",
        "provider": "openai",
        "model": "test-model",
        "usage": {
            "input": total_tokens, "output": 0, "cacheRead": 0, "cacheWrite": 0,
            "totalTokens": total_tokens,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        },
        "stopReason": "stop",
        "timestamp": timestamp,
    })
}
