use pixy_ai::types::TranscriptContext;
use serde_json::{Value, json};

use crate::{
    completions_support::{builtin, model_value, ok_script, run_simple, run_via_models},
    provider_support::{context, message, model},
};

fn gpt_4o_mini(extra: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin("openai", "gpt-4o-mini"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    for (key, item) in extra.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    model(value)
}

fn hi() -> TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "hi", "timestamp": 1}),
        )],
        vec![],
    )
}

async fn payload(model: &pixy_ai::types::Model, context: TranscriptContext, extra: Value) -> Value {
    run_simple(model, context, extra, ok_script()).await.payload
}

#[tokio::test]
async fn omits_tools_field_when_context_tools_is_an_empty_array() {
    let params = payload(&gpt_4o_mini(json!({})), hi(), json!({})).await;
    assert!(params.as_object().expect("params").get("tools").is_none());
}

#[tokio::test]
async fn omits_tools_field_when_context_tools_is_undefined() {
    let normalized = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(
            json!({"messages": [{"role": "user", "content": "hi", "timestamp": 1}]}),
        )
        .expect("context"),
    );
    let params = payload(&gpt_4o_mini(json!({})), normalized, json!({})).await;
    assert!(params.as_object().expect("params").get("tools").is_none());
}

#[tokio::test]
async fn sends_default_max_tokens() {
    let model = gpt_4o_mini(json!({}));
    let params = payload(&model, hi(), json!({})).await;
    assert!(params.get("max_tokens").is_none());
    assert_eq!(
        params["max_completion_tokens"].as_f64(),
        Some(model.max_tokens as f64)
    );
}

#[tokio::test]
async fn sends_explicit_max_tokens() {
    let params = payload(&gpt_4o_mini(json!({})), hi(), json!({"maxTokens": 1234})).await;
    assert!(params.get("max_tokens").is_none());
    assert_eq!(params["max_completion_tokens"].as_f64(), Some(1234.0));
}

fn long_context() -> TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "x".repeat(8000), "timestamp": 1}),
        )],
        vec![],
    )
}

#[tokio::test]
async fn clamps_default_max_tokens_to_remaining_context() {
    let params = payload(
        &gpt_4o_mini(json!({"contextWindow": 10000, "maxTokens": 8000})),
        long_context(),
        json!({}),
    )
    .await;
    assert!(params.get("max_tokens").is_none());
    assert_eq!(params["max_completion_tokens"].as_f64(), Some(3618.0));
}

#[tokio::test]
async fn clamps_explicit_max_tokens_to_remaining_context() {
    let params = payload(
        &gpt_4o_mini(json!({"contextWindow": 10000, "maxTokens": 8000})),
        long_context(),
        json!({"maxTokens": 7000}),
    )
    .await;
    assert!(params.get("max_tokens").is_none());
    assert_eq!(params["max_completion_tokens"].as_f64(), Some(3618.0));
}

const CLOUDFLARE_ENV: [(&str, &str); 3] = [
    ("CLOUDFLARE_API_KEY", "cf-token"),
    ("CLOUDFLARE_ACCOUNT_ID", "account-id"),
    ("CLOUDFLARE_GATEWAY_ID", "gateway-id"),
];

const GATEWAY_URL: &str = "https://gateway.ai.cloudflare.com/v1/account-id/gateway-id/compat";

fn hi_value() -> Value {
    json!({"messages": [{"role": "user", "content": "hi", "timestamp": 1}]})
}

#[tokio::test]
async fn uses_conservative_open_ai_compatible_fields_for_cloudflare_ai_gateway_compat_models() {
    let model = builtin("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3");
    let outcome = run_via_models(
        &model,
        json!({
            "systemPrompt": "You are helpful.",
            "messages": [{"role": "user", "content": "hi", "timestamp": 1}],
        }),
        json!({"maxTokens": 1234, "reasoning": "high"}),
        &CLOUDFLARE_ENV,
        ok_script(),
    )
    .await;
    let params = &outcome.payload;
    assert_eq!(params["messages"][0]["role"], "system");
    assert_eq!(params["max_tokens"].as_f64(), Some(1234.0));
    assert!(params.get("max_completion_tokens").is_none());
    assert!(params.get("reasoning_effort").is_none());
    assert!(params.get("store").is_none());
    assert_eq!(
        outcome.request().url,
        format!("{GATEWAY_URL}/chat/completions")
    );
    assert!(outcome.header("authorization").is_none_or(str::is_empty));
    assert_eq!(
        outcome.header("cf-aig-authorization"),
        Some("Bearer cf-token")
    );
}

#[tokio::test]
async fn resolves_cloudflare_ai_gateway_base_url_through_provider_auth() {
    let model = builtin("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3");
    let outcome = run_via_models(&model, hi_value(), json!({}), &CLOUDFLARE_ENV, ok_script()).await;
    assert!(
        outcome.request().url.starts_with(GATEWAY_URL),
        "{}",
        outcome.request().url
    );
}

#[tokio::test]
async fn preserves_inline_upstream_authorization_for_cloudflare_ai_gateway_byok_requests() {
    let model = builtin("cloudflare-ai-gateway", "gpt-5.1");
    let outcome = run_via_models(
        &model,
        hi_value(),
        json!({"headers": {"Authorization": "Bearer upstream-token"}}),
        &CLOUDFLARE_ENV,
        ok_script(),
    )
    .await;
    assert_eq!(
        outcome.header("authorization"),
        Some("Bearer upstream-token")
    );
    assert_eq!(
        outcome.header("cf-aig-authorization"),
        Some("Bearer cf-token")
    );
}

#[tokio::test]
async fn sends_session_affinity_headers_for_workers_ai_through_cloudflare_ai_gateway() {
    let model = builtin("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3");
    let outcome = run_via_models(
        &model,
        hi_value(),
        json!({"sessionId": "session-1"}),
        &CLOUDFLARE_ENV,
        ok_script(),
    )
    .await;
    assert_eq!(outcome.header("session_id"), Some("session-1"));
    assert_eq!(outcome.header("x-client-request-id"), Some("session-1"));
    assert_eq!(outcome.header("x-session-affinity"), Some("session-1"));
}

fn tool_history() -> TranscriptContext {
    context(
        vec![
            message(json!({"role": "user", "content": "use the tool", "timestamp": 1})),
            message(json!({
                "role": "assistant",
                "content": [{"type": "toolCall", "id": "t1", "name": "noop", "arguments": {}}],
                "stopReason": "toolUse",
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                "api": "openai-completions", "provider": "openai", "model": "gpt-4o-mini", "timestamp": 2,
            })),
            message(json!({
                "role": "toolResult", "toolCallId": "t1", "toolName": "noop",
                "content": [{"type": "text", "text": "done"}], "isError": false, "timestamp": 3,
            })),
        ],
        vec![],
    )
}

#[tokio::test]
async fn omits_tools_by_default() {
    let params = payload(
        &gpt_4o_mini(json!({})),
        tool_history(),
        json!({"apiKey": "test"}),
    )
    .await;
    assert!(params.get("tools").is_none());
}

#[tokio::test]
async fn sends_empty_tools_when_compat_requires_tools_with_tool_history_is_set() {
    let params = payload(
        &gpt_4o_mini(json!({"compat": {"requiresToolsWithToolHistory": true}})),
        tool_history(),
        json!({"apiKey": "test"}),
    )
    .await;
    assert_eq!(params["tools"], json!([]));
}
