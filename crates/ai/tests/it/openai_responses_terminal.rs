use std::sync::Arc;

use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, run_responses},
    provider_support::{Reply, Script, context, message, model},
};

fn gpt_5_mini() -> pixy_ai::types::Model {
    model(json!({
        "id": "gpt-5-mini", "name": "GPT-5 Mini", "api": "openai-responses", "provider": "openai",
        "baseUrl": "https://api.openai.com/v1", "reasoning": true,
        "contextWindow": 400000, "maxTokens": 128000,
    }))
}

fn script(events: Vec<Value>) -> Arc<Script> {
    Script::constant(move || {
        Reply::sse(
            events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect::<String>(),
        )
    })
}

async fn run(events: Vec<Value>) -> Outcome {
    let context = context(
        vec![message(
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 0}),
        )],
        vec![],
    );
    run_responses(
        &gpt_5_mini(),
        context,
        json!({"apiKey": "test", "maxRetries": 0}),
        script(events),
    )
    .await
}

fn early_eof() -> Vec<Value> {
    vec![
        json!({"type": "response.created", "sequence_number": 0, "response": {"id": "resp_early_eof"}}),
        json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0,
            "item": {"type": "reasoning", "id": "rs_early_eof", "summary": []}}),
        json!({"type": "response.reasoning_text.delta", "sequence_number": 2, "output_index": 0,
            "content_index": 0, "item_id": "rs_early_eof", "delta": "partial reasoning before the stream ends"}),
    ]
}

fn completed() -> Vec<Value> {
    vec![
        json!({"type": "response.completed", "sequence_number": 0, "response": {
            "id": "resp_completed", "status": "completed",
            "usage": {"input_tokens": 20, "output_tokens": 7, "total_tokens": 27,
                "input_tokens_details": {"cached_tokens": 2, "cache_write_tokens": 3}},
        }}),
    ]
}

fn incomplete(reason: &str) -> Vec<Value> {
    vec![
        json!({"type": "response.incomplete", "sequence_number": 0, "response": {
            "id": "resp_incomplete", "status": "incomplete", "incomplete_details": {"reason": reason},
            "usage": {"input_tokens": 30, "output_tokens": 12, "total_tokens": 42,
                "input_tokens_details": {"cached_tokens": 5}},
        }}),
    ]
}

fn error_text(outcome: &Outcome) -> String {
    outcome.message["errorMessage"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn rejects_streams_that_end_before_a_terminal_response_event() {
    let outcome = run(early_eof()).await;
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        error_text(&outcome),
        "OpenAI Responses stream ended before a terminal response event"
    );
}

#[tokio::test]
async fn converts_streamed_function_arguments_only_when_the_snapshot_changes() {
    let items = 20_000;
    let arguments = json!({"items": (0..items).collect::<Vec<_>>()}).to_string();
    let chars: Vec<char> = arguments.chars().collect();
    let mut events = vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash", "arguments": ""}}),
    ];
    events.extend(chars.chunks(3).map(|chunk| {
        json!({"type": "response.function_call_arguments.delta", "output_index": 0,
            "item_id": "fc_1", "delta": chunk.iter().collect::<String>()})
    }));
    events.push(
        json!({"type": "response.function_call_arguments.done", "output_index": 0,
        "item_id": "fc_1", "arguments": arguments}),
    );
    events.push(json!({"type": "response.output_item.done", "output_index": 0,
        "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash", "arguments": arguments}}));
    events.push(json!({"type": "response.completed", "sequence_number": 1,
        "response": {"id": "resp_big", "status": "completed"}}));
    let started = cpu_time::ProcessTime::now();
    let outcome = run(events).await;
    assert_eq!(outcome.message["stopReason"], "toolUse");
    assert_eq!(
        outcome.message["content"][0]["arguments"]["items"]
            .as_array()
            .map(Vec::len),
        Some(items)
    );
    assert!(started.elapsed().as_secs() < 5);
}

#[tokio::test]
async fn rejects_completed_streams_whose_tool_call_never_received_output_item_done() {
    let outcome = run(vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "bash", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "sequence_number": 1, "output_index": 0,
            "item_id": "fc_1", "delta": "{\"command\":\"rm -rf /tmp/build"}),
        json!({"type": "response.completed", "sequence_number": 2,
            "response": {"id": "resp_unfinished", "status": "completed"}}),
    ])
    .await;
    assert_eq!(
        error_text(&outcome),
        "OpenAI Responses stream completed with an unfinished tool call: bash (call_1|fc_1)"
    );
}

#[tokio::test]
async fn rejects_parallel_tool_calls_without_output_index_instead_of_running_mixed_up_calls() {
    let call = |n: &str| json!({"type": "function_call", "id": format!("fc_{n}"), "call_id": format!("call_{n}"), "name": "bash"});
    let with_args = |n: &str, args: &str| {
        let mut item = call(n);
        item["arguments"] = json!(args);
        item
    };
    let outcome = run(vec![
        json!({"type": "response.output_item.added", "item": with_args("a", "")}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_a", "delta": "{\"command\":\"echo a\"}"}),
        json!({"type": "response.output_item.added", "item": with_args("b", "")}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_b", "delta": "{\"command\":\"echo b\"}"}),
        json!({"type": "response.output_item.done", "item": with_args("a", "{\"command\":\"echo a\"}")}),
        json!({"type": "response.output_item.done", "item": with_args("b", "{\"command\":\"echo b\"}")}),
        json!({"type": "response.completed", "response": {"id": "resp_no_output_index", "status": "completed"}}),
    ])
    .await;
    assert_eq!(
        error_text(&outcome),
        "OpenAI Responses stream completed with an unfinished tool call: bash (call_a|fc_a)"
    );
}

#[tokio::test]
async fn forwards_parsed_provider_stream_events_in_order() {
    let outcome = run(early_eof()).await;
    assert_eq!(outcome.provider_events.len(), 3);
    let types: Vec<&str> = outcome
        .provider_events
        .iter()
        .map(|event| event["type"].as_str().expect("type"))
        .collect();
    assert_eq!(
        types,
        [
            "response.created",
            "response.output_item.added",
            "response.reasoning_text.delta"
        ]
    );
}

#[tokio::test]
async fn emits_an_error_final_result_when_the_wrapper_stream_ends_before_a_terminal_response_event()
{
    let outcome = run(early_eof()).await;
    let first = serde_json::to_value(outcome.events.first().expect("first")).expect("event");
    let last = serde_json::to_value(outcome.events.last().expect("last")).expect("event");
    assert_eq!(first["type"], "start");
    assert_eq!(last["type"], "error");
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        error_text(&outcome),
        "OpenAI Responses stream ended before a terminal response event"
    );
}

#[tokio::test]
async fn finalizes_completed_terminal_events_as_stop() {
    let outcome = run(completed()).await;
    let message = &outcome.message;
    assert_eq!(message["responseId"], "resp_completed");
    assert_eq!(message["stopReason"], "stop");
    assert_eq!(message["rawStopReason"], "completed");
    let usage = &message["usage"];
    assert_eq!(
        [
            usage["input"].as_i64(),
            usage["output"].as_i64(),
            usage["cacheRead"].as_i64(),
            usage["cacheWrite"].as_i64(),
            usage["totalTokens"].as_i64()
        ],
        [Some(15), Some(7), Some(2), Some(3), Some(27)]
    );
}

#[tokio::test]
async fn finalizes_incomplete_terminal_events_as_length_stops() {
    let outcome = run(incomplete("max_output_tokens")).await;
    let message = &outcome.message;
    assert_eq!(message["responseId"], "resp_incomplete");
    assert_eq!(message["stopReason"], "length");
    assert_eq!(message["rawStopReason"], "incomplete.max_output_tokens");
    let usage = &message["usage"];
    assert_eq!(
        [
            usage["input"].as_i64(),
            usage["output"].as_i64(),
            usage["cacheRead"].as_i64(),
            usage["totalTokens"].as_i64()
        ],
        [Some(25), Some(12), Some(5), Some(42)]
    );
}

#[tokio::test]
async fn finalizes_content_filtered_incomplete_responses_as_non_retryable_errors() {
    let outcome = run(incomplete("content_filter")).await;
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        outcome.message["rawStopReason"],
        "incomplete.content_filter"
    );
    assert_eq!(error_text(&outcome), "Response incomplete: content_filter");
}

#[tokio::test]
async fn preserves_unknown_provider_incomplete_reasons_as_non_retryable_errors() {
    let outcome = run(incomplete("max_time_limit")).await;
    assert_eq!(outcome.message["stopReason"], "error");
    assert_eq!(
        outcome.message["rawStopReason"],
        "incomplete.max_time_limit"
    );
    assert_eq!(error_text(&outcome), "Response incomplete: max_time_limit");
}

#[tokio::test]
async fn rejects_failed_terminal_events_with_the_provider_error() {
    let outcome = run(vec![json!({"type": "response.failed", "sequence_number": 0, "response": {
        "id": "resp_failed", "status": "failed", "error": {"code": "server_error", "message": "boom"},
    }})])
    .await;
    assert!(
        error_text(&outcome).contains("server_error: boom"),
        "{}",
        error_text(&outcome)
    );
    assert_eq!(outcome.message["rawStopReason"], "failed");
}

fn phased(phases: [&str; 2], terminal: &str) -> Vec<Value> {
    let mut events = vec![
        json!({"type": "response.output_item.added", "sequence_number": 0, "output_index": 0, "item": {
            "type": "message", "id": "msg_phase", "role": "assistant", "status": "in_progress",
            "content": [], "phase": phases[0]}}),
        json!({"type": "response.output_item.done", "sequence_number": 1, "output_index": 0, "item": {
            "type": "message", "id": "msg_phase", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "answer", "annotations": []}], "phase": phases[1]}}),
    ];
    if terminal == "incomplete" {
        events.push(json!({"type": "response.incomplete", "sequence_number": 2, "response": {
            "id": "resp_phase", "status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}}}));
    } else {
        events.push(json!({"type": "response.completed", "sequence_number": 2,
            "response": {"id": "resp_phase", "status": "completed"}}));
    }
    events
}

#[tokio::test]
async fn message_phases_finalize_as_stop_and_an_incomplete_terminal_replaces_the_provisional_stop()
{
    for phases in [
        ["commentary", "commentary"],
        ["final_answer", "final_answer"],
        ["commentary", "final_answer"],
    ] {
        let outcome = run(phased(phases, "completed")).await;
        assert_eq!(outcome.message["stopReason"], "stop", "{phases:?}");
    }
    let outcome = run(phased(["final_answer", "final_answer"], "incomplete")).await;
    assert_eq!(outcome.message["stopReason"], "length");
}
