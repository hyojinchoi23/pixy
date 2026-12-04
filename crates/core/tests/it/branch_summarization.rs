use pixy_ai::types::ThinkingLevel;
use pixy_core::core::compaction::{
    GenerateBranchSummaryOptions, generate_branch_summary, prepare_branch_entries,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::summary_support::{
    assistant_json, mock_usage, model, scripted_stream_fn, summary_response, text_response,
};
use pixy_core::core::session_manager::SessionEntry;

fn entries() -> Vec<SessionEntry> {
    vec![Arc::new(json!({
        "type": "message", "id": "branch-user", "parentId": null,
        "timestamp": "1970-01-01T00:00:00.001Z",
        "message": {"role": "user", "content": "Abandoned request", "timestamp": 1},
    }))]
}

fn options(
    model: Arc<pixy_ai::types::Model>,
    stream_fn: pixy_core::core::compaction::StreamFn,
) -> GenerateBranchSummaryOptions {
    GenerateBranchSummaryOptions {
        stream_fn: Some(stream_fn),
        ..GenerateBranchSummaryOptions::new(model, CancellationToken::new())
    }
}

#[tokio::test]
async fn passes_the_thinking_level_only_for_reasoning_capable_models() {
    let (stream_fn, requests) = scripted_stream_fn(text_response("summary"), vec![]);
    let reasoning_model = model(true);
    let plain_model = model(false);

    let mut call = options(reasoning_model.clone(), stream_fn.clone());
    call.thinking_level = Some(ThinkingLevel::Xhigh);
    generate_branch_summary(&entries(), &call).await.unwrap();

    let mut call = options(reasoning_model, stream_fn.clone());
    call.thinking_level = Some(ThinkingLevel::Off);
    generate_branch_summary(&entries(), &call).await.unwrap();

    let mut call = options(plain_model, stream_fn);
    call.thinking_level = Some(ThinkingLevel::High);
    generate_branch_summary(&entries(), &call).await.unwrap();

    let seen: Vec<_> = (0..requests.len())
        .map(|index| requests.options(index).reasoning)
        .collect();
    assert_eq!(seen, vec![Some(ThinkingLevel::Xhigh), None, None]);
}

#[tokio::test]
async fn does_not_override_tool_choice_for_branch_summaries() {
    let (stream_fn, requests) = scripted_stream_fn(text_response("summary"), vec![]);
    generate_branch_summary(&entries(), &options(model(false), stream_fn))
        .await
        .unwrap();
    assert!(requests.options(0).tool_choice.is_none());
}

#[tokio::test]
async fn rejects_tool_calls_from_branch_summaries() {
    let response = summary_response(
        json!([{"type": "toolCall", "id": "tool-call-1", "name": "read", "arguments": {"path": "README.md"}}]),
        "toolUse",
    );
    let (stream_fn, _) = scripted_stream_fn(response, vec![]);
    let result = generate_branch_summary(&entries(), &options(model(false), stream_fn))
        .await
        .unwrap();
    assert_eq!(
        result.error.as_ref().map(|error| error.message.as_str()),
        Some("Branch summarization attempted to call a tool")
    );
}

#[tokio::test]
async fn rejects_length_limited_branch_summaries() {
    let response = summary_response(json!([{"type": "text", "text": "partial"}]), "length");
    let (stream_fn, _) = scripted_stream_fn(response, vec![]);
    let result = generate_branch_summary(&entries(), &options(model(false), stream_fn))
        .await
        .unwrap();
    assert_eq!(
        result.error.as_ref().map(|error| error.message.as_str()),
        Some(
            "Branch summarization failed: generation hit the token cap and the summary is incomplete"
        )
    );
}

#[test]
fn applies_context_edits_to_branch_entries() {
    let entry = |value: Value| -> SessionEntry { Arc::new(value) };
    let mut failed = assistant_json("FAILED_ATTEMPT", mock_usage(0, 0, 0, 0));
    failed["stopReason"] = json!("error");
    failed["errorMessage"] = json!("lost");
    let branch = vec![
        entry(json!({
            "type": "message", "id": "u1", "parentId": null, "timestamp": "1970-01-01T00:00:00.001Z",
            "message": {"role": "user", "content": "Investigate login", "timestamp": 1},
        })),
        entry(json!({
            "type": "message", "id": "failed", "parentId": "u1",
            "timestamp": "1970-01-01T00:00:00.002Z", "message": failed,
        })),
        entry(json!({
            "type": "context_edit", "id": "e1", "parentId": "failed",
            "timestamp": "1970-01-01T00:00:00.003Z", "targetId": "failed", "replacement": null,
        })),
        entry(json!({
            "type": "message", "id": "ok", "parentId": "e1", "timestamp": "1970-01-01T00:00:00.004Z",
            "message": assistant_json("ORIGINAL_TEXT", mock_usage(0, 0, 0, 0)),
        })),
        entry(json!({
            "type": "context_edit", "id": "e2", "parentId": "ok",
            "timestamp": "1970-01-01T00:00:00.005Z", "targetId": "ok",
            "replacement": {"content": "REPLACED_TEXT"},
        })),
    ];

    let messages: Vec<Value> = prepare_branch_entries(&branch, 0)
        .messages
        .iter()
        .map(|message| (**message).clone())
        .collect();
    let serialized = serde_json::to_string(&messages).unwrap();

    assert!(serialized.contains("Investigate login"));
    assert!(!serialized.contains("FAILED_ATTEMPT"));
    assert!(!serialized.contains("ORIGINAL_TEXT"));
    assert!(serialized.contains("REPLACED_TEXT"));
}
