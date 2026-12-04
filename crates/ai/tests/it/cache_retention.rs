use pixy_ai::{types::TranscriptContext, utils::transcript::normalize_context};
use serde_json::{Value, json};

use crate::{
    completions_support::{
        Outcome, builtin, builtin_ids, model_value, ok_script, responses_completed, run_responses,
        run_stream,
    },
    provider_support::{Script, model},
};

fn context() -> TranscriptContext {
    normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are a helpful assistant.",
            "messages": [{"role": "user", "content": "Hello", "timestamp": 1}],
        }))
        .expect("context"),
    )
}

async fn responses(model: &pixy_ai::types::Model, options: Value) -> Outcome {
    run_responses(
        model,
        context(),
        options,
        Script::constant(responses_completed),
    )
    .await
}

fn with_compat(base: &pixy_ai::types::Model, compat: Value) -> pixy_ai::types::Model {
    let mut value = model_value(base);
    value["compat"] = compat;
    model(value)
}

fn with_base_url(base: &pixy_ai::types::Model, url: &str) -> pixy_ai::types::Model {
    let mut value = model_value(base);
    value["baseUrl"] = json!(url);
    model(value)
}

#[test]
fn does_not_enable_cache_warming_from_the_documented_ttl_alone() {
    for id in [
        "gpt-5.6-luna",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-6-astra",
        "gpt-6-luna",
        "gpt-6-sol",
        "gpt-6.1-terra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
    ] {
        assert!(
            builtin("openai", id).prompt_cache.is_none(),
            "{id} must not enable cache warming"
        );
    }
}

#[tokio::test]
async fn responses_sets_prompt_cache_retention_for_non_api_open_ai_base_urls_by_default() {
    let proxy = with_base_url(
        &builtin("openai", "gpt-4o-mini"),
        "https://my-proxy.example.com/v1",
    );
    let outcome = responses(
        &proxy,
        json!({"apiKey": "sk-fake-key", "env": {(pixy_identity::ENV_CACHE_RETENTION): "long"}}),
    )
    .await;
    assert_eq!(outcome.payload["prompt_cache_retention"], json!("24h"));
}

#[tokio::test]
async fn responses_omits_prompt_cache_retention_when_long_retention_is_unsupported() {
    let model = with_compat(
        &builtin("openai", "gpt-4o-mini"),
        json!({"supportsLongCacheRetention": false}),
    );
    let outcome = responses(
        &model,
        json!({"apiKey": "sk-fake-key", "cacheRetention": "long", "sessionId": "session-compat-false"}),
    )
    .await;
    assert!(outcome.payload.get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn responses_omits_prompt_cache_key_and_disables_implicit_writes_when_retention_is_none() {
    let outcome = responses(
        &builtin("openai", "gpt-5.6-sol"),
        json!({"apiKey": "sk-fake-key", "cacheRetention": "none", "sessionId": "session-1"}),
    )
    .await;
    assert!(outcome.payload.get("prompt_cache_key").is_none());
    assert!(outcome.payload.get("prompt_cache_retention").is_none());
    assert_eq!(
        outcome.payload["prompt_cache_options"],
        json!({"mode": "explicit"})
    );
}

#[tokio::test]
async fn responses_omits_prompt_cache_options_for_models_that_reject_it() {
    let outcome = responses(
        &builtin("openai", "gpt-4o-mini"),
        json!({"apiKey": "sk-fake-key", "cacheRetention": "none", "sessionId": "session-1"}),
    )
    .await;
    assert!(outcome.payload.get("prompt_cache_key").is_none());
    assert!(outcome.payload.get("prompt_cache_options").is_none());
}

#[tokio::test]
async fn responses_uses_the_supported_long_cache_field_for_each_model() {
    let cases = [
        ("gpt-4o-mini", Some("24h"), None),
        ("gpt-6-astra", None, Some(json!({"ttl": "30m"}))),
        ("gpt-6-sol", None, Some(json!({"ttl": "30m"}))),
        ("gpt-6-luna", None, Some(json!({"ttl": "30m"}))),
    ];
    for (id, retention, options) in cases {
        let outcome = responses(
            &builtin("openai", id),
            json!({"apiKey": "sk-fake-key", "cacheRetention": "long", "sessionId": "session-2"}),
        )
        .await;
        assert_eq!(
            outcome.payload["prompt_cache_key"],
            json!("session-2"),
            "{id}"
        );
        assert_eq!(
            outcome.payload.get("prompt_cache_retention"),
            retention.map(|value| json!(value)).as_ref(),
            "{id}"
        );
        assert_eq!(
            outcome.payload.get("prompt_cache_options"),
            options.as_ref(),
            "{id}"
        );
    }
}

fn completions_model(compat: Option<Value>) -> pixy_ai::types::Model {
    let mut value = json!({
        "id": "test-model",
        "name": "Test Model",
        "api": "openai-completions",
        "provider": "test-openai-completions",
        "baseUrl": "https://my-proxy.example.com/v1",
        "reasoning": false,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000,
        "maxTokens": 4096,
    });
    if let Some(compat) = compat {
        value["compat"] = compat;
    }
    model(value)
}

#[tokio::test]
async fn completions_sets_prompt_cache_retention_for_non_api_open_ai_base_urls_by_default() {
    let outcome = run_stream(
        &completions_model(None),
        context(),
        json!({"apiKey": "fake-key", "cacheRetention": "long", "sessionId": "session-completions"}),
        ok_script(),
    )
    .await;
    assert_eq!(
        outcome.payload["prompt_cache_key"],
        json!("session-completions")
    );
    assert_eq!(outcome.payload["prompt_cache_retention"], json!("24h"));
}

#[tokio::test]
async fn completions_omits_prompt_cache_retention_when_long_retention_is_unsupported() {
    let outcome = run_stream(
        &completions_model(Some(json!({"supportsLongCacheRetention": false}))),
        context(),
        json!({"apiKey": "fake-key", "cacheRetention": "long", "sessionId": "session-completions-false"}),
        ok_script(),
    )
    .await;
    assert!(outcome.payload.get("prompt_cache_key").is_none());
    assert!(outcome.payload.get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn completions_omits_long_cache_retention_for_opencode_models_that_reject_it() {
    for id in ["deepseek-v4.1-flash", "deepseek-v4-pro", "minimax-m2.7"] {
        assert!(builtin_ids("opencode").contains(&id.to_owned()), "{id}");
        let model = builtin("opencode", id);
        assert_eq!(
            model_value(&model)["compat"]["supportsLongCacheRetention"],
            json!(false),
            "{id}"
        );
        let outcome = run_stream(
            &model,
            context(),
            json!({"apiKey": "fake-key", "cacheRetention": "long", "sessionId": "session-opencode-long-cache-unsupported"}),
            ok_script(),
        )
        .await;
        assert!(outcome.payload.get("prompt_cache_key").is_none(), "{id}");
        assert!(
            outcome.payload.get("prompt_cache_retention").is_none(),
            "{id}"
        );
    }
}

#[tokio::test]
async fn completions_omits_the_strict_field_on_tools_for_cerebras_models() {
    let context = normalize_context(
        serde_json::from_value(json!({
            "messages": [
                {
                    "role": "system",
                    "content": "test",
                    "toolsAdded": [
                        {
                            "name": "t1",
                            "description": "strict tool",
                            "parameters": {"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]},
                            "constrainedSampling": {"type": "json_schema", "strict": "prefer"},
                        },
                        {
                            "name": "t2",
                            "description": "non-strict tool",
                            "parameters": {"type": "object", "properties": {"y": {"type": "string"}}, "required": ["y"]},
                        },
                    ],
                    "timestamp": 0,
                },
                {"role": "user", "content": "hello", "timestamp": 1},
            ],
        }))
        .expect("context"),
    );
    for id in ["gpt-oss-120b", "qwen-3.8-27b"] {
        let model = builtin("cerebras", id);
        assert!(
            model_value(&model)["compat"]
                .get("supportsStrictMode")
                .is_none_or(Value::is_null),
            "{id}"
        );
        let outcome = run_stream(
            &model,
            context.clone(),
            json!({"apiKey": "fake-key", "sessionId": "test"}),
            ok_script(),
        )
        .await;
        let tools = outcome.payload["tools"].as_array().expect("tools");
        assert!(!tools.is_empty(), "{id}");
        for tool in tools {
            assert!(tool["function"].get("strict").is_none(), "{id}");
        }
    }
}
