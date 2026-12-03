use pixy_ai::{
    types::{CacheRetention, Context, ThinkingLevel},
    utils::transcript::normalize_context,
};
use pixy_core::core::{
    compaction::{
        CompactionPreparation, CompactionSettings, FileOperations, SummarizationOptions, compact,
        complete_summarization, generate_summary, generate_summary_with_usage,
    },
    messages::AgentMessage,
};
use serde_json::{Value, json};

use crate::summary_support::{
    Requests, mock_usage, model, options_with, scripted_stream_fn, summary_response, text_response,
    user_message,
};

fn normalized_usage(usage: Value) -> Value {
    let usage: pixy_ai::types::Usage = serde_json::from_value(usage).unwrap();
    serde_json::to_value(usage).unwrap()
}

fn mock_summary_response() -> pixy_ai::types::AssistantMessage {
    text_response("## Goal\nTest summary")
}

fn tool_call_response() -> pixy_ai::types::AssistantMessage {
    summary_response(
        json!([{"type": "toolCall", "id": "tool-call-1", "name": "read", "arguments": {"path": "README.md"}}]),
        "toolUse",
    )
}

fn length_response() -> pixy_ai::types::AssistantMessage {
    summary_response(json!([{"type": "text", "text": "partial"}]), "length")
}

fn messages() -> Vec<AgentMessage> {
    vec![user_message("Summarize this.")]
}

fn setup(queued: Vec<pixy_ai::types::AssistantMessage>) -> (SummarizationOptions, Requests) {
    let (stream_fn, requests) = scripted_stream_fn(mock_summary_response(), queued);
    (options_with(stream_fn), requests)
}

fn preparation(
    messages_to_summarize: Vec<AgentMessage>,
    previous_summary: Option<&str>,
) -> CompactionPreparation {
    CompactionPreparation {
        first_kept_entry_id: "entry-keep".to_owned(),
        messages_to_summarize,
        turn_prefix_messages: messages(),
        is_split_turn: true,
        tokens_before: 100,
        previous_summary: previous_summary.map(str::to_owned),
        file_ops: FileOperations::default(),
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 2000,
            keep_recent_tokens: 20,
        },
    }
}

#[tokio::test]
async fn uses_the_provided_thinking_level_for_reasoning_capable_models() {
    let (mut options, requests) = setup(vec![]);
    options.thinking_level = Some(ThinkingLevel::Medium);
    let result = generate_summary_with_usage(&messages(), &model(true), None, None, &options)
        .await
        .unwrap();
    assert_eq!(result.text, "## Goal\nTest summary");
    assert_eq!(
        serde_json::to_value(&result.usage).unwrap(),
        normalized_usage(mock_usage(10, 10, 0, 0))
    );
    assert_eq!(requests.len(), 1);
    let request = requests.options(0);
    assert_eq!(request.reasoning, Some(ThinkingLevel::Medium));
    assert_eq!(request.stream.api_key.as_deref(), Some("test-key"));
}

#[tokio::test]
async fn preserves_the_string_result_from_generate_summary() {
    let (options, _) = setup(vec![]);
    let text = generate_summary(&messages(), &model(false), None, None, &options)
        .await
        .unwrap();
    assert_eq!(text, "## Goal\nTest summary");
}

#[tokio::test]
async fn uses_fresh_routing_sessions_without_prompt_caching() {
    let (options, requests) = setup(vec![]);
    generate_summary(&messages(), &model(false), None, None, &options)
        .await
        .unwrap();
    generate_summary(&messages(), &model(false), None, None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    let first = requests.options(0);
    let second = requests.options(1);
    assert_eq!(first.stream.cache_retention, Some(CacheRetention::None));
    assert_eq!(second.stream.cache_retention, Some(CacheRetention::None));
    assert!(first.stream.session_id.is_some());
    assert_ne!(first.stream.session_id, second.stream.session_id);
}

#[tokio::test]
async fn honors_caller_supplied_routing_session_and_tool_choice_without_prompt_caching() {
    let (options, requests) = setup(vec![]);
    let mut request_options = pixy_ai::types::SimpleStreamOptions::default();
    request_options.stream.session_id = Some("current-routing-session".to_owned());
    request_options.stream.cache_retention = Some(CacheRetention::Long);
    request_options.tool_choice = Some(json!("auto"));
    let context = normalize_context(Context {
        system_prompt: Some("Summarize".to_owned()),
        messages: vec![],
        tools: vec![],
    });
    complete_summarization(
        &model(false),
        &context,
        request_options,
        options.stream_fn.as_ref(),
        None,
    )
    .await
    .unwrap();
    let seen = requests.options(0);
    assert_eq!(
        seen.stream.session_id.as_deref(),
        Some("current-routing-session")
    );
    assert_eq!(seen.stream.cache_retention, Some(CacheRetention::None));
    assert_eq!(seen.tool_choice, Some(json!("auto")));
}

#[tokio::test]
async fn preserves_the_previous_summary_without_an_empty_history_request_for_a_split_turn() {
    let (options, requests) = setup(vec![]);
    let result = compact(
        &preparation(vec![], Some("previous checkpoint")),
        &model(false),
        None,
        &options,
    )
    .await
    .unwrap();
    assert_eq!(requests.len(), 1);
    assert!(result.summary.contains("previous checkpoint"));
    let prompt = requests.context_json(0);
    assert!(prompt.contains("# Conversation\\n[User]: Summarize this."));
    assert!(prompt.contains(
        "# Instructions\\nThe messages above are earlier context from an ongoing conversation."
    ));
}

#[tokio::test]
async fn applies_custom_instructions_to_the_turn_prefix_summary_of_a_split_turn() {
    let (options, requests) = setup(vec![]);
    compact(
        &preparation(vec![], Some("previous checkpoint")),
        &model(false),
        Some("keep migration decisions"),
        &options,
    )
    .await
    .unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests
            .context_json(0)
            .contains("Additional focus: keep migration decisions")
    );
}

#[tokio::test]
async fn rejects_tool_calls_from_conversation_summaries() {
    let (options, _) = setup(vec![tool_call_response()]);
    let error = generate_summary_with_usage(&messages(), &model(false), None, None, &options)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Summarization attempted to call a tool")
    );
}

#[tokio::test]
async fn rejects_tool_calls_from_split_turn_summaries() {
    let (options, _) = setup(vec![tool_call_response()]);
    let error = compact(&preparation(vec![], None), &model(false), None, &options)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Turn prefix summarization attempted to call a tool")
    );
}

#[tokio::test]
async fn rejects_a_length_limited_history_summary() {
    let (options, _) = setup(vec![length_response()]);
    let error = generate_summary_with_usage(&messages(), &model(false), None, None, &options)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("generation hit the token cap"));
}

#[tokio::test]
async fn rejects_a_length_limited_split_turn_summary() {
    let (options, _) = setup(vec![length_response()]);
    let error = compact(&preparation(vec![], None), &model(false), None, &options)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("generation hit the token cap"));
}

#[tokio::test]
async fn does_not_set_reasoning_when_thinking_is_off() {
    let (mut options, requests) = setup(vec![]);
    options.thinking_level = Some(ThinkingLevel::Off);
    generate_summary(&messages(), &model(true), None, None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    let request = requests.options(0);
    assert_eq!(request.stream.api_key.as_deref(), Some("test-key"));
    assert_eq!(request.reasoning, None);
}

#[tokio::test]
async fn does_not_set_reasoning_for_non_reasoning_models() {
    let (mut options, requests) = setup(vec![]);
    options.thinking_level = Some(ThinkingLevel::Medium);
    generate_summary(&messages(), &model(false), None, None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    let request = requests.options(0);
    assert_eq!(request.stream.api_key.as_deref(), Some("test-key"));
    assert_eq!(request.reasoning, None);
}

#[tokio::test]
async fn leaves_anthropic_refusal_fallback_handling_to_pi_ai_model_metadata() {
    let (options, requests) = setup(vec![]);
    generate_summary(&messages(), &model(true), None, None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests.options(0).stream.metadata.is_empty());
}

#[tokio::test]
async fn does_not_set_anthropic_refusal_fallback_for_models_without_allowed_fallback_targets() {
    let (options, requests) = setup(vec![]);
    generate_summary(&messages(), &model(true), None, None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests.options(0).stream.metadata.is_empty());
}

#[tokio::test]
async fn combines_usage_from_split_turn_summaries() {
    let (options, requests) = setup(vec![]);
    let preparation = CompactionPreparation {
        tokens_before: 600_000,
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 16384,
            keep_recent_tokens: 20000,
        },
        ..preparation(messages(), None)
    };
    let result = compact(&preparation, &model(false), None, &options)
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    let mut expected = mock_usage(20, 20, 0, 0);
    expected["cost"]["totalFromProvider"] = Value::Bool(false);
    assert_eq!(
        serde_json::to_value(result.usage.unwrap()).unwrap(),
        normalized_usage(expected)
    );
}
