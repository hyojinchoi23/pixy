use pixy_ai::types::{Model, TranscriptContext};
use serde_json::{Value, json};

use crate::{
    completions_support::{
        Outcome, ok_script, responses_completed, run_anthropic, run_responses, run_simple,
        run_stream,
    },
    provider_support::{Script, message, model},
};

fn context() -> TranscriptContext {
    crate::provider_support::context(
        vec![message(json!({"role": "user", "content": "Hello"}))],
        vec![],
    )
}

fn make_model(api: &str, sampling: Value, overrides: Value) -> Model {
    let mut props = json!({
        "id": "custom-model",
        "name": "Custom Model",
        "api": api,
        "provider": "custom-provider",
        "baseUrl": "http://127.0.0.1:9/v1",
        "reasoning": false,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000,
        "maxTokens": 16384,
    });
    if !sampling.is_null() {
        props["samplingParams"] = sampling;
    }
    for (key, value) in overrides.as_object().into_iter().flatten() {
        props[key] = value.clone();
    }
    model(props)
}

async fn direct(model: &Model, options: Value) -> Outcome {
    match model.api.as_str() {
        "openai-responses" => {
            run_responses(
                model,
                context(),
                options,
                Script::constant(responses_completed),
            )
            .await
        }
        "anthropic-messages" => run_anthropic(model, context(), options, ok_script()).await,
        _ => run_stream(model, context(), options, ok_script()).await,
    }
}

async fn simple(model: &Model, options: Value) -> Outcome {
    run_simple(model, context(), options, ok_script()).await
}

#[tokio::test]
async fn merges_request_sampling_params_into_the_request_body() {
    let outcome = direct(
        &make_model("openai-completions", Value::Null, json!({})),
        json!({"samplingParams": {"top_p": 0.95, "top_k": 0, "min_p": 0}}),
    )
    .await;
    assert_eq!(outcome.payload["top_p"], 0.95);
    assert_eq!(outcome.payload["top_k"], 0);
    assert_eq!(outcome.payload["min_p"], 0);
}

#[tokio::test]
async fn omits_sampling_params_when_neither_options_nor_model_set_them() {
    let outcome = direct(
        &make_model("openai-completions", Value::Null, json!({})),
        json!({}),
    )
    .await;
    assert!(outcome.payload.get("temperature").is_none());
    assert!(outcome.payload.get("top_p").is_none());
}

#[tokio::test]
async fn applies_model_level_sampling_params_with_request_keys_taking_precedence() {
    for api in ["openai-completions", "openai-responses"] {
        let outcome = direct(
            &make_model(api, json!({"top_p": 0.95, "min_p": 0.05}), json!({})),
            json!({"samplingParams": {"top_p": 0.5}}),
        )
        .await;
        assert_eq!(outcome.payload["top_p"], 0.5, "{api}");
        assert_eq!(outcome.payload["min_p"], 0.05, "{api}");
    }
}

#[tokio::test]
async fn passes_request_sampling_params_through_stream_simple() {
    let outcome = simple(
        &make_model("openai-completions", Value::Null, json!({})),
        json!({"samplingParams": {"top_p": 0.5}}),
    )
    .await;
    assert_eq!(outcome.payload["top_p"], 0.5);
}

#[tokio::test]
async fn applies_sampling_params_for_the_effective_thinking_level_over_model_defaults() {
    let outcome = simple(
        &make_model(
            "openai-completions",
            json!({"temperature": 1, "top_p": 0.95}),
            json!({
                "reasoning": true,
                "thinkingLevelMap": {"low": null, "medium": null},
                "samplingParamsByThinkingLevel": {"high": {"temperature": 0.8, "top_k": 64}},
            }),
        ),
        json!({"reasoning": "low"}),
    )
    .await;
    assert_eq!(outcome.payload["temperature"], 0.8);
    assert_eq!(outcome.payload["top_p"], 0.95);
    assert_eq!(outcome.payload["top_k"], 64);
}

#[tokio::test]
async fn applies_off_sampling_params_when_reasoning_is_disabled() {
    let outcome = simple(
        &make_model(
            "openai-completions",
            Value::Null,
            json!({"samplingParamsByThinkingLevel": {"off": {"temperature": 0.7}}}),
        ),
        json!({}),
    )
    .await;
    assert_eq!(outcome.payload["temperature"], 0.7);
}

#[tokio::test]
async fn merges_stream_option_keys_over_thinking_level_keys() {
    let outcome = simple(
        &make_model(
            "openai-completions",
            Value::Null,
            json!({
                "reasoning": true,
                "samplingParamsByThinkingLevel": {"low": {"temperature": 0.6, "top_p": 0.95}},
            }),
        ),
        json!({"reasoning": "low", "samplingParams": {"top_p": 0.5}}),
    )
    .await;
    assert_eq!(outcome.payload["temperature"], 0.6);
    assert_eq!(outcome.payload["top_p"], 0.5);
}

#[tokio::test]
async fn applies_thinking_level_params_between_model_and_request_params() {
    for api in ["openai-completions", "openai-responses"] {
        let outcome = direct(
            &make_model(
                api,
                json!({"temperature": 1, "top_p": 0.95}),
                json!({
                    "reasoning": true,
                    "samplingParamsByThinkingLevel": {"low": {"temperature": 0.6, "top_k": 64}},
                }),
            ),
            json!({"reasoningEffort": "low", "samplingParams": {"top_p": 0.5}}),
        )
        .await;
        assert_eq!(outcome.payload["temperature"], 0.6, "{api}");
        assert_eq!(outcome.payload["top_p"], 0.5, "{api}");
        assert_eq!(outcome.payload["top_k"], 64, "{api}");
    }
}

#[tokio::test]
async fn uses_medium_sampling_params_for_summary_only_responses_requests() {
    let outcome = direct(
        &make_model(
            "openai-responses",
            Value::Null,
            json!({
                "reasoning": true,
                "samplingParamsByThinkingLevel": {
                    "off": {"temperature": 0.7},
                    "medium": {"temperature": 0.8},
                },
            }),
        ),
        json!({"reasoningSummary": "auto"}),
    )
    .await;
    assert_eq!(outcome.payload["reasoning"]["effort"], "medium");
    assert_eq!(outcome.payload["temperature"], 0.8);
}

#[tokio::test]
async fn overrides_named_request_fields() {
    let outcome = direct(
        &make_model("openai-completions", Value::Null, json!({})),
        json!({"temperature": 0, "samplingParams": {"temperature": 1}}),
    )
    .await;
    assert_eq!(outcome.payload["temperature"], 1);
}

#[tokio::test]
async fn is_ignored_by_non_open_ai_compatible_apis() {
    let outcome = direct(
        &make_model("anthropic-messages", Value::Null, json!({})),
        json!({"samplingParams": {"top_p": 0.9, "top_k": 40}}),
    )
    .await;
    assert!(outcome.payload.get("top_p").is_none());
    assert!(outcome.payload.get("top_k").is_none());
}
