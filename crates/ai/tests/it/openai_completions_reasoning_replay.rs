use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, assert_subset, completions_model, run_simple, run_stream, sse},
    provider_support::{Script, context, message},
};

fn model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "gemini-test", "name": "Gemini Test", "provider": "github-copilot",
        "baseUrl": "https://api.individual.githubcopilot.com", "reasoning": true,
        "contextWindow": 100_000, "maxTokens": 4096,
    }))
}

fn chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": "chatcmpl-test", "model": "gemini-test",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}

fn tool_call_chunk(index: u64, id: &str) -> Value {
    chunk(
        json!({"tool_calls": [{
            "index": index, "id": id, "type": "function",
            "function": {"name": "read", "arguments": "{\"path\":\"README.md\"}"},
        }]}),
        None,
    )
}

fn script(sets: Vec<Vec<Value>>) -> Arc<Script> {
    Script::new(move |index, _| sse(sets[index.min(sets.len() - 1)].clone()))
}

fn transcript(messages: Vec<Value>) -> pixy_ai::types::TranscriptContext {
    let tool: pixy_ai::types::Tool = serde_json::from_value(json!({
        "name": "read", "description": "Read a file",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
    }))
    .expect("tool");
    context(
        messages.into_iter().map(message).collect(),
        vec![Arc::new(tool)],
    )
}

async fn run(script: &Arc<Script>, messages: Vec<Value>) -> Outcome {
    run_stream(&model(), transcript(messages), json!({}), script.clone()).await
}

fn assistant_payload(script: &Arc<Script>, index: usize) -> Value {
    script.requests()[index].body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .cloned()
        .expect("assistant message")
}

#[tokio::test]
async fn replays_reasoning_opaque_with_the_reasoning_text_it_streamed_after() {
    let script = script(vec![
        vec![
            chunk(
                json!({"role": "assistant", "reasoning_text": "Read the readme"}),
                None,
            ),
            chunk(json!({"reasoning_text": " first."}), None),
            chunk(
                json!({"role": "assistant", "reasoning_opaque": "opaque-1"}),
                None,
            ),
            tool_call_chunk(0, "call_1"),
            chunk(json!({}), Some("tool_calls")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let first = run(&script, vec![]).await.message;
    assert_eq!(
        first["content"][0],
        json!({
            "type": "thinking", "thinking": "Read the readme first.",
            "thinkingSignature": json!({"field": "reasoning_text", "reasoning_opaque": "opaque-1"}).to_string(),
        })
    );
    run(&script, vec![first]).await;
    assert_subset(
        &assistant_payload(&script, 1),
        &json!({"content": null, "reasoning_text": "Read the readme first.", "reasoning_opaque": "opaque-1"}),
        "assistant",
    );
}

#[tokio::test]
async fn replays_the_latest_reasoning_opaque_with_the_concatenated_reasoning_text() {
    let script = script(vec![
        vec![
            chunk(json!({"reasoning_text": "Read the readme."}), None),
            chunk(json!({"reasoning_opaque": "opaque-first"}), None),
            tool_call_chunk(0, "call_1"),
            chunk(json!({"reasoning_text": " Then the manifest."}), None),
            chunk(json!({"reasoning_opaque": "opaque-second"}), None),
            tool_call_chunk(1, "call_2"),
            chunk(json!({}), Some("tool_calls")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let first = run(&script, vec![]).await.message;
    run(&script, vec![first]).await;
    assert_subset(
        &assistant_payload(&script, 1),
        &json!({"reasoning_text": "Read the readme. Then the manifest.", "reasoning_opaque": "opaque-second"}),
        "assistant",
    );
}

#[tokio::test]
async fn replays_a_reasoning_opaque_that_arrived_without_reasoning_text() {
    let script = script(vec![
        vec![
            chunk(
                json!({"content": "Checking.", "reasoning_opaque": "opaque-only"}),
                None,
            ),
            tool_call_chunk(0, "call_1"),
            chunk(json!({}), Some("tool_calls")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let first = run(&script, vec![]).await.message;
    let types: Vec<&str> = first["content"]
        .as_array()
        .expect("content")
        .iter()
        .map(|block| block["type"].as_str().expect("type"))
        .collect();
    assert_eq!(types, ["thinking", "text", "toolCall"]);
    run(&script, vec![first]).await;
    let payload = assistant_payload(&script, 1);
    assert_subset(
        &payload,
        &json!({"content": "Checking.", "reasoning_opaque": "opaque-only"}),
        "assistant",
    );
    assert!(payload.get("reasoning_text").is_none());
}

#[tokio::test]
async fn reads_reasoning_text_and_reasoning_opaque_from_the_same_chunk() {
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_text": "Plan.", "reasoning_opaque": "opaque-1"}),
                None,
            ),
            tool_call_chunk(0, "call_1"),
            chunk(json!({}), Some("tool_calls")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let first = run(&script, vec![]).await.message;
    run(&script, vec![first]).await;
    assert_subset(
        &assistant_payload(&script, 1),
        &json!({"reasoning_text": "Plan.", "reasoning_opaque": "opaque-1"}),
        "assistant",
    );
}

#[tokio::test]
async fn replays_reasoning_details_instead_of_reasoning_opaque_when_a_stream_has_both() {
    let detail = json!({"type": "reasoning.encrypted", "id": "call_1", "data": "encrypted"});
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_text": "Plan.", "reasoning_details": [detail.clone()]}),
                None,
            ),
            chunk(json!({"reasoning_opaque": "opaque-1"}), None),
            tool_call_chunk(0, "call_1"),
            chunk(json!({}), Some("tool_calls")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let first = run(&script, vec![]).await.message;
    run(&script, vec![first]).await;
    let payload = assistant_payload(&script, 1);
    assert_subset(
        &payload,
        &json!({"reasoning_details": [detail]}),
        "assistant",
    );
    assert!(payload.get("reasoning_opaque").is_none());
    assert!(payload.get("reasoning_text").is_none());
}

#[tokio::test]
async fn keeps_reasoning_opaque_on_the_thinking_block_when_the_stream_fails() {
    let script = script(vec![vec![
        chunk(json!({"reasoning_text": "Plan."}), None),
        chunk(json!({"reasoning_opaque": "opaque-1"}), None),
    ]]);
    let message = run(&script, vec![]).await.message;
    assert_eq!(message["stopReason"], "error");
    assert!(
        message["errorMessage"]
            .as_str()
            .expect("error")
            .contains("Stream ended without finish_reason")
    );
    assert_eq!(
        message["content"][0],
        json!({
            "type": "thinking", "thinking": "Plan.",
            "thinkingSignature": json!({"field": "reasoning_text", "reasoning_opaque": "opaque-1"}).to_string(),
        })
    );
}

#[tokio::test]
async fn does_not_replay_reasoning_opaque_to_another_model() {
    let script = script(vec![
        vec![
            chunk(json!({"reasoning_text": "Plan."}), None),
            chunk(json!({"reasoning_opaque": "opaque-1"}), None),
            chunk(json!({"content": "Done."}), Some("stop")),
        ],
        vec![chunk(json!({"content": "ok"}), Some("stop"))],
    ]);
    let mut first = run(&script, vec![]).await.message;
    first["model"] = json!("other-model");
    run(&script, vec![first]).await;
    let payload = assistant_payload(&script, 1);
    assert_subset(&payload, &json!({"content": "Done."}), "assistant");
    assert!(payload.get("reasoning_opaque").is_none());
    assert!(payload.get("reasoning_text").is_none());
}

fn vllm(compat: Value) -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "zai-org/glm-5.2", "name": "GLM 5.2 (local vLLM)", "provider": "local-vllm",
        "baseUrl": "http://localhost:8000/v1", "reasoning": true,
        "contextWindow": 262144, "maxTokens": 16384, "compat": compat,
    }))
}

fn default_vllm() -> pixy_ai::types::Model {
    vllm(json!({"thinkingFormat": "zai", "supportsThinkingTokenBudget": true}))
}

async fn budget_payload(model: pixy_ai::types::Model, extra: Value) -> Value {
    let context = context(
        vec![message(json!({"role": "user", "content": "Hi"}))],
        vec![],
    );
    run_simple(
        &model,
        context,
        extra,
        crate::completions_support::ok_script(),
    )
    .await
    .payload
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

#[tokio::test]
async fn sends_the_configured_budget_for_the_requested_level() {
    let params = budget_payload(
        default_vllm(),
        json!({"reasoning": "medium", "thinkingBudgets": {"medium": 4096}}),
    )
    .await;
    assert_eq!(number(&params["thinking_token_budget"]), Some(4096.0));
}

#[tokio::test]
async fn omits_the_budget_when_neither_the_field_nor_the_alias_is_set() {
    let params = budget_payload(
        vllm(json!({"thinkingFormat": "zai"})),
        json!({"reasoning": "medium", "thinkingBudgets": {"medium": 4096}}),
    )
    .await;
    for key in [
        "thinking_token_budget",
        "thinking_budget",
        "thinking_budget_tokens",
    ] {
        assert!(params.get(key).is_none(), "{key}");
    }
}

#[tokio::test]
async fn omits_the_budget_when_thinking_is_off() {
    let params = budget_payload(default_vllm(), json!({"thinkingBudgets": {"high": 8192}})).await;
    assert!(params.get("thinking_token_budget").is_none());
}

#[tokio::test]
async fn clamps_xhigh_and_max_to_the_high_budget() {
    for level in ["xhigh", "max"] {
        let params = budget_payload(
            default_vllm(),
            json!({"reasoning": level, "thinkingBudgets": {"high": 8192}}),
        )
        .await;
        assert_eq!(
            number(&params["thinking_token_budget"]),
            Some(8192.0),
            "{level}"
        );
    }
}

#[tokio::test]
async fn leaves_room_for_the_answer_when_the_budget_meets_the_response_ceiling() {
    let params = budget_payload(default_vllm(), json!({"reasoning": "high"})).await;
    assert_eq!(
        number(&params["thinking_token_budget"]),
        Some((16384 - 1024) as f64)
    );
}

#[tokio::test]
async fn uses_the_caller_max_tokens_as_the_ceiling_when_it_is_lower_than_the_model_cap() {
    let params = budget_payload(
        default_vllm(),
        json!({"reasoning": "high", "thinkingBudgets": {"high": 8192}, "maxTokens": 4096}),
    )
    .await;
    assert_eq!(
        number(&params["thinking_token_budget"]),
        Some((4096 - 1024) as f64)
    );
}

#[tokio::test]
async fn sends_the_field_named_by_thinking_token_budget_field() {
    for field in ["thinking_budget", "thinking_budget_tokens"] {
        let params = budget_payload(
            vllm(json!({"thinkingFormat": "qwen", "thinkingTokenBudgetField": field})),
            json!({"reasoning": "medium", "thinkingBudgets": {"medium": 4096}}),
        )
        .await;
        assert_eq!(number(&params[field]), Some(4096.0), "{field}");
        assert!(params.get("thinking_token_budget").is_none(), "{field}");
    }
}

#[tokio::test]
async fn lets_thinking_token_budget_field_win_over_the_boolean_alias() {
    let params = budget_payload(
        vllm(json!({
            "thinkingFormat": "zai", "supportsThinkingTokenBudget": true,
            "thinkingTokenBudgetField": "thinking_budget",
        })),
        json!({"reasoning": "medium", "thinkingBudgets": {"medium": 4096}}),
    )
    .await;
    assert_eq!(number(&params["thinking_budget"]), Some(4096.0));
    assert!(params.get("thinking_token_budget").is_none());
}

fn template_model() -> pixy_ai::types::Model {
    vllm(json!({
        "thinkingFormat": "chat-template",
        "chatTemplateKwargs": {
            "enable_thinking": {"$var": "thinking.enabled"},
            "thinking_budget": {"$var": "thinking.budget"},
        },
    }))
}

#[tokio::test]
async fn puts_the_clamped_budget_in_chat_template_kwargs_when_var_is_thinking_budget() {
    let params = budget_payload(template_model(), json!({"reasoning": "high"})).await;
    let kwargs = &params["chat_template_kwargs"];
    assert_eq!(kwargs["enable_thinking"], true);
    assert_eq!(
        number(&kwargs["thinking_budget"]),
        Some((16384 - 1024) as f64)
    );
    assert_eq!(kwargs.as_object().expect("kwargs").len(), 2);
    assert!(params.get("thinking_token_budget").is_none());
}

#[tokio::test]
async fn omits_thinking_budget_from_chat_template_kwargs_when_thinking_is_off() {
    let params = budget_payload(template_model(), json!({})).await;
    assert_eq!(
        params["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
}
