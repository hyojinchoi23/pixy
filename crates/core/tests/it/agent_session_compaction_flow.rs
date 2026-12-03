use pixy_core::core::{
    agent_session::{AgentSessionEvent, CompactionEventReason, PromptOptions},
    session_manager::SessionStorage,
};
use serde_json::json;

use crate::agent_session_compaction::{reply, settings};
use crate::session_support::{Harness, HarnessOptions, create_harness, role_of};

async fn harness_with_history(prompts: &[&str]) -> Harness {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        ..Default::default()
    })
    .await;
    let mut responses: Vec<_> = prompts.iter().map(|_| reply("answer")).collect();
    responses.extend((0..3).map(|_| reply("## Goal\nsummary")));
    responses.push(reply("after compaction"));
    harness.set_responses(responses);
    for text in prompts {
        harness
            .session
            .prompt(text, PromptOptions::default())
            .await
            .unwrap();
        harness.session.agent().wait_for_idle().await;
    }
    harness
}

#[tokio::test]
async fn should_trigger_manual_compaction_via_compact() {
    let harness = harness_with_history(&[
        "What is 2+2? Reply with just the number.",
        "What is 3+3? Reply with just the number.",
    ])
    .await;

    let result = harness.session.compact(None).await.unwrap();

    assert!(!result.summary.is_empty());
    assert!(result.tokens_before > 0);
    let messages = harness.session.messages();
    assert!(!messages.is_empty());
    assert_eq!(harness.roles()[1], "compactionSummary");
    assert!(
        messages
            .iter()
            .any(|message| role_of(message) == "compactionSummary")
    );
}

#[tokio::test]
async fn should_maintain_valid_session_state_after_compaction() {
    let harness = harness_with_history(&[
        "What is the capital of France? One word answer.",
        "What is the capital of Germany? One word answer.",
    ])
    .await;

    harness.session.compact(None).await.unwrap();
    harness
        .session
        .prompt(
            "What is the capital of Italy? One word answer.",
            PromptOptions::default(),
        )
        .await
        .unwrap();
    harness.session.agent().wait_for_idle().await;

    assert!(!harness.session.messages().is_empty());
    assert!(
        harness
            .session
            .messages()
            .iter()
            .any(|message| role_of(message) == "assistant")
    );
}

#[tokio::test]
async fn should_persist_compaction_to_session_file() {
    let harness = harness_with_history(&["Say hello", "Say goodbye"]).await;

    harness.session.compact(None).await.unwrap();

    let entries: Vec<_> = harness
        .session_manager
        .lock()
        .get_entries()
        .into_iter()
        .filter(|entry| entry["type"] == "compaction")
        .collect();
    assert_eq!(entries.len(), 1);
    assert!(!entries[0]["summary"].as_str().unwrap().is_empty());
    assert!(entries[0]["firstKeptEntryId"].is_string());
    assert!(entries[0]["tokensBefore"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn should_work_with_no_session_mode_in_memory_only() {
    let harness = harness_with_history(&[
        "What is 2+2? Reply with just the number.",
        "What is 3+3? Reply with just the number.",
    ])
    .await;
    assert!(harness.session.session_file().is_none());

    let result = harness.session.compact(None).await.unwrap();

    assert!(!result.summary.is_empty());
    let count = harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "compaction")
        .count();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn should_emit_compaction_events_during_manual_compaction() {
    let harness = harness_with_history(&["Say hello"]).await;

    harness.session.compact(None).await.unwrap();

    let compaction_events: Vec<_> = harness
        .events
        .lock()
        .iter()
        .filter(|event| {
            matches!(
                event,
                AgentSessionEvent::CompactionStart { .. } | AgentSessionEvent::CompactionEnd { .. }
            )
        })
        .cloned()
        .collect();
    assert_eq!(compaction_events.len(), 2);
    assert!(matches!(
        compaction_events[0],
        AgentSessionEvent::CompactionStart {
            reason: CompactionEventReason::Manual
        }
    ));
    assert!(matches!(
        compaction_events[1],
        AgentSessionEvent::CompactionEnd {
            reason: CompactionEventReason::Manual,
            aborted: false,
            will_retry: false,
            ..
        }
    ));
    assert!(harness.event_names().contains(&"message_end"));
}
