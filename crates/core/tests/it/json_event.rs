use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, faux_assistant_message, faux_text, faux_tool_call,
    },
    types::{AssistantMessageEvent, Message, SharedAssistantMessage, StopReason},
};
use pixy_core::{
    core::agent_session::AgentSessionEvent,
    modes::json_event::{JsonEventError, stringify_json_event, to_json_event},
};
use serde_json::{Value, json};

use crate::session_support::{Harness, HarnessOptions, create_harness};

fn updates(harness: &Harness) -> Vec<AgentSessionEvent> {
    harness
        .events
        .lock()
        .iter()
        .filter(|event| matches!(event, AgentSessionEvent::MessageUpdate { .. }))
        .cloned()
        .collect()
}

fn usage_of(message: &AgentMessage) -> Value {
    match message {
        AgentMessage::Llm(Message::Assistant(message)) => {
            serde_json::to_value(&message.usage).unwrap()
        }
        AgentMessage::Partial(message) => {
            message.read(|message| serde_json::to_value(&message.usage).unwrap())
        }
        _ => panic!("not an assistant message"),
    }
}

async fn measure_update_bytes(text: &str) -> usize {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        faux_assistant_message(text, Default::default()).into(),
    ]);

    harness
        .session
        .prompt("respond", Default::default())
        .await
        .unwrap();

    let session_updates = updates(&harness);
    assert!(!session_updates.is_empty());
    session_updates
        .iter()
        .map(|event| {
            let wire = to_json_event(event).unwrap();
            assert!(wire.get("message").is_none());
            assert!(wire["assistantMessageEvent"].get("partial").is_none());
            stringify_json_event(event).unwrap().len()
        })
        .sum()
}

#[tokio::test]
async fn emits_delta_only_message_updates_whose_size_scales_linearly() {
    let small = measure_update_bytes(&"x".repeat(2_000)).await;
    let large = measure_update_bytes(&"x".repeat(4_000)).await;

    assert!(large > small);
    assert!((large as f64) / (small as f64) < 2.2);
}

#[tokio::test]
async fn includes_the_tool_call_id_and_name_without_cumulative_snapshots() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        faux_assistant_message(
            faux_tool_call(
                "write",
                json!({"path": "output.txt", "content": "x".repeat(100)}),
                Some("call_7925".into()),
            ),
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);

    harness
        .session
        .prompt("write a file", Default::default())
        .await
        .unwrap();

    let update =
        updates(&harness)
            .into_iter()
            .find(|event| {
                matches!(
                    event,
                    AgentSessionEvent::MessageUpdate {
                        assistant_message_event:
                            pixy_ai::types::AssistantMessageEvent::ToolCallStart { .. },
                        ..
                    }
                )
            })
            .unwrap();
    let AgentSessionEvent::MessageUpdate { message, .. } = &update else {
        unreachable!()
    };

    assert_eq!(
        to_json_event(&update).unwrap(),
        json!({
            "type": "message_update",
            "usage": usage_of(message),
            "assistantMessageEvent": {
                "type": "toolcall_start",
                "contentIndex": 0,
                "id": "call_7925",
                "toolName": "write",
            },
        })
    );
}

#[tokio::test]
async fn includes_cumulative_usage_without_cumulative_message_snapshots() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        faux_assistant_message("hello", Default::default()).into(),
    ]);

    harness
        .session
        .prompt("respond", Default::default())
        .await
        .unwrap();

    let update = updates(&harness)
        .into_iter()
        .find(|event| match event {
            AgentSessionEvent::MessageUpdate { message, .. } => {
                usage_of(message)["totalTokens"].as_i64().unwrap_or(0) > 0
            }
            _ => false,
        })
        .unwrap();
    let AgentSessionEvent::MessageUpdate { message, .. } = &update else {
        unreachable!()
    };

    let wire = to_json_event(&update).unwrap();
    assert_eq!(wire["usage"], usage_of(message));
    assert!(wire.get("message").is_none());
    assert!(wire["assistantMessageEvent"].get("partial").is_none());
}

#[test]
fn rejects_a_message_update_that_is_not_for_an_assistant_message() {
    let event = AgentSessionEvent::MessageUpdate {
        message: AgentMessage::Custom(std::sync::Arc::new(json!({"role": "custom"}))),
        assistant_message_event: pixy_ai::types::AssistantMessageEvent::Start {
            partial: pixy_ai::types::SharedAssistantMessage::new(faux_assistant_message(
                faux_text("x"),
                Default::default(),
            )),
        },
    };

    assert!(matches!(
        to_json_event(&event),
        Err(JsonEventError::NotAssistantMessage)
    ));
}

#[test]
fn rejects_a_toolcall_start_that_does_not_point_at_a_tool_call() {
    let partial = pixy_ai::types::SharedAssistantMessage::new(faux_assistant_message(
        faux_text("x"),
        Default::default(),
    ));
    let event = AgentSessionEvent::MessageUpdate {
        message: AgentMessage::Partial(partial.clone()),
        assistant_message_event: pixy_ai::types::AssistantMessageEvent::ToolCallStart {
            content_index: 0,
            partial,
        },
    };

    assert_eq!(
        to_json_event(&event).unwrap_err().to_string(),
        "toolcall_start content at index 0 is not a tool call"
    );
}

#[test]
fn orders_optional_event_fields_like_the_original_objects() {
    let end = AgentSessionEvent::ToolExecutionEnd {
        tool_call_id: "c".into(),
        tool_name: "t".into(),
        result: Default::default(),
        is_error: false,
        duration_ms: Some(7),
        parent_tool_call_id: Some("p".into()),
    };
    let retry_end = AgentSessionEvent::AutoRetryEnd {
        success: false,
        attempt: 2,
        final_error: Some("boom".into()),
    };
    let info = AgentSessionEvent::SessionInfoChanged { name: None };

    assert_eq!(
        stringify_json_event(&end).unwrap(),
        r#"{"type":"tool_execution_end","toolCallId":"c","toolName":"t","result":{},"isError":false,"durationMs":7,"parentToolCallId":"p"}"#
    );
    assert_eq!(
        stringify_json_event(&retry_end).unwrap(),
        r#"{"type":"auto_retry_end","success":false,"attempt":2,"finalError":"boom"}"#
    );
    assert_eq!(
        stringify_json_event(&info).unwrap(),
        r#"{"type":"session_info_changed"}"#
    );
}

#[test]
fn serializes_compaction_results_and_summarization_retries_like_the_original_objects() {
    use pixy_core::core::{
        agent_session::{CompactionEventReason, SummarizationSource},
        compaction::CompactionResult,
    };

    let ended = AgentSessionEvent::CompactionEnd {
        reason: CompactionEventReason::Threshold,
        result: Some(CompactionResult {
            summary: "s".into(),
            first_kept_entry_id: "e1".into(),
            tokens_before: 120,
            estimated_tokens_after: Some(40),
            usage: None,
            details: Some(json!({"readFiles": [], "modifiedFiles": []})),
        }),
        aborted: false,
        will_retry: true,
        error_message: None,
    };
    let failed = AgentSessionEvent::CompactionEnd {
        reason: CompactionEventReason::Manual,
        result: None,
        aborted: true,
        will_retry: false,
        error_message: Some("x".into()),
    };
    let scheduled = AgentSessionEvent::SummarizationRetryScheduled {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 2000,
        error_message: "busy".into(),
    };
    let started = AgentSessionEvent::SummarizationRetryAttemptStart {
        source: SummarizationSource::Compaction(CompactionEventReason::Overflow),
    };
    let branch = AgentSessionEvent::SummarizationRetryAttemptStart {
        source: SummarizationSource::BranchSummary,
    };

    assert_eq!(
        stringify_json_event(&ended).unwrap(),
        r#"{"type":"compaction_end","reason":"threshold","result":{"summary":"s","firstKeptEntryId":"e1","tokensBefore":120,"estimatedTokensAfter":40,"details":{"readFiles":[],"modifiedFiles":[]}},"aborted":false,"willRetry":true}"#
    );
    assert_eq!(
        stringify_json_event(&failed).unwrap(),
        r#"{"type":"compaction_end","reason":"manual","aborted":true,"willRetry":false,"errorMessage":"x"}"#
    );
    assert_eq!(
        stringify_json_event(&scheduled).unwrap(),
        r#"{"type":"summarization_retry_scheduled","attempt":1,"maxAttempts":3,"delayMs":2000,"errorMessage":"busy"}"#
    );
    assert_eq!(
        stringify_json_event(&started).unwrap(),
        r#"{"type":"summarization_retry_attempt_start","source":"compaction","reason":"overflow"}"#
    );
    assert_eq!(
        stringify_json_event(&branch).unwrap(),
        r#"{"type":"summarization_retry_attempt_start","source":"branchSummary"}"#
    );
    assert_eq!(
        stringify_json_event(&AgentSessionEvent::SummarizationRetryFinished).unwrap(),
        r#"{"type":"summarization_retry_finished"}"#
    );
}

#[test]
fn serializing_a_delta_does_not_copy_the_cumulative_message() {
    let huge = "x".repeat(64 << 20);
    let partial =
        SharedAssistantMessage::new(faux_assistant_message(huge.as_str(), Default::default()));
    let event = AgentSessionEvent::MessageUpdate {
        message: AgentMessage::Partial(partial.clone()),
        assistant_message_event: AssistantMessageEvent::TextDelta {
            content_index: 0,
            delta: "y".into(),
            partial,
        },
    };

    let wire = to_json_event(&event).unwrap();

    assert_eq!(
        wire["assistantMessageEvent"],
        json!({"type": "text_delta", "contentIndex": 0, "delta": "y"})
    );
}
