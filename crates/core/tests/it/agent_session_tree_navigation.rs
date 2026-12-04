use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message},
    types::StopReason,
};
use pixy_core::core::{
    agent_session::{NavigateTreeOptions, PromptOptions},
    extensions::{SessionBeforeTreeEvent, SessionBeforeTreeResult, TreeSummary},
    messages::AgentMessage as CoreMessage,
    session_manager::SessionEntry,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{
    agent_session_compaction::{reply, settings},
    session_support::{Harness, HarnessOptions, create_harness, factory},
    summary_support::{assistant_json, mock_usage, user_message},
};

async fn harness_with(extension_factories: Vec<crate::session_support::Factory>) -> Harness {
    create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories,
        ..Default::default()
    })
    .await
}

async fn converse(harness: &Harness, prompts: &[&str]) {
    for prompt in prompts {
        harness.set_responses(vec![reply(&format!("answer to {prompt}"))]);
        harness
            .session
            .prompt(prompt, PromptOptions::default())
            .await
            .unwrap();
        harness.session.wait_for_idle().await;
    }
}

fn entries(harness: &Harness) -> Vec<SessionEntry> {
    harness.session_manager.lock().get_entries()
}

fn entries_with_role(harness: &Harness, role: &str) -> Vec<SessionEntry> {
    entries(harness)
        .into_iter()
        .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == role)
        .collect()
}

fn leaf_id(harness: &Harness) -> Option<String> {
    harness
        .session_manager
        .lock()
        .get_leaf_id()
        .map(str::to_owned)
}

fn id_of(entry: &Value) -> String {
    entry["id"].as_str().unwrap().to_owned()
}

fn summarize() -> NavigateTreeOptions {
    NavigateTreeOptions {
        summarize: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn should_navigate_to_user_message_and_put_text_in_editor() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["First message", "Second message"]).await;
    let first_user = entries_with_role(&harness, "user").remove(0);

    let result = harness
        .session
        .navigate_tree(&id_of(&first_user), NavigateTreeOptions::default())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text.as_deref(), Some("First message"));
    assert_eq!(
        leaf_id(&harness),
        first_user["parentId"].as_str().map(str::to_owned)
    );
}

#[tokio::test]
async fn should_navigate_to_non_user_message_without_editor_text() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Hello"]).await;
    let assistant = entries_with_role(&harness, "assistant").remove(0);

    let result = harness
        .session
        .navigate_tree(&id_of(&assistant), NavigateTreeOptions::default())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text, None);
    assert_eq!(leaf_id(&harness), Some(id_of(&assistant)));
}

#[tokio::test]
async fn should_create_branch_summary_when_navigating_with_summarize_true() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["What is 2+2?", "What is 3+3?"]).await;
    let first_user = entries_with_role(&harness, "user").remove(0);
    harness.set_responses(vec![reply("Summary of the abandoned branch")]);

    let result = harness
        .session
        .navigate_tree(&id_of(&first_user), summarize())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text.as_deref(), Some("What is 2+2?"));
    let summary = result.summary_entry.unwrap();
    assert_eq!(summary["type"], "branch_summary");
    assert!(
        summary["summary"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    assert_eq!(summary["parentId"], first_user["parentId"]);
    assert_eq!(leaf_id(&harness), Some(id_of(&summary)));
}

#[tokio::test]
async fn should_attach_summary_to_correct_parent_when_navigating_to_nested_user_message() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Message one", "Message two", "Message three"]).await;
    let users = entries_with_role(&harness, "user");
    assert_eq!(users.len(), 3);
    let second = users[1].clone();
    let parent_id = second["parentId"].as_str().unwrap().to_owned();
    harness.set_responses(vec![reply("Summary of messages two and three")]);

    let result = harness
        .session
        .navigate_tree(&id_of(&second), summarize())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text.as_deref(), Some("Message two"));
    let summary = result.summary_entry.unwrap();
    assert_eq!(summary["parentId"], json!(parent_id));
    let children = harness.session_manager.lock().get_children(&parent_id);
    assert_eq!(children.len(), 2);
    let mut kinds: Vec<&str> = children
        .iter()
        .map(|child| child["type"].as_str().unwrap())
        .collect();
    kinds.sort_unstable();
    assert!(kinds.contains(&"branch_summary"));
    assert!(kinds.contains(&"message"));
}

#[tokio::test]
async fn should_attach_summary_to_selected_node_when_navigating_to_assistant_message() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Hello", "Goodbye"]).await;
    let first_assistant = entries_with_role(&harness, "assistant").remove(0);
    harness.set_responses(vec![reply("Summary of the goodbye exchange")]);

    let result = harness
        .session
        .navigate_tree(&id_of(&first_assistant), summarize())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text, None);
    let summary = result.summary_entry.unwrap();
    assert_eq!(summary["parentId"], json!(id_of(&first_assistant)));
    assert_eq!(leaf_id(&harness), Some(id_of(&summary)));
}

#[tokio::test]
async fn preserves_the_branch_error_when_the_stream_cannot_find_its_provider() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["first branch", "abandoned branch"]).await;
    let target = entries_with_role(&harness, "user").remove(0);
    let prior_leaf = leaf_id(&harness);
    let provider = harness.model().provider.clone();
    harness
        .session
        .model_runtime()
        .lock()
        .unregister_provider(&provider);

    let error = harness
        .session
        .navigate_tree(&id_of(&target), summarize())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        format!("Branch summarization failed: Unknown provider: {provider}")
    );
    assert_eq!(leaf_id(&harness), prior_leaf);
    assert!(!harness.event_names().contains(&"auto_retry_start"));
}

#[tokio::test]
async fn should_handle_abort_during_summarization() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Tell me about something", "Continue"]).await;
    let before = entries(&harness).len();
    let leaf_before = leaf_id(&harness);
    let first_user = entries_with_role(&harness, "user").remove(0);
    let started = Arc::new(Notify::new());
    let notify = started.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let notify = notify.clone();
        Box::pin(async move {
            notify.notify_one();
            if let Some(signal) = request.options.stream.signal {
                signal.cancelled().await;
            }
            Ok(faux_assistant_message(
                "",
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::Aborted),
                    ..Default::default()
                },
            ))
        })
    }))]);

    let session = harness.session.clone();
    let target = id_of(&first_user);
    let navigation = tokio::spawn(async move { session.navigate_tree(&target, summarize()).await });
    started.notified().await;
    assert!(harness.session.is_compacting());
    harness.session.abort_branch_summary();
    let result = navigation.await.unwrap().unwrap();

    assert!(result.cancelled);
    assert!(result.aborted);
    assert!(result.summary_entry.is_none());
    assert_eq!(entries(&harness).len(), before);
    assert_eq!(leaf_id(&harness), leaf_before);
    assert!(!harness.session.is_compacting());
}

#[tokio::test]
async fn should_not_create_summary_when_navigating_without_summarize_option() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["First", "Second"]).await;
    let before = entries(&harness).len();
    let first_user = entries_with_role(&harness, "user").remove(0);

    harness
        .session
        .navigate_tree(&id_of(&first_user), NavigateTreeOptions::default())
        .await
        .unwrap();

    assert_eq!(entries(&harness).len(), before);
    assert!(
        entries(&harness)
            .iter()
            .all(|entry| entry["type"] != "branch_summary")
    );
}

#[tokio::test]
async fn should_handle_navigation_to_same_position_no_op() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Hello"]).await;
    let leaf_before = leaf_id(&harness).unwrap();
    let before = entries(&harness).len();

    let result = harness
        .session
        .navigate_tree(&leaf_before, NavigateTreeOptions::default())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(leaf_id(&harness), Some(leaf_before));
    assert_eq!(entries(&harness).len(), before);
}

#[tokio::test]
async fn should_support_custom_summarization_instructions() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["What is TypeScript?"]).await;
    let first_user = entries_with_role(&harness, "user").remove(0);
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = prompts.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let sink = sink.clone();
        Box::pin(async move {
            sink.lock()
                .push(serde_json::to_string(&request.context.messages).unwrap_or_default());
            Ok(faux_assistant_message(
                "Summary text. MONKEY MONKEY MONKEY",
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    let result = harness
        .session
        .navigate_tree(
            &id_of(&first_user),
            NavigateTreeOptions {
                summarize: true,
                custom_instructions: Some("End with exactly: MONKEY MONKEY MONKEY.".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let summary = result.summary_entry.unwrap();
    assert!(
        summary["summary"]
            .as_str()
            .unwrap()
            .contains("MONKEY MONKEY MONKEY")
    );
    assert!(
        prompts.lock()[0].contains("Additional focus: End with exactly: MONKEY MONKEY MONKEY.")
    );
}

#[tokio::test]
async fn should_navigate_between_branches_correctly() {
    let harness = harness_with(Vec::new()).await;
    converse(&harness, &["Main branch start", "Main branch continue"]).await;
    let first_assistant = entries_with_role(&harness, "assistant").remove(0);
    let users = entries_with_role(&harness, "user");
    let second_user = users[1].clone();

    harness
        .session_manager
        .lock()
        .branch(&id_of(&first_assistant))
        .unwrap();
    converse(&harness, &["Branch path"]).await;
    harness.set_responses(vec![reply("Summary of the branch path")]);

    let result = harness
        .session
        .navigate_tree(&id_of(&second_user), summarize())
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(result.editor_text.as_deref(), Some("Main branch continue"));
    let summary = result.summary_entry.unwrap();
    assert!(!summary["summary"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn persists_extension_provided_summary_usage_in_session_totals() {
    let usage: pixy_ai::types::Usage = serde_json::from_value(json!({
        "input": 10, "output": 20, "cacheRead": 30, "cacheWrite": 40, "totalTokens": 100,
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0.3, "cacheWrite": 0.4, "total": 1},
    }))
    .unwrap();
    let extension_usage = usage.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let usage = extension_usage.clone();
            api.on_sync::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                Ok(Some(SessionBeforeTreeResult {
                    summary: Some(TreeSummary {
                        summary: "Summary provided by extension".to_owned(),
                        details: None,
                        usage: Some(usage.clone()),
                    }),
                    ..Default::default()
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let (target_id, source_id) = {
        let mut manager = harness.session_manager.lock();
        let target = manager
            .append_message(user_message("first branch"))
            .unwrap();
        manager
            .append_message(CoreMessage::new(assistant_json(
                "first reply",
                mock_usage(1, 1, 0, 0),
            )))
            .unwrap();
        manager
            .append_message(user_message("abandoned branch work"))
            .unwrap();
        let source = manager
            .append_message(CoreMessage::new(assistant_json(
                "abandoned reply",
                mock_usage(1, 1, 0, 0),
            )))
            .unwrap();
        (target, source)
    };

    let result = harness
        .session
        .navigate_tree(&target_id, summarize())
        .await
        .unwrap();

    let summary = result.summary_entry.unwrap();
    assert_eq!(summary["type"], "branch_summary");
    assert_eq!(summary["parentId"], Value::Null);
    assert_eq!(summary["fromId"], json!(source_id));
    assert_eq!(summary["fromHook"], json!(true));
    assert_eq!(summary["summary"], "Summary provided by extension");
    assert_eq!(summary["usage"], serde_json::to_value(&usage).unwrap());
    let stats = harness.session.get_session_stats();
    assert_eq!(
        (
            stats.tokens.input,
            stats.tokens.output,
            stats.tokens.cache_read,
            stats.tokens.cache_write,
            stats.tokens.total
        ),
        (12, 22, 30, 40, 104)
    );
    assert_eq!(stats.cost, 1.0);
}
