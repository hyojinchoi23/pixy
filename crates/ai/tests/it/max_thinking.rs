use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_ai::{
    api::openai_codex_responses,
    models::clamp_thinking_level,
    types::{StreamHooks, ThinkingLevel},
    utils::transcript::normalize_context,
};
use serde_json::{Value, json};

use crate::{
    completions_support::{assert_subset, builtin, completions_model, level_map, levels},
    provider_support::{Capture, collect},
};

fn mock_token() -> String {
    let payload = STANDARD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acc_test"}}).to_string(),
    );
    format!("aaa.{payload}.bbb")
}

async fn capture_codex_max_request(id: &str) -> Value {
    let model = builtin("openai-codex", id);
    let capture = Capture::failing();
    let mut options = pixy_ai::types::SimpleStreamOptions {
        reasoning: Some(ThinkingLevel::Max),
        ..Default::default()
    };
    options.stream.api_key = Some(mock_token());
    options.stream.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let transcript = normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are a helpful assistant.",
            "messages": [{"role": "user", "content": "Hello", "timestamp": 1}],
        }))
        .expect("context"),
    );
    let stream = openai_codex_responses::stream_simple(Arc::new(model), transcript, options)
        .expect("stream");
    let _ = collect(stream).await;
    capture.payload()
}

#[test]
fn is_opt_in_for_ordinary_reasoning_models() {
    let model = completions_model(
        json!({"id": "ordinary-reasoning", "provider": "test", "reasoning": true}),
    );
    assert_eq!(levels(&model), ["off", "minimal", "low", "medium", "high"]);
    assert_eq!(
        clamp_thinking_level(&model, ThinkingLevel::Max),
        ThinkingLevel::High
    );
}

#[test]
fn exposes_xhigh_and_max_for_openai_codex_models() {
    for id in [
        "gpt-5.6-luna",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-6-luna",
        "gpt-6-sol",
    ] {
        let model = builtin("openai-codex", id);
        assert_subset(
            &level_map(&model),
            &json!({"xhigh": "xhigh", "max": "max"}),
            id,
        );
        assert_eq!(
            levels(&model),
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"],
            "{id}"
        );
    }
}

#[test]
fn supports_a_hole_between_high_and_max() {
    let model = completions_model(json!({
        "id": "high-and-max",
        "provider": "test",
        "reasoning": true,
        "thinkingLevelMap": {"xhigh": null, "max": "max"},
    }));
    assert_eq!(
        levels(&model),
        ["off", "minimal", "low", "medium", "high", "max"]
    );
    assert_eq!(
        clamp_thinking_level(&model, ThinkingLevel::Xhigh),
        ThinkingLevel::Max
    );
}

#[tokio::test]
async fn sends_max_as_the_initial_reasoning_effort() {
    for id in [
        "gpt-5.6-sol",
        "gpt-6-astra",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
    ] {
        let payload = capture_codex_max_request(id).await;
        assert_subset(
            &payload,
            &json!({"reasoning": {"effort": "max", "summary": "auto"}}),
            id,
        );
        let input = payload["input"].as_array().cloned().unwrap_or_default();
        assert!(
            !input
                .iter()
                .any(|item| item["type"] == "configuration_update"),
            "{id}"
        );
    }
}
