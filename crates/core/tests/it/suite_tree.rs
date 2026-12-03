use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{providers::faux::FauxModelDefinition, types::ThinkingLevel};
use pixy_core::core::{
    agent_session::NavigateTreeOptions,
    extensions::{MessageEndEvent, SessionBeforeTreeEvent, ToolCallEvent},
};
use serde_json::{Value, json};

use crate::session_support::{HarnessOptions, create_harness, factory};
use crate::suite_support::{
    assistant_entry, branch_message_roles, echo_tool, leaf_id, prompt, recording, reply, seen,
    tool_calls, user_entry,
};

const REQUEST: &str = "migrate the parser to streaming, keep the public API";

fn summarize() -> NavigateTreeOptions {
    NavigateTreeOptions {
        summarize: true,
        ..Default::default()
    }
}

fn ids(entries: &[Arc<Value>]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn includes_the_selected_user_message_which_leaves_the_context() {
    let to_summarize: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = to_summarize.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<SessionBeforeTreeEvent>(move |event, _ctx| {
                *sink.lock() = ids(&event.preparation.entries_to_summarize);
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    user_entry(&harness, "hello");
    assistant_entry(&harness, "hi");
    let target = user_entry(&harness, REQUEST);
    assistant_entry(&harness, "Done.");

    let result = harness
        .session
        .navigate_tree(&target, summarize())
        .await
        .unwrap();

    assert_eq!(result.editor_text.as_deref(), Some(REQUEST));
    assert!(to_summarize.lock().contains(&target));
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(REQUEST));
}

#[tokio::test]
async fn includes_the_selected_first_user_message_when_navigating_to_the_root() {
    let harness = create_harness(HarnessOptions::default()).await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    let target = user_entry(&harness, REQUEST);
    assistant_entry(&harness, "Done.");

    let result = harness
        .session
        .navigate_tree(&target, summarize())
        .await
        .unwrap();

    assert!(result.summary_entry.expect("summary entry")["parentId"].is_null());
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(REQUEST));
}

#[tokio::test]
async fn includes_a_selected_custom_message_which_leaves_the_context() {
    let harness = create_harness(HarnessOptions::default()).await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    user_entry(&harness, "hello");
    assistant_entry(&harness, "hi");
    let target = harness
        .session_manager
        .lock()
        .append_custom_message_entry("note", json!(REQUEST), true, None)
        .unwrap();
    assistant_entry(&harness, "Done.");

    let result = harness
        .session
        .navigate_tree(&target, summarize())
        .await
        .unwrap();

    assert_eq!(result.editor_text.as_deref(), Some(REQUEST));
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(REQUEST));
}

#[tokio::test]
async fn moves_a_user_message_at_the_leaf_back_to_the_editor_and_summarizes_it() {
    let harness = create_harness(HarnessOptions::default()).await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    user_entry(&harness, "hello");
    let parent = assistant_entry(&harness, "hi");
    let target = user_entry(&harness, REQUEST);

    let result = harness
        .session
        .navigate_tree(&target, summarize())
        .await
        .unwrap();

    assert_eq!(result.editor_text.as_deref(), Some(REQUEST));
    assert_eq!(
        result.summary_entry.expect("summary entry")["parentId"],
        parent.as_str()
    );
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(REQUEST));
}

#[tokio::test]
async fn keeps_selecting_an_assistant_message_at_the_leaf_a_no_op() {
    let harness = create_harness(HarnessOptions::default()).await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    user_entry(&harness, "hello");
    let leaf = assistant_entry(&harness, "hi");

    let result = harness
        .session
        .navigate_tree(&leaf, summarize())
        .await
        .unwrap();

    assert!(!result.cancelled && !result.aborted);
    assert!(result.editor_text.is_none() && result.summary_entry.is_none());
    assert_eq!(leaf_id(&harness), Some(leaf));
    assert!(requests.lock().is_empty());
}

#[tokio::test]
async fn summarizes_only_the_abandoned_branch_when_the_target_is_on_a_sibling_branch() {
    let seen_preparation: Arc<Mutex<(Vec<String>, Option<String>)>> = Arc::default();
    let sink = seen_preparation.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<SessionBeforeTreeEvent>(move |event, _ctx| {
                *sink.lock() = (
                    ids(&event.preparation.entries_to_summarize),
                    event.preparation.common_ancestor_id.clone(),
                );
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let requests = seen();
    harness.set_responses(vec![
        recording(&requests, "branch summary text"),
        recording(&requests, "branch summary text"),
    ]);
    user_entry(&harness, "hello");
    let b = assistant_entry(&harness, "hi");
    let c = user_entry(&harness, REQUEST);
    let d = assistant_entry(&harness, "Done.");
    harness.session_manager.lock().branch(&b).unwrap();
    let e = user_entry(&harness, "other prompt");
    let f = assistant_entry(&harness, "other reply");

    for target in [e, f] {
        harness.session_manager.lock().branch(&d).unwrap();
        harness
            .session
            .navigate_tree(&target, summarize())
            .await
            .unwrap();
        let (entries, ancestor) = seen_preparation.lock().clone();
        assert_eq!(ancestor.as_deref(), Some(b.as_str()));
        assert_eq!(entries, [c.clone(), d.clone()]);
    }
}

#[tokio::test]
async fn still_summarizes_only_the_entries_after_a_selected_assistant_message() {
    let harness = create_harness(HarnessOptions::default()).await;
    let requests = seen();
    harness.set_responses(vec![recording(&requests, "branch summary text")]);
    user_entry(&harness, "hello");
    let target = assistant_entry(&harness, "kept reply");
    user_entry(&harness, REQUEST);
    assistant_entry(&harness, "Done.");

    harness
        .session
        .navigate_tree(&target, summarize())
        .await
        .unwrap();

    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(REQUEST));
    assert!(!requests[0].contains("kept reply"));
}

fn reasoning_model() -> FauxModelDefinition {
    FauxModelDefinition {
        id: "faux-reasoning".into(),
        reasoning: Some(true),
        ..Default::default()
    }
}

fn context_level(harness: &crate::session_support::Harness) -> String {
    harness
        .session_manager
        .lock()
        .build_session_context()
        .thinking_level
}

#[tokio::test]
async fn records_the_live_thinking_level_on_the_new_branch_before_the_next_prompt() {
    let harness = create_harness(HarnessOptions {
        models: vec![reasoning_model()],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two"), reply("three")]);

    harness.session.set_thinking_level(ThinkingLevel::High);
    prompt(&harness, "one").await;
    let first_answer = leaf_id(&harness).unwrap();
    harness.session.set_thinking_level(ThinkingLevel::Low);
    prompt(&harness, "two").await;
    harness
        .session
        .navigate_tree(&first_answer, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert_eq!(context_level(&harness), "high");
    prompt(&harness, "three").await;

    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Low);
    assert_eq!(context_level(&harness), "low");
}

#[tokio::test]
async fn does_not_record_a_level_that_only_differs_from_the_branch_by_clamping() {
    let harness = create_harness(HarnessOptions {
        models: vec![reasoning_model()],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one")]);

    harness.session.set_thinking_level(ThinkingLevel::High);
    harness
        .session_manager
        .lock()
        .append_thinking_level_change("xhigh")
        .unwrap();
    prompt(&harness, "one").await;

    let levels: Vec<String> = harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .filter(|entry| entry["type"] == "thinking_level_change")
        .map(|entry| entry["thinkingLevel"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(levels.last().map(String::as_str), Some("xhigh"));
}

#[tokio::test]
async fn keeps_persisted_assistant_and_tool_result_message_order_when_extension_message_end_handlers_yield()
 {
    let harness = create_harness(HarnessOptions {
        tools: vec![echo_tool()],
        extension_factories: vec![factory(move |api| {
            api.on::<MessageEndEvent>(move |event, _ctx| {
                let is_assistant = event.message["role"] == "assistant";
                Box::pin(async move {
                    if is_assistant {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_calls(vec![
            ("echo", json!({"text": "one"})),
            ("echo", json!({"text": "two"})),
        ]),
        reply("done"),
    ]);

    prompt(&harness, "run tools").await;

    let roles = branch_message_roles(&harness);
    assert_eq!(
        roles,
        [
            "system",
            "user",
            "assistant",
            "toolResult",
            "toolResult",
            "assistant"
        ]
    );
}

#[tokio::test]
async fn runs_tool_call_handlers_after_the_assistant_tool_use_message_is_settled_in_the_session() {
    let roles_at_call: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let sink = roles_at_call.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![echo_tool()],
        extension_factories: vec![factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<ToolCallEvent>(move |_event, ctx| {
                let roles = ctx.with_session_manager(|manager| {
                    manager
                        .get_branch(None)
                        .iter()
                        .filter(|entry| entry["type"] == "message")
                        .map(|entry| entry["message"]["role"].as_str().unwrap().to_owned())
                        .collect::<Vec<_>>()
                })?;
                sink.lock().push(roles);
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_calls(vec![("echo", json!({"text": "hello"}))]),
        reply("done"),
    ]);

    prompt(&harness, "run tool").await;

    assert_eq!(*roles_at_call.lock(), [["system", "user", "assistant"]]);
}
