use pixy_identity::{APP_VERSION, PROVIDER_USER_AGENT_VERSION_PREFIX};
use serde_json::json;

use crate::{
    completions_support::{
        assert_subset, builtin, builtin_ids, completions_model, levels, model_value, ok_script,
        responses_completed, run_responses, run_stream,
    },
    provider_support::{Script, context, message},
};

fn user_agent_prefix() -> String {
    format!("{PROVIDER_USER_AGENT_VERSION_PREFIX}{APP_VERSION} (")
}

fn hello() -> pixy_ai::types::TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "hello", "timestamp": 1}),
        )],
        vec![],
    )
}

fn script() -> std::sync::Arc<Script> {
    Script::constant(responses_completed)
}

async fn captured(
    id: &str,
    context: pixy_ai::types::TranscriptContext,
    extra: serde_json::Value,
) -> crate::completions_support::Outcome {
    let outcome = run_responses(&builtin("xai", id), context, extra, script()).await;
    assert_eq!(outcome.message["stopReason"], "stop", "{}", outcome.message);
    outcome
}

#[test]
fn excludes_retired_and_redundant_models_from_the_built_in_catalog() {
    let ids = builtin_ids("xai");
    for retired in [
        "grok-3",
        "grok-3-fast",
        "grok-4.20-0309-non-reasoning",
        "grok-4.20-0309-reasoning",
        "grok-build-0.1",
        "grok-code-fast-1",
    ] {
        assert!(!ids.iter().any(|id| id == retired), "{retired}");
    }
}

#[test]
fn routes_every_built_in_xai_model_through_responses() {
    for model in pixy_ai::providers::all::get_builtin_models("xai") {
        assert_eq!(model.api, "openai-responses", "{}", model.id);
    }
    for id in ["grok-4.5", "grok-4.6", "grok-4.7"] {
        assert_eq!(
            levels(&builtin("xai", id)),
            ["low", "medium", "high", "xhigh"],
            "{id}"
        );
    }
    assert_eq!(
        levels(&builtin("xai", "grok-4.3")),
        ["off", "low", "medium", "high", "xhigh"]
    );
}

#[test]
fn includes_grok_4_7_capabilities_and_long_context_pricing() {
    assert_subset(
        &model_value(&builtin("xai", "grok-4.7")),
        &json!({
            "api": "openai-responses",
            "reasoning": true,
            "input": ["text", "image"],
            "contextWindow": 500000,
            "maxTokens": 500000,
            "cost": {
                "input": 2, "output": 6, "cacheRead": 0.5,
                "tiers": [{"inputTokensAbove": 200000, "input": 4, "output": 12, "cacheRead": 1}],
            },
        }),
        "grok-4.7",
    );
}

#[tokio::test]
async fn uses_responses_with_bearer_auth_and_xai_compatible_request_fields() {
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are a careful coding assistant.",
            "messages": [{"role": "user", "content": "hello", "timestamp": 1}],
        }))
        .expect("context"),
    );
    let outcome = captured(
        "grok-4.5",
        context,
        json!({
            "apiKey": "xai-test-token",
            "sessionId": "pi-session-123",
            "cacheRetention": "long",
            "reasoningEffort": "medium",
        }),
    )
    .await;
    assert_eq!(outcome.request().url, "https://api.x.ai/v1/responses");
    assert_eq!(
        outcome.header("authorization"),
        Some("Bearer xai-test-token")
    );
    assert!(
        outcome
            .header("user-agent")
            .is_some_and(|agent| agent.starts_with(&user_agent_prefix()))
    );
    assert_eq!(outcome.header("session-id"), Some("pi-session-123"));
    assert_eq!(outcome.header("session_id"), None);
    assert_subset(
        &outcome.request().body,
        &json!({
            "model": "grok-4.5",
            "store": false,
            "stream": true,
            "prompt_cache_key": "pi-session-123",
            "reasoning": {"effort": "medium"},
            "include": ["reasoning.encrypted_content"],
        }),
        "body",
    );
    assert!(
        outcome
            .request()
            .body
            .get("prompt_cache_retention")
            .is_none()
    );
    let input = outcome.request().body["input"].as_array().expect("input");
    assert!(input.iter().any(|item| {
        item["role"] == "developer" && item["content"] == "You are a careful coding assistant."
    }));
}

#[tokio::test]
async fn requests_encrypted_reasoning_without_an_effort_override() {
    let outcome = captured("grok-4.5", hello(), json!({"apiKey": "xai-test-token"})).await;
    assert_subset(
        &outcome.request().body,
        &json!({"model": "grok-4.5", "store": false, "include": ["reasoning.encrypted_content"]}),
        "body",
    );
    assert!(outcome.request().body.get("reasoning").is_none());
}

#[tokio::test]
async fn omits_encrypted_reasoning_when_reasoning_or_the_provider_default_is_unavailable() {
    for (provider, reasoning) in [("xai", false), ("custom", true)] {
        let mut model = builtin("xai", "grok-4.5");
        model.provider = provider.into();
        model.reasoning = reasoning;
        let outcome = run_responses(&model, hello(), json!({"apiKey": "test-key"}), script()).await;
        assert_eq!(outcome.message["stopReason"], "stop", "{provider}");
        assert!(
            outcome.request().body.get("include").is_none(),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn uses_responses_for_grok_4_7_with_xhigh_effort_and_encrypted_reasoning() {
    let outcome = captured(
        "grok-4.7",
        hello(),
        json!({"apiKey": "xai-test-token", "reasoningEffort": "xhigh"}),
    )
    .await;
    assert_eq!(outcome.request().url, "https://api.x.ai/v1/responses");
    assert_subset(
        &outcome.request().body,
        &json!({
            "model": "grok-4.7", "store": false, "stream": true,
            "reasoning": {"effort": "xhigh"},
            "include": ["reasoning.encrypted_content"],
        }),
        "body",
    );
}

#[tokio::test]
async fn uses_responses_for_grok_4_3() {
    let outcome = captured(
        "grok-4.3",
        hello(),
        json!({"apiKey": "xai-test-token", "reasoningEffort": "low"}),
    )
    .await;
    assert_eq!(outcome.request().url, "https://api.x.ai/v1/responses");
    assert_subset(
        &outcome.request().body,
        &json!({
            "model": "grok-4.3", "store": false,
            "include": ["reasoning.encrypted_content"],
            "reasoning": {"effort": "low"},
        }),
        "body",
    );
}

#[tokio::test]
async fn uses_pi_s_user_agent_by_default_for_responses_requests() {
    let mut model = builtin("xai", "grok-4.5");
    model.provider = "openai".into();
    model.base_url = "https://api.openai.com/v1".into();
    let outcome = run_responses(&model, hello(), json!({"apiKey": "test-token"}), script()).await;
    assert_eq!(outcome.message["stopReason"], "stop");
    assert!(
        outcome
            .header("user-agent")
            .is_some_and(|agent| agent.starts_with(&user_agent_prefix()))
    );
}

#[tokio::test]
async fn lets_explicit_headers_override_the_default_responses_user_agent() {
    let outcome = captured(
        "grok-4.5",
        hello(),
        json!({"apiKey": "xai-test-token", "headers": {"User-Agent": "custom-agent"}}),
    )
    .await;
    assert_eq!(outcome.header("user-agent"), Some("custom-agent"));
}

async fn completions_user_agent(headers: Option<serde_json::Value>) -> Option<String> {
    let model = completions_model(json!({
        "id": "grok-custom", "name": "Grok Custom", "provider": "xai",
        "baseUrl": "https://api.x.ai/v1", "maxTokens": 16384,
    }));
    let extra = match headers {
        Some(headers) => json!({"apiKey": "xai-test-token", "headers": headers}),
        None => json!({"apiKey": "xai-test-token"}),
    };
    let outcome = run_stream(&model, hello(), extra, ok_script()).await;
    assert_eq!(outcome.message["stopReason"], "stop", "{}", outcome.message);
    outcome.header("user-agent").map(str::to_owned)
}

#[tokio::test]
async fn uses_pi_s_user_agent_by_default_for_completions_requests() {
    let agent = completions_user_agent(None).await.expect("user agent");
    assert!(agent.starts_with(&user_agent_prefix()), "{agent}");
}

#[tokio::test]
async fn lets_explicit_headers_override_the_default_completions_user_agent() {
    assert_eq!(
        completions_user_agent(Some(json!({"User-Agent": "custom-agent"})))
            .await
            .as_deref(),
        Some("custom-agent")
    );
}
