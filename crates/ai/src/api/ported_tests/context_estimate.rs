use serde_json::json;

use super::{assistant_with_usage, context, model};
use crate::api::simple_options::clamp_max_tokens_to_context;
use crate::utils::estimate::estimate_context_tokens;

fn limited_model() -> crate::types::Model {
    model(json!({
        "api": "openai-responses",
        "contextWindow": 10_000,
        "maxTokens": 8_000,
    }))
}

#[test]
fn reserves_3_5_characters_per_token_for_new_text_when_limiting_output() {
    let context = context(json!({"messages": [
        assistant_with_usage(100, 2_000),
        {"role": "user", "content": "x".repeat(3_500), "timestamp": 200},
    ]}));
    assert_eq!(estimate_context_tokens(&context), 3_000);
    assert_eq!(
        clamp_max_tokens_to_context(&limited_model(), &context, 8_000),
        2_904
    );
}

#[test]
fn ignores_stale_assistant_usage_after_a_newer_message_is_inserted_before_it() {
    let context = context(json!({
        "systemPrompt": "system",
        "messages": [
            {"role": "user", "content": "summary", "timestamp": 200},
            assistant_with_usage(100, 9_500),
            {"role": "user", "content": "x".repeat(4_000), "timestamp": 300},
        ],
    }));
    assert_eq!(estimate_context_tokens(&context), 1_149);
    assert_eq!(
        clamp_max_tokens_to_context(&limited_model(), &context, 8_000),
        4_755
    );
}

#[test]
fn uses_assistant_usage_again_after_a_response_to_the_inserted_context() {
    let context = context(json!({"messages": [
        {"role": "user", "content": "summary", "timestamp": 200},
        assistant_with_usage(100, 9_500),
        {"role": "user", "content": "new prompt", "timestamp": 300},
        assistant_with_usage(400, 2_000),
        {"role": "user", "content": "tail", "timestamp": 500},
    ]}));
    assert_eq!(estimate_context_tokens(&context), 2_002);
}
