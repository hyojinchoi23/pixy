use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};

use crate::{
    completions_support::{
        assert_subset, builtin, completions_model, ok_script, run_simple, run_stream, sse,
    },
    provider_support::{Reply, Script, context, message},
};

fn tool_context(messages: Vec<Value>) -> pixy_ai::types::TranscriptContext {
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "read", "description": "Read a file",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
    }))
    .expect("tool");
    let mut value = json!({"systemPrompt": "System prompt", "messages": messages});
    value["tools"] = json!([tool]);
    pixy_ai::utils::transcript::normalize_context(serde_json::from_value(value).expect("context"))
}

fn cache_model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "custom-qwen", "name": "Custom Qwen", "provider": "openrouter",
        "baseUrl": "https://example.com/v1", "reasoning": true, "maxTokens": 32000,
        "compat": {"cacheControlFormat": "anthropic"},
    }))
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "timestamp": 1})
}

fn expect_anthropic_cache_markers(params: &Value) {
    let messages = params["messages"].as_array().expect("messages");
    let instruction = messages
        .iter()
        .find(|message| message["role"] == "system" || message["role"] == "developer")
        .expect("instruction");
    assert!(instruction["content"].is_array(), "{instruction}");
    assert_eq!(
        instruction["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    let tools = params["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["cache_control"], json!({"type": "ephemeral"}));
    let last = messages.last().expect("last");
    assert_eq!(last["role"], "user");
    assert_eq!(
        last["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
}

#[tokio::test]
async fn captures_copilot_completions_dynamic_headers_before_request_overrides() {
    let model = completions_model(json!({
        "provider": "github-copilot", "headers": {"x-initiator": "model"},
    }));
    let outcome = run_stream(
        &model,
        context(vec![message(user("Hello"))], vec![]),
        json!({"headers": {"openai-intent": "override"}}),
        ok_script(),
    )
    .await;
    assert_eq!(outcome.requests.len(), 1);
    assert_eq!(outcome.header("x-initiator"), Some("user"));
    assert_eq!(outcome.header("openai-intent"), Some("override"));
    assert_eq!(outcome.header("copilot-vision-request"), None);
}

#[tokio::test]
async fn applies_anthropic_style_cache_markers_when_model_compat_enables_them() {
    let outcome = run_stream(
        &cache_model(),
        tool_context(vec![user("Hello")]),
        json!({}),
        ok_script(),
    )
    .await;
    expect_anthropic_cache_markers(&outcome.payload);
}

#[tokio::test]
async fn preserves_anthropic_style_cache_markers_for_open_router_anthropic_batch_aliases() {
    let model = builtin("openrouter", "anthropic/claude-fable-5.1:batch");
    let outcome = run_stream(
        &model,
        tool_context(vec![user("Hello")]),
        json!({}),
        ok_script(),
    )
    .await;
    expect_anthropic_cache_markers(&outcome.payload);
}

#[tokio::test]
async fn captures_cache_and_affinity_for_registered_and_custom_completions_targets() {
    let openrouter_headers = &["x-session-id"][..];
    let request_id_headers = &["x-client-request-id", "x-session-affinity"][..];
    for (provider, base_url, id, compat, cache_control, cache_key, headers) in [
        (
            "openrouter",
            "https://proxy.example/v1",
            "anthropic/claude",
            json!(null),
            true,
            true,
            openrouter_headers,
        ),
        (
            "openrouter",
            "https://proxy.example/v1",
            "other/claude",
            json!(null),
            false,
            true,
            openrouter_headers,
        ),
        (
            "custom",
            "https://proxy.example/openrouter.ai/v1",
            "anthropic/claude",
            json!(null),
            false,
            true,
            openrouter_headers,
        ),
        (
            "openrouter",
            "https://proxy.example/v1",
            "anthropic/claude",
            json!({
                "cacheControlFormat": "custom", "promptCacheKeyMode": "disabled",
                "sessionAffinityFormat": "custom",
            }),
            false,
            false,
            request_id_headers,
        ),
        (
            "custom",
            "https://proxy.example/v1",
            "other/claude",
            json!({
                "cacheControlFormat": "anthropic", "sendSessionAffinityHeaders": true,
                "sessionAffinityFormat": "openrouter",
            }),
            true,
            true,
            openrouter_headers,
        ),
    ] {
        let model = completions_model(json!({
            "provider": provider, "baseUrl": base_url, "id": id, "compat": compat,
        }));
        let outcome = run_stream(
            &model,
            tool_context(vec![user("Hello")]),
            json!({"cacheRetention": "long", "sessionId": "affinity"}),
            ok_script(),
        )
        .await;
        let body = &outcome.request().body;
        let expected = cache_control.then(|| json!({"type": "ephemeral", "ttl": "1h"}));
        for part in [
            &body["messages"][0]["content"][0],
            &body["messages"][1]["content"][0],
            &body["tools"][0],
        ] {
            assert_eq!(part.get("cache_control"), expected.as_ref(), "{model:?}");
        }
        assert_eq!(
            body.get("prompt_cache_key").and_then(Value::as_str),
            cache_key.then_some("affinity"),
            "{model:?}"
        );
        assert_eq!(body["prompt_cache_retention"], "24h", "{model:?}");
        for header in [
            "session_id",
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
async fn moves_the_conversation_cache_marker_to_a_tool_result() {
    let model = builtin("openrouter", "anthropic/claude-fable-5.1:batch");
    let outcome = run_stream(
        &model,
        tool_context(vec![
            user("Read the file"),
            json!({
                "role": "assistant", "api": "openai-completions", "provider": "openrouter", "model": model.id,
                "content": [{"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}}],
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                "stopReason": "toolUse", "timestamp": 1,
            }),
            json!({
                "role": "toolResult", "toolCallId": "call_1", "toolName": "read",
                "content": [{"type": "text", "text": "file contents"}], "isError": false, "timestamp": 1,
            }),
        ]),
        json!({}),
        ok_script(),
    )
    .await;
    let messages = outcome.payload["messages"].as_array().expect("messages");
    let first_user = messages
        .iter()
        .find(|message| message["role"] == "user")
        .expect("user");
    assert_eq!(first_user["content"], "Read the file");
    let tool = messages.last().expect("last");
    assert_eq!(tool["role"], "tool");
    assert_eq!(
        tool["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
}

#[tokio::test]
async fn omits_anthropic_style_cache_markers_when_cache_retention_is_none() {
    let outcome = run_stream(
        &cache_model(),
        tool_context(vec![user("Hello")]),
        json!({"cacheRetention": "none"}),
        ok_script(),
    )
    .await;
    let messages = outcome.payload["messages"].as_array().expect("messages");
    let instruction = messages
        .iter()
        .find(|message| message["role"] == "system" || message["role"] == "developer")
        .expect("instruction");
    assert!(!instruction["content"].is_array(), "{instruction}");
    assert!(outcome.payload["tools"][0].get("cache_control").is_none());
    assert!(messages.last().expect("last")["content"].is_string());
}

fn open_router_model(provider: &str) -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "openrouter/auto", "name": "OpenRouter Auto", "provider": provider,
        "baseUrl": "https://openrouter.ai/api/v1", "contextWindow": 200_000,
    }))
}

fn one_user() -> pixy_ai::types::TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "hi", "timestamp": 1}),
        )],
        vec![],
    )
}

fn chunks_script(chunks: Vec<Value>) -> Arc<Script> {
    Script::constant(move || sse(chunks.clone()))
}

#[tokio::test]
async fn exposes_provider_chunks_including_open_router_metadata() {
    let first = json!({
        "id": "chatcmpl-1", "model": "anthropic/claude-sonnet-4.6",
        "choices": [{"index": 0, "delta": {"content": "hello"}}],
    });
    let last = json!({
        "id": "chatcmpl-1", "model": "anthropic/claude-sonnet-4.6",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12, "cost": 0.0012,
            "is_byok": false, "openrouter_metadata": {"strategy": "direct", "region": "iad"},
        },
    });
    let outcome = run_simple(
        &open_router_model("openrouter"),
        one_user(),
        json!({}),
        chunks_script(vec![first.clone(), last.clone()]),
    )
    .await;
    assert_eq!(
        outcome.message["content"],
        json!([{"type": "text", "text": "hello"}])
    );
    assert_eq!(outcome.provider_events, vec![first, last]);
}

#[tokio::test]
async fn uses_open_router_s_reported_total_without_double_counting_non_byok_upstream_cost() {
    let outcome = run_simple(
        &open_router_model("openrouter-work"),
        one_user(),
        json!({}),
        chunks_script(vec![json!({
            "id": "chatcmpl-cost", "model": "openrouter/auto",
            "choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 100, "completion_tokens": 20, "cost": 0.004, "is_byok": false,
                "cost_details": {"upstream_inference_cost": 0.003},
            },
        })]),
    )
    .await;
    assert_subset(
        &outcome.message["usage"]["cost"],
        &json!({"total": 0.004, "totalFromProvider": true}),
        "cost",
    );
}

#[tokio::test]
async fn includes_upstream_inference_cost_for_open_router_byok_requests() {
    let outcome = run_simple(
        &open_router_model("openrouter"),
        one_user(),
        json!({}),
        chunks_script(vec![json!({
            "id": "chatcmpl-byok", "model": "openrouter/auto",
            "choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 100, "completion_tokens": 20, "cost": 0.0002, "is_byok": true,
                "cost_details": {"upstream_inference_cost": 0.003},
            },
        })]),
    )
    .await;
    let cost = &outcome.message["usage"]["cost"];
    assert!(
        (cost["total"].as_f64().expect("total") - 0.0032).abs() < 1e-10,
        "{cost}"
    );
    assert_eq!(cost["totalFromProvider"], true);
}

fn text_chunk(id: &str, model: Option<&str>, text: &str, finish: Option<&str>) -> Value {
    let mut chunk = json!({"id": id, "choices": [{"index": 0, "delta": if finish.is_some() { json!({}) } else { json!({"content": text}) }}]});
    if let Some(model) = model {
        chunk["model"] = json!(model);
    }
    if let Some(finish) = finish {
        chunk["choices"][0]["finish_reason"] = json!(finish);
        chunk["usage"] = json!({
            "prompt_tokens": 1, "completion_tokens": 1,
            "prompt_tokens_details": {"cached_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 0},
        });
    }
    chunk
}

#[tokio::test]
async fn surfaces_routed_chunk_model_on_response_model_without_changing_model() {
    let outcome = run_stream(
        &open_router_model("openrouter"),
        one_user(),
        json!({}),
        chunks_script(vec![
            text_chunk("chatcmpl-1", Some("anthropic/claude-opus-4.8"), "hi", None),
            text_chunk(
                "chatcmpl-1",
                Some("anthropic/claude-opus-4.8"),
                "",
                Some("stop"),
            ),
        ]),
    )
    .await;
    assert_eq!(outcome.message["model"], "openrouter/auto");
    assert_eq!(
        outcome.message["responseModel"],
        "anthropic/claude-opus-4.8"
    );
    assert_eq!(outcome.message["provider"], "openrouter");
    assert_eq!(outcome.message["stopReason"], "stop");
}

#[tokio::test]
async fn leaves_response_model_undefined_when_chunks_echo_the_requested_id() {
    let outcome = run_stream(
        &open_router_model("openrouter"),
        one_user(),
        json!({}),
        chunks_script(vec![
            text_chunk("chatcmpl-2", Some("openrouter/auto"), "hi", None),
            text_chunk("chatcmpl-2", Some("openrouter/auto"), "", Some("stop")),
        ]),
    )
    .await;
    assert_eq!(outcome.message["model"], "openrouter/auto");
    assert!(
        outcome
            .message
            .get("responseModel")
            .is_none_or(Value::is_null)
    );
}

#[tokio::test]
async fn ignores_empty_or_missing_chunk_model() {
    let outcome = run_stream(
        &open_router_model("openrouter"),
        one_user(),
        json!({}),
        chunks_script(vec![
            text_chunk("chatcmpl-3", None, "hi", None),
            text_chunk("chatcmpl-3", Some(""), "!", None),
            text_chunk("chatcmpl-3", None, "", Some("stop")),
        ]),
    )
    .await;
    assert_eq!(outcome.message["model"], "openrouter/auto");
    assert!(
        outcome
            .message
            .get("responseModel")
            .is_none_or(Value::is_null)
    );
}

fn retry_model() -> pixy_ai::types::Model {
    completions_model(json!({
        "provider": "opencode-go", "baseUrl": "https://opencode.ai/zen/go/v1",
        "contextWindow": 1000, "maxTokens": 100,
    }))
}

#[tokio::test(start_paused = true)]
async fn honors_provider_retries_while_keeping_sdk_retries_disabled() {
    let script = Script::new(|index, _| {
        if index < 2 {
            Reply::with_status(
                if index == 0 { 429 } else { 500 },
                json!({"error": {"message": "failed"}}).to_string(),
            )
            .header("content-type", "application/json")
            .header("retry-after-ms", "100")
        } else {
            sse(vec![
                text_chunk("chatcmpl-test", None, "ok", None),
                text_chunk("chatcmpl-test", None, "", Some("stop")),
            ])
        }
    });
    let task = {
        let script = script.clone();
        tokio::spawn(async move {
            run_stream(
                &retry_model(),
                one_user(),
                json!({"maxRetries": 2, "maxRetryDelayMs": 100}),
                script,
            )
            .await
        })
    };
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(script.requests().len(), 1);
    tokio::time::sleep(Duration::from_millis(99)).await;
    assert_eq!(script.requests().len(), 1);
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(script.requests().len(), 2);
    tokio::time::sleep(Duration::from_millis(99)).await;
    assert_eq!(script.requests().len(), 2);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let outcome = task.await.expect("task");
    assert_eq!(script.requests().len(), 3);
    assert_eq!(outcome.message["stopReason"], "stop");
}

#[tokio::test(start_paused = true)]
async fn fails_immediately_when_a_provider_requested_retry_delay_exceeds_the_limit() {
    let script = Script::constant(|| {
        Reply::with_status(
            429,
            json!({"error": {"message": "rate limited"}}).to_string(),
        )
        .header("content-type", "application/json")
        .header("retry-after", "277403")
    });
    let outcome = run_stream(
        &retry_model(),
        one_user(),
        json!({"maxRetries": 2, "maxRetryDelayMs": 1000}),
        script.clone(),
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "error");
    let text = outcome.message["errorMessage"]
        .as_str()
        .expect("error message");
    assert!(
        text.contains("Server requested 277403s retry delay (max: 1s)"),
        "{text}"
    );
    assert!(text.contains("rate limited"), "{text}");
    assert_eq!(script.requests().len(), 1);
}
