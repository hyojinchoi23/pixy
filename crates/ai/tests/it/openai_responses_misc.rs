use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use pixy_ai::{
    api::openai_responses::{self, OpenAIResponsesOptions},
    types::{AssistantMessage, StopReason, TranscriptContext},
    utils::retry::is_retryable_assistant_error,
};
use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, builtin, model_value, run_responses, run_simple},
    provider_support::{Reply, Script, collect, context, message, model},
};

#[tokio::test]
async fn billing_gateway_error_remains_non_retryable_after_json_round_trip() {
    let model = Arc::new(gpt_5_mini(json!({"provider": "billing-gateway"})));
    let script = Script::constant(|| Reply::with_status(503, "busy"));
    let mut options: OpenAIResponsesOptions =
        serde_json::from_value(json!({"apiKey": "test-key", "maxRetries": 0})).unwrap();
    options.stream.fetch = Some(script.clone());

    let (_, result) = collect(openai_responses::stream(model, hi(), options)).await;
    result.read(|message| {
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(
            message.error_message.as_deref(),
            Some("billing-gateway API error (503): 503 busy")
        );
        let replay: AssistantMessage =
            serde_json::from_slice(&serde_json::to_vec(message).unwrap()).unwrap();
        assert!(!is_retryable_assistant_error(&replay));
        assert!(!is_retryable_assistant_error(message));
    });
    assert_eq!(script.requests().len(), 1);
}

fn done_script() -> Arc<Script> {
    Script::constant(|| Reply::sse("data: [DONE]\n\n"))
}

fn gpt_5_mini(extra: Value) -> pixy_ai::types::Model {
    let mut value = json!({
        "id": "gpt-5-mini", "name": "GPT-5 Mini", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true,
        "contextWindow": 400000, "maxTokens": 128000,
    });
    for (key, item) in extra.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    model(value)
}

fn hi() -> TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 0}),
        )],
        vec![],
    )
}

async fn sign_in_payload(api_key: &str, model: &pixy_ai::types::Model) -> Value {
    let outcome = run_responses(
        model,
        hi(),
        json!({"apiKey": api_key, "maxTokens": 1000, "temperature": 0.5, "cacheRetention": "long", "maxRetries": 0}),
        Script::constant(|| Reply::with_status(500, "")),
    )
    .await;
    assert_eq!(
        outcome.header("authorization"),
        Some(format!("Bearer {api_key}").as_str())
    );
    outcome.payload
}

#[tokio::test]
async fn omits_request_fields_that_token_sharing_rejects() {
    let payload = sign_in_payload("chatgpt-access-token", &gpt_5_mini(json!({}))).await;
    assert!(payload.get("max_output_tokens").is_none(), "{payload}");
    assert!(payload.get("temperature").is_none());
    assert!(payload.get("prompt_cache_retention").is_none());
}

#[tokio::test]
async fn omits_prompt_cache_options_on_models_with_explicit_prompt_cache_mode() {
    let model = gpt_5_mini(json!({"compat": {"supportsExplicitPromptCacheMode": true}}));
    let sign_in = sign_in_payload("chatgpt-access-token", &model).await;
    let api_key = sign_in_payload("sk-proj-test", &model).await;
    assert!(sign_in.get("prompt_cache_options").is_none());
    assert_eq!(api_key["prompt_cache_options"], json!({"ttl": "30m"}));
}

#[tokio::test]
async fn keeps_those_fields_for_other_credentials() {
    for (api_key, model) in [
        ("sk-proj-test", gpt_5_mini(json!({}))),
        (
            "gateway-key",
            gpt_5_mini(json!({"baseUrl": "https://gateway.example.com/v1"})),
        ),
        ("gateway-key", gpt_5_mini(json!({"provider": "custom"}))),
        ("gateway-key", gpt_5_mini(json!({"baseUrl": ""}))),
    ] {
        let payload = sign_in_payload(api_key, &model).await;
        assert_eq!(
            payload["max_output_tokens"].as_f64(),
            Some(1000.0),
            "{api_key}"
        );
        assert_eq!(payload["temperature"].as_f64(), Some(0.5), "{api_key}");
        assert_eq!(payload["prompt_cache_retention"], "24h", "{api_key}");
    }
}

#[tokio::test]
async fn uses_the_responses_error_label_for_each_provider() {
    for (provider, expected) in [
        ("openai", r#"OpenAI API error (403): {"message":"blocked"}"#),
        ("xai", r#"xai API error (403): {"message":"blocked"}"#),
        ("custom", r#"custom API error (403): {"message":"blocked"}"#),
    ] {
        let outcome = run_responses(
            &gpt_5_mini(json!({"provider": provider})),
            hi(),
            json!({"apiKey": "sk-test-key", "maxRetries": 0}),
            Script::constant(|| Reply::with_status(403, r#"{"error":{"message":"blocked"}}"#)),
        )
        .await;
        assert_eq!(outcome.requests.len(), 1, "{provider}");
        assert_eq!(outcome.message["stopReason"], "error", "{provider}");
        assert_eq!(outcome.message["errorMessage"], expected, "{provider}");
    }
}

fn usage() -> Value {
    json!({
        "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

#[tokio::test]
async fn uses_no_tool_output_placeholder_for_tool_result_text_without_images() {
    for text in ["", "\r\n", " \n\t"] {
        let model = builtin("openai", "gpt-4o-mini");
        let mut value = model_value(&model);
        value["api"] = json!("openai-responses");
        let context = context(
            vec![
                message(json!({"role": "user", "content": "Run the command", "timestamp": 1})),
                message(json!({
                    "role": "assistant", "api": "openai-responses", "provider": "openai", "model": "gpt-4o-mini",
                    "content": [{"type": "toolCall", "id": "tool-1", "name": "bash", "arguments": {"command": "true"}}],
                    "usage": usage(), "stopReason": "toolUse", "timestamp": 2,
                })),
                message(json!({
                    "role": "toolResult", "toolCallId": "tool-1", "toolName": "bash",
                    "content": [{"type": "text", "text": text}], "isError": false, "timestamp": 3,
                })),
            ],
            vec![],
        );
        let outcome = run_responses(
            &crate::provider_support::model(value),
            context,
            json!({}),
            done_script(),
        )
        .await;
        let output = outcome.payload["input"]
            .as_array()
            .expect("input")
            .iter()
            .find(|item| item["type"] == "function_call_output")
            .expect("function_call_output");
        assert_eq!(output["output"], "(no tool output)", "{text:?}");
        assert!(
            !output["output"]
                .as_str()
                .expect("output")
                .contains("see attached image")
        );
    }
}

const COPILOT_ID_TAIL: &str = "I9b95oN1wD/cHXKTw3PpRkL6KkCtzTJhUxMouMWYwHeTo2j3htzfSk7YPx2vifiIM4g3A8XXyOj8q4Bt6SLUG7gqY1E3ELkrkVQNHglRfUmWj84lqxJY+Puieb3VKyX0FB+83TUzn91Hw==";

#[tokio::test]
async fn hashes_foreign_copilot_tool_item_ids_into_a_bounded_codex_safe_fc_hash_shape() {
    let raw_id = format!("call_4VnzVawQXPB9MgYib7CiQFEY|{COPILOT_ID_TAIL}");
    let model = builtin("openai-codex", "gpt-6.1-sol");
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are concise.",
            "messages": [
                {"role": "user", "content": "Use the tool.", "timestamp": 1},
                {
                    "role": "assistant", "api": "openai-responses", "provider": "github-copilot", "model": "gpt-5.5",
                    "content": [{"type": "toolCall", "id": raw_id, "name": "edit",
                        "arguments": {"path": "src/styles/app.css"}}],
                    "usage": usage(), "stopReason": "toolUse", "timestamp": 2,
                },
                {"role": "toolResult", "toolCallId": raw_id, "toolName": "edit",
                    "content": [{"type": "text", "text": "ok"}], "isError": false, "timestamp": 3},
            ],
        }))
        .expect("context"),
    );
    let outcome = run_responses(&model, context, json!({"apiKey": "test"}), done_script()).await;
    let call = outcome.payload["input"]
        .as_array()
        .expect("input")
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("function_call");
    let id = call["id"].as_str().expect("id");
    assert!(id.len() <= 64, "{id}");
    assert!(
        id.strip_prefix("fc_").is_some_and(
            |hash| !hash.is_empty() && hash.bytes().all(|byte| byte.is_ascii_alphanumeric())
        ),
        "{id}"
    );
}

#[tokio::test]
async fn generates_unique_fallback_message_ids_for_multiple_text_blocks_in_one_assistant_turn() {
    let model = builtin("openai-codex", "gpt-6.1-sol");
    let context = pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "You are concise.",
            "messages": [
                {"role": "user", "content": "hello", "timestamp": 1},
                {
                    "role": "assistant", "api": "anthropic-messages", "provider": "anthropic", "model": "claude-opus-4-8",
                    "content": [{"type": "text", "text": "first answer"}, {"type": "text", "text": "visible answer"}],
                    "usage": usage(), "stopReason": "stop", "timestamp": 2,
                },
            ],
        }))
        .expect("context"),
    );
    let outcome = run_responses(&model, context, json!({"apiKey": "test"}), done_script()).await;
    let ids: Vec<&str> = outcome.payload["input"]
        .as_array()
        .expect("input")
        .iter()
        .filter(|item| item["type"] == "message" && item["id"].is_string())
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["msg_pi_1", "msg_pi_1_1"]);
}

fn removal(id: &str, reason: &str) -> Value {
    json!({"type": "reasoning", "id": id, "action": "removed", "reason": reason})
}

async fn terminal(transformations: Option<Value>, status: &str) -> Outcome {
    let mut response = json!({"id": "resp_transformations", "status": status, "output": []});
    if status == "incomplete" {
        response["incomplete_details"] = json!({"reason": "max_output_tokens"});
    }
    if let Some(value) = transformations {
        response["input_transformations"] = value;
    }
    let event = json!({
        "type": if status == "incomplete" { "response.incomplete" } else { "response.completed" },
        "sequence_number": 0,
        "response": response,
    });
    let script = Script::constant(move || Reply::sse(format!("data: {event}\n\n")));
    run_responses(
        &gpt_5_mini(json!({"id": "gpt-6.2-sol", "contextWindow": 272000})),
        hi(),
        json!({"apiKey": "test"}),
        script,
    )
    .await
}

#[tokio::test]
async fn records_removed_reasoning_items_with_their_reasons() {
    let prefix = removal("rs_edited", "prefix_mismatch");
    let organization = removal("rs_org", "organization_mismatch");
    let turn = removal("rs_old_turn", "turn_boundary");
    let outcome = terminal(Some(json!([prefix, turn, organization])), "completed").await;
    assert_eq!(outcome.message["stopReason"], "stop");
    let diagnostics = outcome.message["diagnostics"]
        .as_array()
        .expect("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["type"], "openai_input_transformations");
    assert!(diagnostics[0]["timestamp"].is_number());
    assert_eq!(
        diagnostics[0]["details"],
        json!({"transformations": [prefix, organization]})
    );
}

#[tokio::test]
async fn records_removals_on_incomplete_responses() {
    let prefix = removal("rs_edited", "prefix_mismatch");
    let outcome = terminal(Some(json!([prefix])), "incomplete").await;
    assert_eq!(outcome.message["stopReason"], "length");
    assert_eq!(
        outcome.message["diagnostics"][0]["details"],
        json!({"transformations": [prefix]})
    );
}

#[tokio::test]
async fn keeps_reasons_the_sdk_does_not_know_yet() {
    let future = removal("rs_future", "future_reason");
    let outcome = terminal(Some(json!([future])), "completed").await;
    assert_eq!(
        outcome.message["diagnostics"][0]["details"],
        json!({"transformations": [future]})
    );
}

#[tokio::test]
async fn ignores_turn_boundaries_other_transformations_and_malformed_reports() {
    let turn = removal("rs_old_turn", "turn_boundary");
    let reports: Vec<Option<Value>> = vec![
        None,
        Some(Value::Null),
        Some(json!([])),
        Some(json!([turn, turn])),
        Some(json!({"malformed": true})),
        Some(
            json!([null, "rs_text", {"type": "message", "id": "msg_1", "action": "removed", "reason": "prefix_mismatch"}]),
        ),
        Some(
            json!([{"type": "reasoning", "id": "rs_changed", "action": "changed", "reason": "prefix_mismatch"}]),
        ),
    ];
    for report in reports {
        let outcome = terminal(report.clone(), "completed").await;
        assert_eq!(outcome.message["stopReason"], "stop", "{report:?}");
        assert!(
            outcome
                .message
                .get("diagnostics")
                .is_none_or(Value::is_null),
            "{report:?}"
        );
    }
}

#[tokio::test]
async fn records_removals_that_codex_reports_in_response_done() {
    let prefix = removal("rs_edited", "prefix_mismatch");
    let turn = removal("rs_old_turn", "turn_boundary");
    let terminal = json!({"type": "response.done", "response": {
        "id": "resp_codex", "status": "completed", "output": [],
        "input_transformations": [prefix, turn],
    }});
    let token = {
        let payload = STANDARD.encode(
            json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acc_test"}}).to_string(),
        );
        format!("aaa.{payload}.bbb")
    };
    let model = gpt_5_mini(json!({
        "id": "gpt-6.2-sol", "api": "openai-codex-responses", "provider": "openai-codex",
        "baseUrl": "https://chatgpt.com/backend-api", "contextWindow": 272000,
    }));
    let context = context(
        vec![message(
            json!({"role": "user", "content": "Hello", "timestamp": 1}),
        )],
        vec![],
    );
    let outcome = run_simple(
        &model,
        context,
        json!({"apiKey": token, "transport": "sse"}),
        Script::constant(move || Reply::sse(format!("data: {terminal}\n\n"))),
    )
    .await;
    assert_eq!(outcome.message["stopReason"], "stop", "{}", outcome.message);
    let diagnostics = outcome.message["diagnostics"]
        .as_array()
        .expect("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["type"], "openai_input_transformations");
    assert_eq!(
        diagnostics[0]["details"],
        json!({"transformations": [prefix]})
    );
}
