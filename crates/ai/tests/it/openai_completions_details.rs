use std::sync::Arc;

use pixy_ai::{types::AssistantMessage, utils::retry::is_retryable_assistant_error};
use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, completions_model, run_stream, sse},
    provider_support::{Script, context, message},
};

fn model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "google/gemini-test", "name": "Gemini Test", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "reasoning": true,
        "contextWindow": 100_000, "maxTokens": 4096,
    }))
}

fn chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": "chatcmpl-test", "model": "google/gemini-test",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}

fn tool_call_chunk() -> Value {
    chunk(
        json!({"tool_calls": [{
            "index": 0, "id": "call_1", "type": "function",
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

fn detail() -> Value {
    json!({"type": "reasoning.encrypted", "id": "call_1", "data": "encrypted-signature"})
}

fn signed_text() -> Value {
    json!({
        "type": "reasoning.text", "text": "I should call the read tool.",
        "signature": "sha256:signed-text", "id": "reasoning-text-1",
        "format": "anthropic-claude-v1", "index": 0,
    })
}

fn summary() -> Value {
    json!({
        "type": "reasoning.summary", "summary": "Decided to inspect the requested file.",
        "id": "reasoning-summary-1", "format": "anthropic-claude-v1", "index": 1,
    })
}

fn find<'a>(message: &'a Value, kind: &str) -> &'a Value {
    message["content"]
        .as_array()
        .expect("content")
        .iter()
        .find(|block| block["type"] == kind)
        .unwrap_or_else(|| panic!("missing {kind} in {message}"))
}

fn ok_after() -> Vec<Value> {
    vec![
        chunk(json!({"content": "ok"}), None),
        chunk(json!({}), Some("stop")),
    ]
}

#[tokio::test]
async fn preserves_reasoning_details_in_the_thinking_signature() {
    let script = script(vec![
        vec![
            chunk(json!({"reasoning_details": [detail()]}), None),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    assert_eq!(
        find(&first, "thinking"),
        &json!({"type": "thinking", "thinking": "", "thinkingSignature": json!([detail()]).to_string()})
    );
    assert_eq!(
        find(&first, "toolCall"),
        &json!({"type": "toolCall", "id": "call_1", "name": "read", "arguments": {"path": "README.md"}})
    );
    run(&script, vec![first]).await;
    assert_eq!(
        assistant_payload(&script, 1)["reasoning_details"],
        json!([detail()])
    );
}

#[tokio::test]
async fn falls_back_to_encrypted_tool_call_signatures_for_older_stored_assistant_messages() {
    let script = script(vec![
        vec![
            chunk(json!({"reasoning_details": [detail()]}), None),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let mut first = run(&script, vec![]).await.message;
    first["content"]
        .as_array_mut()
        .expect("content")
        .retain(|block| block["type"] != "thinking");
    for block in first["content"].as_array_mut().expect("content") {
        if block["type"] == "toolCall" {
            block["thoughtSignature"] = json!(detail().to_string());
        }
    }
    run(&script, vec![first]).await;
    assert_eq!(
        assistant_payload(&script, 1)["reasoning_details"],
        json!([detail()])
    );
}

#[tokio::test]
async fn preserves_signed_text_and_summary_reasoning_details_in_their_original_sequence() {
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning": signed_text()["text"], "reasoning_details": [signed_text()]}),
                None,
            ),
            chunk(json!({"reasoning_details": [detail(), summary()]}), None),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    let expected = json!([signed_text(), detail(), summary()]);
    assert_eq!(
        find(&first, "thinking"),
        &json!({"type": "thinking", "thinking": signed_text()["text"], "thinkingSignature": expected.to_string()})
    );
    run(&script, vec![first]).await;
    let payload = assistant_payload(&script, 1);
    assert_eq!(payload["reasoning_details"], expected);
    assert!(payload.get("reasoning").is_none());
}

#[tokio::test]
async fn merges_consecutive_text_and_summary_reasoning_details_deltas_before_replay() {
    let expected = json!([
        {"type": "reasoning.text", "text": "The user wants the time.", "index": 0,
            "signature": "sha256:text-signature", "format": "openai-responses-v1"},
        {"type": "reasoning.summary", "summary": "Looked up time.", "index": 0, "format": "openai-responses-v1"},
        detail(),
        {"type": "reasoning.summary", "summary": "After encrypted block.", "format": "openai-responses-v1", "index": 0},
    ]);
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_details": [{"type": "reasoning.text", "text": "The", "index": 0}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [{
                "type": "reasoning.text", "text": " user wants the time.",
                "signature": "sha256:text-signature", "format": "openai-responses-v1", "index": 0}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [{"type": "reasoning.summary", "summary": "Looked", "index": 0}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [{
                "type": "reasoning.summary", "summary": " up time.", "format": "openai-responses-v1", "index": 0}]}),
                None,
            ),
            chunk(json!({"reasoning_details": [detail()]}), None),
            chunk(
                json!({"reasoning_details": [{
                "type": "reasoning.summary", "summary": "After encrypted block.",
                "format": "openai-responses-v1", "index": 0}]}),
                None,
            ),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    assert_eq!(
        find(&first, "thinking"),
        &json!({"type": "thinking", "thinking": "", "thinkingSignature": expected.to_string()})
    );
    run(&script, vec![first]).await;
    assert_eq!(assistant_payload(&script, 1)["reasoning_details"], expected);
}

#[tokio::test]
async fn preserves_a_signature_delivered_in_a_text_less_reasoning_text_delta() {
    let expected = json!([{
        "type": "reasoning.text", "text": "I should call the read tool.", "index": 0,
        "signature": "sha256:late-signature", "format": "anthropic-claude-v1",
    }]);
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_details": [{"type": "reasoning.text", "text": "I should call the read tool.", "index": 0}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [{
                "type": "reasoning.text", "signature": "sha256:late-signature",
                "format": "anthropic-claude-v1", "index": 0}]}),
                None,
            ),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    assert_eq!(
        find(&first, "thinking"),
        &json!({"type": "thinking", "thinking": "", "thinkingSignature": expected.to_string()})
    );
    run(&script, vec![first]).await;
    assert_eq!(assistant_payload(&script, 1)["reasoning_details"], expected);
}

#[tokio::test]
async fn normalizes_standalone_signature_only_reasoning_text_deltas_with_null_or_missing_text() {
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_details": [{
                "type": "reasoning.text", "text": null, "signature": "sha256:standalone-signature",
                "format": "anthropic-claude-v1", "index": 0}]}),
                None,
            ),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    run(&script, vec![first]).await;
    assert_eq!(
        assistant_payload(&script, 1)["reasoning_details"],
        json!([{
            "type": "reasoning.text", "text": "", "signature": "sha256:standalone-signature",
            "format": "anthropic-claude-v1", "index": 0,
        }])
    );
}

#[tokio::test]
async fn keeps_reasoning_text_entries_with_different_indexes_separate_so_both_signatures_survive() {
    let script = script(vec![
        vec![
            chunk(
                json!({"reasoning_details": [
                {"type": "reasoning.text", "index": 0, "text": "", "signature": "S0", "format": "anthropic-claude-v1"}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [
                {"type": "reasoning.text", "index": 1, "text": "Checking the calendar.", "format": "anthropic-claude-v1"}]}),
                None,
            ),
            chunk(
                json!({"reasoning_details": [
                {"type": "reasoning.text", "index": 1, "signature": "S1", "format": "anthropic-claude-v1"}]}),
                None,
            ),
            tool_call_chunk(),
            chunk(json!({}), Some("tool_calls")),
        ],
        ok_after(),
    ]);
    let first = run(&script, vec![]).await.message;
    run(&script, vec![first]).await;
    assert_eq!(
        assistant_payload(&script, 1)["reasoning_details"],
        json!([
            {"type": "reasoning.text", "index": 0, "text": "", "signature": "S0", "format": "anthropic-claude-v1"},
            {"type": "reasoning.text", "index": 1, "text": "Checking the calendar.", "signature": "S1", "format": "anthropic-claude-v1"},
        ])
    );
}

#[tokio::test]
async fn places_thinking_before_text_when_one_delta_carries_reasoning_content_and_content() {
    let script = script(vec![vec![chunk(
        json!({"role": "assistant", "reasoning_content": "thinking", "content": "answer"}),
        Some("stop"),
    )]]);
    let message = run(&script, vec![]).await.message;
    assert_eq!(
        message["content"],
        json!([
            {"type": "thinking", "thinking": "thinking", "thinkingSignature": "reasoning_content"},
            {"type": "text", "text": "answer"},
        ])
    );
}

#[tokio::test]
async fn places_thinking_before_text_when_one_delta_carries_reasoning_details_and_content() {
    let script = script(vec![vec![chunk(
        json!({"reasoning_details": [detail()], "content": "answer"}),
        Some("stop"),
    )]]);
    let message = run(&script, vec![]).await.message;
    let types: Vec<&str> = message["content"]
        .as_array()
        .expect("content")
        .iter()
        .map(|block| block["type"].as_str().expect("type"))
        .collect();
    assert_eq!(types, ["thinking", "text"]);
}

fn plain_model() -> pixy_ai::types::Model {
    completions_model(json!({"contextWindow": 128_000, "maxTokens": 4096}))
}

fn open_router_model() -> pixy_ai::types::Model {
    completions_model(json!({
        "id": "google/gemini-4-neon", "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1", "contextWindow": 128_000, "maxTokens": 4096,
    }))
}

async fn raw(model: &pixy_ai::types::Model, chunks: Vec<Value>) -> AssistantMessage {
    let context = context(
        vec![message(json!({"role": "user", "content": "hello"}))],
        vec![],
    );
    let outcome = run_stream(model, context, json!({}), script(vec![chunks])).await;
    serde_json::from_value(outcome.message).expect("assistant message")
}

fn raw_chunk(id: &str, delta: Value, finish: Option<&str>, native: Option<&str>) -> Value {
    let mut choice = json!({"index": 0, "delta": delta, "finish_reason": finish});
    if let Some(native) = native {
        choice["native_finish_reason"] = json!(native);
    }
    json!({"id": id, "choices": [choice]})
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_successful_stops() {
    let message = raw(
        &plain_model(),
        vec![raw_chunk("chatcmpl-1", json!({}), Some("stop"), None)],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Stop);
    assert_eq!(message.raw_stop_reason.as_deref(), Some("stop"));
    assert!(message.error_message.is_none());
}

#[tokio::test]
async fn preserves_raw_finish_reasons_for_provider_error_stops() {
    let message = raw(
        &plain_model(),
        vec![raw_chunk(
            "chatcmpl-2",
            json!({}),
            Some("content_filter"),
            None,
        )],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
    assert_eq!(message.raw_stop_reason.as_deref(), Some("content_filter"));
    assert_eq!(
        message.error_message.as_deref(),
        Some("Provider finish_reason: content_filter")
    );
    assert!(!is_retryable_assistant_error(&message));
}

#[tokio::test]
async fn retries_a_stream_that_ends_with_finish_reason_error() {
    let message = raw(
        &plain_model(),
        vec![raw_chunk("chatcmpl-3", json!({}), Some("error"), None)],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
    assert_eq!(message.raw_stop_reason.as_deref(), Some("error"));
    assert_eq!(
        message.error_message.as_deref(),
        Some("Provider finish_reason: error")
    );
    assert!(is_retryable_assistant_error(&message));
}

#[tokio::test]
async fn records_a_native_reason_hidden_behind_a_successful_finish_reason_without_changing_a_turn_with_text()
 {
    let message = raw(
        &open_router_model(),
        vec![
            raw_chunk("gen-1", json!({"content": "Done."}), None, None),
            raw_chunk("gen-1", json!({}), Some("stop"), Some("MALFORMED_RESPONSE")),
        ],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Stop);
    assert_eq!(
        message.raw_stop_reason.as_deref(),
        Some("stop.MALFORMED_RESPONSE")
    );
    assert!(message.error_message.is_none());
}

#[tokio::test]
async fn retries_a_stop_after_reasoning_only_when_the_native_reason_is_malformed_response() {
    let message = raw(
        &open_router_model(),
        vec![
            raw_chunk("gen-8", json!({"reasoning": "Let me think."}), None, None),
            raw_chunk("gen-8", json!({}), Some("stop"), Some("MALFORMED_RESPONSE")),
        ],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
    assert_eq!(
        message.raw_stop_reason.as_deref(),
        Some("stop.MALFORMED_RESPONSE")
    );
    assert_eq!(
        message.error_message.as_deref(),
        Some("OpenRouter returned an empty response (native_finish_reason: MALFORMED_RESPONSE)")
    );
    assert!(is_retryable_assistant_error(&message));
}

#[tokio::test]
async fn matches_malformed_response_case_insensitively_on_whitespace_only_stops() {
    let message = raw(
        &open_router_model(),
        vec![
            raw_chunk("gen-9", json!({"content": "  "}), None, None),
            raw_chunk("gen-9", json!({}), Some("stop"), Some("malformed_response")),
        ],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
    assert!(is_retryable_assistant_error(&message));
}

#[tokio::test]
async fn keeps_an_empty_stop_with_a_benign_native_finish_reason_as_stop() {
    for native in ["end_turn", "OTHER", "SAFETY"] {
        let message = raw(
            &open_router_model(),
            vec![raw_chunk("gen-10", json!({}), Some("stop"), Some(native))],
        )
        .await;
        assert_eq!(
            message.stop_reason,
            pixy_ai::types::StopReason::Stop,
            "{native}"
        );
        assert_eq!(message.raw_stop_reason, Some(format!("stop.{native}")));
        assert!(message.error_message.is_none());
    }
}

#[tokio::test]
async fn records_the_native_reason_of_a_tool_call() {
    let message = raw(
        &open_router_model(),
        vec![
            raw_chunk(
                "gen-2",
                json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "read", "arguments": "{}"}}]}),
                None,
                None,
            ),
            raw_chunk("gen-2", json!({}), Some("tool_calls"), Some("STOP")),
        ],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::ToolUse);
    assert_eq!(message.raw_stop_reason.as_deref(), Some("tool_calls.STOP"));
}

#[tokio::test]
async fn adds_the_native_reason_to_an_error_message_and_keeps_it_retryable() {
    let message = raw(
        &open_router_model(),
        vec![raw_chunk(
            "gen-3",
            json!({}),
            Some("error"),
            Some("MALFORMED_FUNCTION_CALL"),
        )],
    )
    .await;
    assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
    assert_eq!(
        message.raw_stop_reason.as_deref(),
        Some("error.MALFORMED_FUNCTION_CALL")
    );
    assert_eq!(
        message.error_message.as_deref(),
        Some("Provider finish_reason: error (native_finish_reason: MALFORMED_FUNCTION_CALL)")
    );
    assert!(is_retryable_assistant_error(&message));
}

#[tokio::test]
async fn keeps_the_native_reason_when_a_trailing_chunk_repeats_finish_reason_without_it() {
    let message = raw(
        &open_router_model(),
        vec![
            raw_chunk(
                "gen-4",
                json!({}),
                Some("error"),
                Some("MALFORMED_FUNCTION_CALL"),
            ),
            raw_chunk("gen-4", json!({}), Some("error"), None),
        ],
    )
    .await;
    assert_eq!(
        message.raw_stop_reason.as_deref(),
        Some("error.MALFORMED_FUNCTION_CALL")
    );
    assert_eq!(
        message.error_message.as_deref(),
        Some("Provider finish_reason: error (native_finish_reason: MALFORMED_FUNCTION_CALL)")
    );
}

#[tokio::test]
async fn does_not_repeat_a_native_reason_equal_to_finish_reason() {
    let message = raw(
        &open_router_model(),
        vec![raw_chunk("gen-5", json!({}), Some("stop"), Some("stop"))],
    )
    .await;
    assert_eq!(message.raw_stop_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn ignores_native_finish_reason_from_providers_other_than_open_router() {
    let message = raw(
        &plain_model(),
        vec![raw_chunk(
            "chatcmpl-6",
            json!({}),
            Some("stop"),
            Some("MALFORMED_RESPONSE"),
        )],
    )
    .await;
    assert_eq!(message.raw_stop_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn classifies_bodyless_http_errors_and_interrupted_streams_before_serialization() {
    use pixy_ai::{
        api::openai_completions::{OpenAICompletionsOptions, stream},
        types::StopReason,
        utils::overflow::is_context_overflow,
    };

    use crate::provider_support::{Reply, collect};

    let model = completions_model(json!({"provider": "cerebras"}));
    let bodyless: fn() -> Reply = || Reply::with_status(400, "");
    let cases = [
        (bodyless, "400 status code (no body)", false, true),
        (
            || Reply::with_status(400, "status code (no body)"),
            "400 status code (no body)",
            false,
            true,
        ),
        (
            || Reply::with_status(520, ""),
            "520 status code (no body)",
            true,
            false,
        ),
        (
            || sse(vec![chunk(json!({"content": "partial"}), None)]),
            "Stream ended without finish_reason",
            true,
            false,
        ),
    ];
    for (reply, expected, retry, overflow) in cases {
        let script = Script::constant(reply);
        let mut options: OpenAICompletionsOptions =
            serde_json::from_value(json!({"apiKey": "test-key", "maxRetries": 0}))
                .expect("options");
        options.stream.fetch = Some(script.clone());
        let (_, result) = collect(stream(
            Arc::new(model.clone()),
            transcript(vec![json!({"role": "user", "content": "hello"})]),
            options,
        ))
        .await;
        result.read(|result| {
            assert_eq!(result.stop_reason, StopReason::Error);
            assert_eq!(result.error_message.as_deref(), Some(expected));
            assert_eq!(is_retryable_assistant_error(result), retry);
            assert_eq!(is_context_overflow(result, None), overflow);
        });
        assert_eq!(script.requests().len(), 1);
    }
}
