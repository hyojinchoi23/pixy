use pixy_ai::{
    auth::context::EnvContext,
    env_api_keys::{find_env_keys, get_env_api_key},
    types::ProviderEnv,
};
use serde_json::{Value, json};

use crate::{
    completions_support::{
        Outcome, builtin, level_map, levels, ok_script, run_anthropic, run_simple,
    },
    provider_support::{Reply, Script, context, message, model},
};

fn user_context() -> pixy_ai::types::TranscriptContext {
    context(
        vec![message(json!({"role": "user", "content": "test"}))],
        vec![],
    )
}

fn empty_sse() -> std::sync::Arc<Script> {
    Script::constant(|| Reply::sse(""))
}

fn lookup_tool() -> Value {
    json!({
        "name": "lookup",
        "description": "Look up a value",
        "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
    })
}

fn tool_context() -> pixy_ai::types::TranscriptContext {
    let tool: pixy_ai::types::Tool = serde_json::from_value(lookup_tool()).expect("tool");
    context(
        vec![message(json!({"role": "user", "content": "Use the tool"}))],
        vec![std::sync::Arc::new(tool)],
    )
}

fn fireworks_model(compat: Value) -> pixy_ai::types::Model {
    model(json!({
        "id": "accounts/fireworks/models/kimi-k2p6",
        "name": "Kimi K2.6",
        "api": "anthropic-messages",
        "provider": "fireworks",
        "baseUrl": "http://127.0.0.1:0",
        "reasoning": true,
        "input": ["text", "image"],
        "cost": {"input": 0.95, "output": 4, "cacheRead": 0.16, "cacheWrite": 0},
        "contextWindow": 262000,
        "maxTokens": 262000,
        "compat": compat,
    }))
}

fn fireworks_compat() -> Value {
    json!({
        "allowEmptySignature": true,
        "sendSessionAffinityHeaders": true,
        "supportsEagerToolInputStreaming": false,
        "supportsCacheControlOnTools": false,
        "supportsLongCacheRetention": false,
    })
}

fn anthropic_model() -> pixy_ai::types::Model {
    model(json!({
        "id": "claude-opus-4-8",
        "name": "Claude Opus 4.8",
        "api": "anthropic-messages",
        "provider": "anthropic",
        "baseUrl": "http://127.0.0.1:0",
        "reasoning": true,
        "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 200000,
        "maxTokens": 32000,
    }))
}

fn open_router_model() -> pixy_ai::types::Model {
    let mut value = serde_json::to_value(anthropic_model()).expect("model");
    value["id"] = json!("anthropic/claude-opus-4.8");
    value["provider"] = json!("openrouter");
    value["baseUrl"] = json!("https://openrouter.ai/api");
    model(value)
}

async fn capture(
    model: &pixy_ai::types::Model,
    context: pixy_ai::types::TranscriptContext,
    extra: Value,
) -> Outcome {
    let mut options = json!({"cacheRetention": "short"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        options[key] = value.clone();
    }
    run_anthropic(model, context, options, empty_sse()).await
}

const GLM: &str = "accounts/fireworks/models/glm-5p3";
const GLM_FAST: &str = "accounts/fireworks/routers/glm-5p3-fast";
const KIMI: &str = "accounts/fireworks/models/kimi-k3";
const KIMI_FAST: &str = "accounts/fireworks/routers/kimi-k3-fast";

#[test]
fn registers_non_glm_non_kimi_k3_models_via_anthropic_compatible_messages_api() {
    let model = builtin("fireworks", "accounts/fireworks/models/deepseek-v4p1-flash");
    assert_eq!(model.api, "anthropic-messages");
    assert_eq!(model.provider, "fireworks");
    assert_eq!(model.base_url, "https://api.fireworks.ai/inference");
    assert!(model.reasoning);
    assert_eq!(
        serde_json::to_value(&model.input).expect("input"),
        json!(["text", "image"])
    );
}

#[test]
fn aligns_glm_5_3_fast_with_glm_5_3_s_open_ai_compatible_config() {
    let base = builtin("fireworks", GLM);
    let fast = builtin("fireworks", GLM_FAST);
    assert_eq!(fast.api, base.api);
    assert_eq!(fast.base_url, base.base_url);
    assert_eq!(
        serde_json::to_value(&fast.compat).expect("compat"),
        serde_json::to_value(&base.compat).expect("compat")
    );
    assert_eq!(level_map(&fast), level_map(&base));
}

#[tokio::test]
async fn omits_unsupported_long_cache_retention() {
    for id in [GLM, GLM_FAST] {
        let model = builtin("fireworks", id);
        let outcome = run_simple(
            &model,
            user_context(),
            json!({
                "apiKey": "test-fireworks-key",
                "cacheRetention": "long",
                "sessionId": "test-fireworks-session",
            }),
            ok_script(),
        )
        .await;
        assert!(
            outcome.payload.get("prompt_cache_retention").is_none(),
            "{id}"
        );
    }
}

#[tokio::test]
async fn routes_kimi_k3_through_the_open_ai_compatible_api_with_native_effort_controls() {
    let base = builtin("fireworks", KIMI);
    let fast = builtin("fireworks", KIMI_FAST);
    let compat = json!({
        "supportsStore": false,
        "supportsStrictMode": true,
        "requiresReasoningContentOnAssistantMessages": true,
        "thinkingFormat": "openai",
        "supportsMidConvoSystemMessages": true,
        "supportsMidConvoToolAdditions": true,
        "sendSessionAffinityHeaders": true,
        "supportsLongCacheRetention": false,
    });
    let thinking_level_map = json!({
        "off": null, "minimal": null, "low": "low", "medium": null,
        "high": "high", "xhigh": null, "max": "max",
    });
    assert_eq!(base.api, "openai-completions");
    assert_eq!(base.base_url, "https://api.fireworks.ai/inference/v1");
    assert_eq!(serde_json::to_value(&base.compat).expect("compat"), compat);
    assert_eq!(level_map(&base), thinking_level_map);
    assert_eq!(fast.api, base.api);
    assert_eq!(fast.base_url, base.base_url);
    assert_eq!(serde_json::to_value(&fast.compat).expect("compat"), compat);
    assert_eq!(level_map(&fast), thinking_level_map);

    let outcome = run_simple(
        &base,
        user_context(),
        json!({"apiKey": "test-fireworks-key", "reasoning": "max"}),
        ok_script(),
    )
    .await;
    assert_eq!(outcome.payload["reasoning_effort"], "max");
}

#[tokio::test]
async fn sends_native_messages_effort_levels() {
    for (id, expected) in [
        (
            "accounts/fireworks/models/deepseek-v4p1-flash",
            vec!["off", "low", "high", "max"],
        ),
        (
            "accounts/fireworks/models/qwen3p8-max",
            vec!["off", "low", "medium", "xhigh"],
        ),
        (
            "accounts/fireworks/models/qwen3p8-2p4t-a95b",
            vec!["off", "low", "medium", "xhigh"],
        ),
    ] {
        let model = builtin("fireworks", id);
        assert_eq!(model.api, "anthropic-messages");
        assert_eq!(
            serde_json::to_value(&model.compat).expect("compat")["forceAdaptiveThinking"],
            true
        );
        assert_eq!(levels(&model), expected, "{id}");
        for level in expected {
            let extra = if level == "off" {
                json!({"apiKey": "test-fireworks-key"})
            } else {
                json!({"apiKey": "test-fireworks-key", "reasoning": level})
            };
            let outcome = run_simple(&model, user_context(), extra, empty_sse()).await;
            let expected_thinking = if level == "off" {
                json!({"type": "disabled"})
            } else {
                json!({"type": "adaptive", "display": "summarized"})
            };
            assert_eq!(
                outcome.payload["thinking"], expected_thinking,
                "{id} {level}"
            );
            let output_config = outcome.payload.get("output_config").cloned();
            if level == "off" {
                assert_eq!(output_config, None, "{id} {level}");
            } else {
                assert_eq!(
                    output_config,
                    Some(json!({"effort": level})),
                    "{id} {level}"
                );
            }
        }
    }
}

#[test]
fn exposes_distinct_native_effort_levels() {
    for id in [GLM, GLM_FAST, KIMI, KIMI_FAST] {
        assert_eq!(
            levels(&builtin("fireworks", id)),
            ["low", "high", "max"],
            "{id}"
        );
    }
}

#[tokio::test]
async fn keeps_non_adaptive_messages_models_on_budget_based_thinking() {
    let model = fireworks_model(fireworks_compat());
    assert!(
        serde_json::to_value(&model.compat)
            .expect("compat")
            .get("forceAdaptiveThinking")
            .is_none_or(Value::is_null)
    );
    let outcome = run_simple(
        &model,
        user_context(),
        json!({"apiKey": "test-fireworks-key", "reasoning": "high"}),
        empty_sse(),
    )
    .await;
    assert_eq!(
        outcome.payload["thinking"],
        json!({"type": "enabled", "budget_tokens": 16384, "display": "summarized"})
    );
    assert!(outcome.payload.get("output_config").is_none());
}

#[test]
fn resolves_fireworks_api_key_from_the_environment() {
    let ctx = EnvContext::new(
        |name: &str| (name == "FIREWORKS_API_KEY").then(|| "test-fireworks-key".into()),
        None,
    );
    let overrides = ProviderEnv::new();
    assert_eq!(
        find_env_keys("fireworks", &ctx, &overrides),
        Some(vec!["FIREWORKS_API_KEY"])
    );
    assert_eq!(
        get_env_api_key("fireworks", &ctx, &overrides).as_deref(),
        Some("test-fireworks-key")
    );
}

#[test]
fn sets_fireworks_specific_compat_for_session_affinity_and_unsupported_tool_fields() {
    let model = builtin("fireworks", "accounts/fireworks/models/deepseek-v4p1-flash");
    let compat = serde_json::to_value(&model.compat).expect("compat");
    assert_eq!(compat["sendSessionAffinityHeaders"], true);
    assert_eq!(compat["supportsEagerToolInputStreaming"], false);
    assert_eq!(compat["supportsCacheControlOnTools"], false);
    assert_eq!(compat["supportsLongCacheRetention"], false);
    assert_eq!(compat["allowEmptySignature"], true);
}

#[tokio::test]
async fn sends_x_session_affinity_header_for_fireworks_models() {
    let outcome = capture(
        &fireworks_model(fireworks_compat()),
        tool_context(),
        json!({"sessionId": "fireworks-session-1"}),
    )
    .await;
    assert_eq!(
        outcome.header("x-session-affinity"),
        Some("fireworks-session-1")
    );
}

#[tokio::test]
async fn omits_x_session_affinity_header_for_native_anthropic_models() {
    let outcome = capture(
        &anthropic_model(),
        tool_context(),
        json!({"sessionId": "anthropic-session-1"}),
    )
    .await;
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn omits_x_session_affinity_header_when_cache_retention_is_none() {
    let outcome = capture(
        &fireworks_model(fireworks_compat()),
        tool_context(),
        json!({"sessionId": "fireworks-session-2", "cacheRetention": "none"}),
    )
    .await;
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn sends_only_x_session_id_for_open_router_models() {
    let outcome = capture(
        &open_router_model(),
        tool_context(),
        json!({"sessionId": "openrouter-session-1"}),
    )
    .await;
    assert_eq!(outcome.header("x-session-id"), Some("openrouter-session-1"));
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn omits_open_router_session_headers_when_cache_retention_is_none() {
    let outcome = capture(
        &open_router_model(),
        tool_context(),
        json!({"sessionId": "openrouter-session-2", "cacheRetention": "none"}),
    )
    .await;
    assert_eq!(outcome.header("x-session-id"), None);
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn allows_open_router_session_headers_to_be_disabled() {
    let mut value = serde_json::to_value(open_router_model()).expect("model");
    value["compat"] = json!({"sendSessionAffinityHeaders": false});
    let outcome = capture(
        &model(value),
        tool_context(),
        json!({"sessionId": "openrouter-session-3"}),
    )
    .await;
    assert_eq!(outcome.header("x-session-id"), None);
}

fn tools(outcome: &Outcome) -> Vec<Value> {
    outcome.request().body["tools"]
        .as_array()
        .cloned()
        .expect("tools")
}

#[tokio::test]
async fn omits_cache_control_on_tools_for_fireworks_models() {
    let outcome = capture(
        &fireworks_model(fireworks_compat()),
        tool_context(),
        json!({}),
    )
    .await;
    let tools = tools(&outcome);
    assert!(tools.last().expect("tool").get("cache_control").is_none());
}

#[tokio::test]
async fn omits_eager_input_streaming_on_tools_for_fireworks_models() {
    let outcome = capture(
        &fireworks_model(fireworks_compat()),
        tool_context(),
        json!({}),
    )
    .await;
    for tool in tools(&outcome) {
        assert!(tool.get("eager_input_streaming").is_none());
    }
}

#[tokio::test]
async fn sends_cache_control_on_tools_for_native_anthropic_models() {
    let outcome = capture(&anthropic_model(), tool_context(), json!({})).await;
    let tools = tools(&outcome);
    assert_eq!(
        tools.last().expect("tool")["cache_control"]["type"],
        "ephemeral"
    );
}

#[tokio::test]
async fn sends_eager_input_streaming_on_tools_for_native_anthropic_models() {
    let outcome = capture(&anthropic_model(), tool_context(), json!({})).await;
    assert_eq!(tools(&outcome)[0]["eager_input_streaming"], true);
}
