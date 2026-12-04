use std::sync::Arc;

use pixy_ai::types::TranscriptContext;
use serde_json::{Value, json};

use crate::{
    completions_support::{
        Outcome, assert_subset, builtin, model_value, run_responses, run_simple,
    },
    provider_support::{Reply, Script, context, message, model},
};

fn done_script() -> Arc<Script> {
    Script::constant(|| Reply::sse("data: [DONE]\n\n"))
}

fn hi_with_system() -> TranscriptContext {
    pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "sys",
            "messages": [{"role": "user", "content": "hi", "timestamp": 1}],
        }))
        .expect("context"),
    )
}

async fn capture(
    model: &pixy_ai::types::Model,
    context: TranscriptContext,
    extra: Value,
) -> Outcome {
    let mut options = json!({"apiKey": "sk-test-key"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        options[key] = value.clone();
    }
    run_responses(model, context, options, done_script()).await
}

fn variant(provider: &str, id: &str, extra: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin(provider, id));
    for (key, item) in extra.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    model(value)
}

#[tokio::test]
async fn omits_reasoning_when_no_reasoning_is_requested() {
    let outcome = capture(
        &builtin("github-copilot", "gpt-6-sol"),
        hi_with_system(),
        json!({}),
    )
    .await;
    assert!(
        outcome.payload.get("reasoning").is_none(),
        "{}",
        outcome.payload
    );
}

#[tokio::test]
async fn captures_copilot_responses_with_reasoning_off_and_dynamic_headers() {
    let transcript = context(
        vec![message(json!({"role": "user", "content": [
            {"type": "image", "mimeType": "image/png", "data": "encoded"}
        ], "timestamp": 1}))],
        vec![],
    );
    for (provider, reasoning, initiator, intent, vision) in [
        (
            "github-copilot",
            None,
            Some("user"),
            Some("conversation-edits"),
            Some("true"),
        ),
        (
            "custom",
            Some(json!({"effort": "none"})),
            Some("model"),
            None,
            None,
        ),
    ] {
        let model = variant(
            "github-copilot",
            "gpt-6-sol",
            json!({"provider": provider, "reasoning": true, "thinkingLevelMap": {},
                "headers": {"x-initiator": "model"}}),
        );
        let outcome = run_simple(
            &model,
            transcript.clone(),
            json!({"reasoning": "off"}),
            done_script(),
        )
        .await;
        assert_eq!(outcome.requests.len(), 1);
        assert_eq!(outcome.request().body.get("reasoning"), reasoning.as_ref());
        assert!(outcome.request().body.get("include").is_none());
        assert_eq!(outcome.header("x-initiator"), initiator);
        assert_eq!(outcome.header("openai-intent"), intent);
        assert_eq!(outcome.header("copilot-vision-request"), vision);
    }
}

#[tokio::test]
async fn forwards_required_tool_choice() {
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "ping", "description": "Ping",
        "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
    }))
    .expect("tool");
    let context = context(
        vec![message(
            json!({"role": "user", "content": "Do not call ping. Respond with text instead.", "timestamp": 1}),
        )],
        vec![Arc::new(tool)],
    );
    let outcome = capture(
        &builtin("openai", "gpt-5.6-luna"),
        context,
        json!({"toolChoice": "required"}),
    )
    .await;
    assert_eq!(outcome.payload["tool_choice"], "required");
    let input = outcome.payload["input"].as_array().expect("input");
    assert_eq!(input[0]["type"], "additional_tools");
    assert_eq!(input[0]["tools"][0]["name"], "ping");
}

#[tokio::test]
async fn sets_strict_mode_explicitly_for_responses_tools() {
    for (provider, id) in [
        ("cloudflare-ai-gateway", "gpt-5.6-sol"),
        ("github-copilot", "gpt-5.3-codex"),
        ("github-copilot", "mai-code-2"),
        ("github-copilot", "grok-4.7"),
    ] {
        let model = builtin(provider, id);
        assert_eq!(
            model_value(&model)["compat"]["supportsStrictMode"],
            true,
            "{provider}/{id}"
        );
        let tools: Vec<Arc<pixy_ai::types::Tool>> = [
            json!({"name": "ordinary", "description": "An ordinary tool", "parameters": {
                "type": "object",
                "properties": {"path": {"type": "string"}, "offset": {"type": "number"}},
                "required": ["path"]}}),
            json!({"name": "constrained", "description": "A constrained tool",
                "parameters": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]},
                "constrainedSampling": {"type": "json_schema", "strict": "prefer"}}),
        ]
        .into_iter()
        .map(|tool| Arc::new(serde_json::from_value(tool).expect("tool")))
        .collect();
        let context = context(
            vec![message(
                json!({"role": "user", "content": "Use a tool.", "timestamp": 1}),
            )],
            tools,
        );
        let outcome = capture(&model, context, json!({})).await;
        let tools = outcome.payload["tools"].as_array().expect("tools");
        assert_subset(
            &tools[0],
            &json!({"name": "ordinary", "strict": false}),
            "ordinary",
        );
        assert_subset(
            &tools[1],
            &json!({"name": "constrained", "strict": true}),
            "constrained",
        );
    }
}

#[tokio::test]
async fn sends_none_reasoning_effort_for_open_ai_models_when_no_reasoning_is_requested() {
    for id in [
        "gpt-5.1",
        "gpt-5.2",
        "gpt-5.3-codex",
        "gpt-5.4",
        "gpt-5.4-mini",
        "gpt-5.4-nano",
        "gpt-5.5",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-6-sol",
        "gpt-6-luna",
    ] {
        let outcome = capture(&builtin("openai", id), hi_with_system(), json!({})).await;
        assert_eq!(outcome.payload["reasoning"]["effort"], "none", "{id}");
    }
}

#[tokio::test]
async fn omits_reasoning_effort_for_open_ai_models_when_off_is_unsupported() {
    for id in [
        "gpt-5",
        "gpt-5-mini",
        "gpt-5-nano",
        "gpt-5-pro",
        "gpt-5.2-pro",
        "gpt-5.4-pro",
        "gpt-5.5-pro",
    ] {
        let outcome = capture(&builtin("openai", id), hi_with_system(), json!({})).await;
        assert!(
            outcome.payload.get("reasoning").is_none(),
            "{id}: {}",
            outcome.payload
        );
    }
}

#[tokio::test]
async fn sets_cache_affinity_headers_for_official_open_ai_responses_requests_with_a_session_id() {
    let outcome = capture(
        &builtin("openai", "gpt-5.4"),
        hi_with_system(),
        json!({"sessionId": "session-123"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), Some("session-123"));
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(outcome.header("x-client-request-id"), Some("session-123"));
}

#[tokio::test]
async fn clamps_prompt_cache_key_to_open_ai_s_64_character_limit() {
    let outcome = capture(
        &builtin("openai", "gpt-5.4"),
        hi_with_system(),
        json!({"sessionId": "x".repeat(67)}),
    )
    .await;
    assert_eq!(outcome.payload["prompt_cache_key"], "x".repeat(64));
}

#[tokio::test]
async fn sets_cache_affinity_headers_for_proxy_open_ai_responses_requests_with_a_session_id() {
    let model = variant(
        "openai",
        "gpt-5.4",
        json!({"provider": "opencode", "baseUrl": "https://proxy.example.com/v1"}),
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-123"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), Some("session-123"));
    assert_eq!(outcome.header("x-client-request-id"), Some("session-123"));
}

#[tokio::test]
async fn uses_open_router_session_affinity_header_when_configured() {
    let model = variant(
        "openai",
        "gpt-5.4",
        json!({"provider": "proxy", "baseUrl": "https://proxy.example.com/v1",
            "compat": {"sessionAffinityFormat": "openrouter"}}),
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-proxy"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert_eq!(outcome.header("x-session-id"), Some("session-proxy"));
    assert!(outcome.payload.get("session_id").is_none());
    assert_eq!(outcome.payload["prompt_cache_key"], "session-proxy");
}

#[tokio::test]
async fn auto_detects_open_router_session_affinity_header_for_open_router_responses_endpoints() {
    let model = variant(
        "openai",
        "gpt-5.4",
        json!({"provider": "openrouter", "baseUrl": "https://openrouter.ai/api/v1"}),
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-openrouter"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert_eq!(outcome.header("x-session-id"), Some("session-openrouter"));
    assert!(outcome.payload.get("session_id").is_none());
    assert_eq!(outcome.payload["prompt_cache_key"], "session-openrouter");
}

#[tokio::test]
async fn captures_cache_and_affinity_for_registered_and_custom_responses_targets() {
    let openrouter_headers = &["x-session-id"][..];
    let openai_headers = &["session-id", "x-client-request-id"][..];
    for (provider, base_url, compat, cache_retention, cache_key, cache_fields, headers) in [
        (
            "openrouter",
            "https://proxy.example/v1",
            json!(null),
            "short",
            true,
            json!({}),
            openrouter_headers,
        ),
        (
            "custom",
            "https://proxy.example/openrouter.ai/v1",
            json!({"supportsExplicitPromptCacheMode": true, "promptCacheKeyMode": "disabled"}),
            "long",
            false,
            json!({"prompt_cache_options": {"ttl": "30m"}}),
            openrouter_headers,
        ),
        (
            "custom",
            "https://OPENROUTER.AI/v1",
            json!(null),
            "short",
            true,
            json!({}),
            openai_headers,
        ),
        (
            "openrouter",
            "https://openrouter.ai/v1",
            json!({"sessionAffinityFormat": "openai", "sendSessionAffinityHeaders": false}),
            "short",
            true,
            json!({}),
            openai_headers,
        ),
        (
            "together",
            "https://proxy.example/v1",
            json!({"sessionAffinityFormat": "custom", "promptCacheKeyMode": "auto"}),
            "long",
            true,
            json!({"prompt_cache_retention": "24h"}),
            &["x-client-request-id"][..],
        ),
        (
            "openrouter",
            "https://proxy.example/v1",
            json!({"supportsExplicitPromptCacheMode": true, "promptCacheKeyMode": "enabled"}),
            "none",
            false,
            json!({"prompt_cache_options": {"mode": "explicit"}}),
            &[][..],
        ),
    ] {
        let model = variant(
            "openai",
            "gpt-5.4",
            json!({"provider": provider, "baseUrl": base_url, "compat": compat}),
        );
        let outcome = capture(
            &model,
            hi_with_system(),
            json!({"sessionId": "affinity", "cacheRetention": cache_retention}),
        )
        .await;
        let body = &outcome.request().body;
        assert_eq!(
            body.get("prompt_cache_key").and_then(Value::as_str),
            cache_key.then_some("affinity"),
            "{model:?}"
        );
        for field in ["prompt_cache_retention", "prompt_cache_options"] {
            assert_eq!(body.get(field), cache_fields.get(field), "{model:?}");
        }
        for header in [
            "session-id",
            "x-session-id",
            "x-client-request-id",
            "x-session-affinity",
        ] {
            assert_eq!(
                outcome.header(header),
                headers.contains(&header).then_some("affinity"),
                "{model:?}"
            );
        }
    }
}

#[tokio::test]
async fn uses_open_ai_no_session_format_when_configured() {
    let model = variant(
        "openai",
        "gpt-5.4",
        json!({"provider": "proxy", "baseUrl": "https://proxy.example.com/v1",
            "compat": {"sessionAffinityFormat": "openai-nosession"}}),
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-proxy"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), Some("session-proxy"));
    assert_eq!(outcome.header("x-session-id"), None);
    assert!(outcome.payload.get("session_id").is_none());
    assert_eq!(outcome.payload["prompt_cache_key"], "session-proxy");
}

#[tokio::test]
async fn uses_open_ai_no_session_format_for_open_code_responses_models() {
    let model = builtin("opencode", "gpt-5.4");
    assert_eq!(
        model_value(&model)["compat"]["sessionAffinityFormat"],
        "openai-nosession"
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-opencode"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("session-opencode")
    );
    assert_eq!(outcome.header("x-session-id"), None);
    assert_eq!(outcome.payload["prompt_cache_key"], "session-opencode");
}

#[tokio::test]
async fn can_omit_open_ai_session_id_header_while_preserving_other_affinity_data() {
    let model = variant(
        "openai",
        "gpt-5.4",
        json!({"provider": "opencode", "baseUrl": "https://proxy.example.com/v1",
            "compat": {"sessionAffinityFormat": "openai-nosession"}}),
    );
    let outcome = capture(
        &model,
        hi_with_system(),
        json!({"sessionId": "session-123"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), Some("session-123"));
    assert_eq!(outcome.payload["prompt_cache_key"], "session-123");
}

#[tokio::test]
async fn lets_explicit_headers_override_the_default_open_ai_cache_affinity_headers() {
    let outcome = capture(
        &builtin("openai", "gpt-5.4"),
        hi_with_system(),
        json!({"sessionId": "session-123", "headers": {
            "session-id": "override-session", "x-client-request-id": "override-request"}}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), Some("override-session"));
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("override-request")
    );
}

#[tokio::test]
async fn omits_open_ai_cache_affinity_headers_when_cache_retention_is_none() {
    let outcome = capture(
        &builtin("openai", "gpt-5.4"),
        hi_with_system(),
        json!({"cacheRetention": "none", "sessionId": "session-123"}),
    )
    .await;
    assert_eq!(outcome.header("session-id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
}

#[tokio::test]
async fn applies_cost_multiplier_for_requested_and_returned_service_tier() {
    for (provider, id, requested, returned, multiplier) in [
        ("openai", "gpt-5.4", "priority", "priority", 2.0),
        ("openai", "gpt-5.5", "priority", "priority", 2.5),
        ("openai", "gpt-5.5", "flex", "flex", 0.5),
        ("openai", "gpt-6-luna", "priority", "fast", 2.0),
        ("openai", "gpt-6-luna", "fast", "fast", 2.0),
        ("custom", "gpt-5.5", "priority", "fast", 2.5),
    ] {
        let model = variant("openai", id, json!({"provider": provider}));
        let tokens = 100_000;
        let scale = tokens as f64 / 1_000_000.0;
        let completed = json!({
            "type": "response.completed",
            "response": {
                "status": "completed", "service_tier": returned,
                "usage": {
                    "input_tokens": tokens, "output_tokens": tokens, "total_tokens": tokens * 2,
                    "input_tokens_details": {"cached_tokens": 0},
                },
            },
        });
        let script = Script::constant(move || Reply::sse(format!("data: {completed}\n\n")));
        let outcome = run_responses(
            &model,
            hi_with_system(),
            json!({"apiKey": "sk-test-key", "serviceTier": requested}),
            script,
        )
        .await;
        let cost = &outcome.message["usage"]["cost"];
        let near = |actual: &Value, expected: f64| {
            let actual = actual.as_f64().expect("number");
            assert!(
                (actual - expected).abs() < 1e-9,
                "{id} {requested}: {actual} vs {expected}"
            );
        };
        near(&cost["input"], model.cost.rates.input * multiplier * scale);
        near(
            &cost["output"],
            model.cost.rates.output * multiplier * scale,
        );
        near(
            &cost["total"],
            (model.cost.rates.input + model.cost.rates.output) * multiplier * scale,
        );
    }
}

#[tokio::test]
async fn sends_max_output_tokens_by_default() {
    let outcome = capture(
        &builtin("openai", "gpt-5.4"),
        hi_with_system(),
        json!({"maxTokens": 1024}),
    )
    .await;
    assert_eq!(outcome.payload["max_output_tokens"].as_f64(), Some(1024.0));
}

#[tokio::test]
async fn omits_max_output_tokens_when_supports_max_output_tokens_is_false() {
    let mut value = model_value(&builtin("openai", "gpt-5.4"));
    value["compat"]["supportsMaxOutputTokens"] = json!(false);
    let outcome = capture(&model(value), hi_with_system(), json!({"maxTokens": 1024})).await;
    assert!(outcome.payload.get("max_output_tokens").is_none());
}
