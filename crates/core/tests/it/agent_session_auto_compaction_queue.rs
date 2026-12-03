use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::types::StopReason;
use pixy_core::core::{
    agent_session::{AgentSessionEvent, CompactionEventReason},
    session_manager::{SessionStorage, SummaryMetadata},
};
use serde_json::json;

use crate::agent_session_compaction::{
    AssistantOptions, append_assistant, append_user, assistant_for, assistant_json, now,
    recording_runner, seed_compactable_session, settings, use_summary_stream_fn,
};
use crate::session_support::{Harness, HarnessOptions, create_harness};

async fn harness_with_compaction_settings() -> Harness {
    let harness = create_harness(HarnessOptions::default()).await;
    harness
        .session
        .settings_manager()
        .lock()
        .apply_overrides(&settings(json!({"compaction": {"keepRecentTokens": 1}})));
    harness
}

fn first_entry_id(harness: &Harness) -> String {
    harness.session_manager.lock().get_entries()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn append_compaction(harness: &Harness, first_kept: &str, tokens_before: u64) {
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(first_kept),
            tokens_before,
            SummaryMetadata {
                from_hook: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
}

fn agent_messages(values: Vec<serde_json::Value>) -> Vec<pixy_agent::types::AgentMessage> {
    values
        .into_iter()
        .map(|value| serde_json::from_value(value).unwrap())
        .collect()
}

#[tokio::test]
async fn should_resume_after_threshold_compaction_when_only_agent_level_queued_messages_exist() {
    let harness = harness_with_compaction_settings().await;
    seed_compactable_session(&harness);
    use_summary_stream_fn(&harness, "compacted");
    harness
        .session
        .agent()
        .follow_up(pixy_agent::types::AgentMessage::Custom(Arc::new(json!({
            "role": "custom", "customType": "test",
            "content": [{"type": "text", "text": "Queued custom"}],
            "display": false, "timestamp": now(),
        }))));

    assert_eq!(harness.session.pending_message_count(), 0);
    assert!(harness.session.agent().has_queued_messages());

    let resume = harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    assert!(resume);
    assert_eq!(harness.faux.state().call_count, 0);
}

#[tokio::test]
async fn should_not_compact_repeatedly_after_overflow_recovery_already_attempted() {
    let harness = create_harness(HarnessOptions::default()).await;
    let message = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("prompt is too long"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&message, true, &*runner)
        .await;
    let mut repeated = message.clone();
    repeated.timestamp = now() + 1;
    harness
        .session
        .check_compaction_with(&repeated, true, &*runner)
        .await;

    assert_eq!(calls.lock().len(), 1);
    let failure = harness.events.lock().iter().any(|event| {
        matches!(event, AgentSessionEvent::CompactionEnd {
            reason: CompactionEventReason::Overflow,
            error_message: Some(message),
            ..
        } if message == "Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model.")
    });
    assert!(failure);
}

#[tokio::test]
async fn should_ignore_stale_pre_compaction_assistant_usage_on_pre_prompt_compaction_checks() {
    let harness = create_harness(HarnessOptions::default()).await;
    let stale_timestamp = now() - 10_000;
    let stale = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 610_000,
            timestamp: stale_timestamp,
        },
    );
    append_user(&harness, "before compaction", stale_timestamp - 1000);
    append_assistant(&harness, &stale);
    let first_kept = first_entry_id(&harness);
    append_compaction(&harness, &first_kept, stale.usage.total_tokens as u64);
    append_user(&harness, "after compaction", now());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&stale, false, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}

#[tokio::test]
async fn should_trigger_threshold_compaction_for_error_messages_using_last_successful_usage() {
    let harness = create_harness(HarnessOptions::default()).await;
    let successful = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 190_000,
            timestamp: now(),
        },
    );
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now() + 1000,
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "hello"}], "timestamp": now() - 1000}),
        assistant_json(&successful),
        json!({"role": "user", "content": [{"type": "text", "text": "retry"}], "timestamp": now() + 500}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert_eq!(*calls.lock(), [(CompactionEventReason::Threshold, false)]);
}

#[tokio::test]
async fn should_not_trigger_threshold_compaction_for_error_messages_when_no_prior_usage_exists() {
    let harness = create_harness(HarnessOptions::default()).await;
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "hello"}], "timestamp": now() - 1000}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}

#[tokio::test]
async fn should_not_trigger_threshold_compaction_for_error_messages_when_only_kept_pre_compaction_usage_exists()
 {
    let harness = create_harness(HarnessOptions::default()).await;
    let pre_compaction = now() - 10_000;
    let kept = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 190_000,
            timestamp: pre_compaction,
        },
    );
    append_user(&harness, "before compaction", pre_compaction - 1000);
    append_assistant(&harness, &kept);
    let first_kept = first_entry_id(&harness);
    append_compaction(&harness, &first_kept, kept.usage.total_tokens as u64);
    let failed = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("529 overloaded"),
            total_tokens: 0,
            timestamp: now(),
        },
    );
    harness.session.agent().set_messages(agent_messages(vec![
        json!({"role": "user", "content": [{"type": "text", "text": "kept user"}], "timestamp": pre_compaction - 1000}),
        assistant_json(&kept),
        json!({"role": "user", "content": [{"type": "text", "text": "new prompt"}], "timestamp": now() - 500}),
        assistant_json(&failed),
    ]));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = recording_runner(calls.clone());

    harness
        .session
        .check_compaction_with(&failed, true, &*runner)
        .await;

    assert!(calls.lock().is_empty());
}
