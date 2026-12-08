use std::sync::Arc;

use parking_lot::Mutex;
use pixy_agent::types::BeforeToolCallResult;
use pixy_core::core::{
    agent_session::{
        AgentSessionEvent, CompactionEventReason, ExtensionBindings, NavigateTreeOptions,
    },
    extensions::CompactionResult as ExtensionCompaction,
    extensions::{
        CommandOptions, CompactionReason, ExtensionAPI, MessageContent, MessageEndEvent,
        MessageEndEventResult, SendUserMessageOptions, SessionBeforeCompactEvent,
        SessionBeforeCompactResult, SessionBeforeTreeEvent, SessionBeforeTreeResult,
        SessionCompactEvent, SessionInfoChangedEvent, SessionStartEvent, StreamingBehavior,
        ToolCallEvent,
    },
    messages::AgentMessage as CoreMessage,
};
use serde_json::json;
use tokio::sync::Notify;

use crate::agent_session_compaction::{settings, tool_reply};
use crate::session_support::{
    BoxedToolFuture, Factory, Harness, HarnessOptions, create_harness, factory, message_text,
    role_of, text_result, text_tool,
};
use crate::suite_support::{
    assistant_entry, call_count, failed, leaf_id, prompt, reply, user_entry,
};
use crate::summary_support::scripted_stream_fn;

fn session_name_events(harness: &Harness) -> Vec<Option<String>> {
    harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::SessionInfoChanged { name } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn api_slot() -> (Arc<Mutex<Option<ExtensionAPI>>>, Factory) {
    let slot: Arc<Mutex<Option<ExtensionAPI>>> = Arc::default();
    let sink = slot.clone();
    (
        slot,
        factory(move |api| {
            *sink.lock() = Some(api.clone());
            Ok(())
        }),
    )
}

#[tokio::test]
async fn emits_session_info_changed_when_agent_session_set_session_name_is_called() {
    let harness = create_harness(HarnessOptions::default()).await;

    harness.session.set_session_name("hello world");

    assert_eq!(
        harness.session_manager.lock().get_session_name().as_deref(),
        Some("hello world")
    );
    assert_eq!(session_name_events(&harness), [Some("hello world".into())]);
}

#[tokio::test]
async fn emits_session_info_changed_when_an_extension_calls_set_session_name() {
    let (slot, extension) = api_slot();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![extension],
        ..Default::default()
    })
    .await;

    slot.lock()
        .as_ref()
        .unwrap()
        .set_session_name("from extension")
        .unwrap();

    assert_eq!(
        harness.session_manager.lock().get_session_name().as_deref(),
        Some("from extension")
    );
    assert_eq!(
        session_name_events(&harness),
        [Some("from extension".into())]
    );
}

#[tokio::test]
async fn emits_session_info_changed_to_extensions() {
    let (slot, extension) = api_slot();
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let sink = seen.clone();
    let listener = factory(move |api| {
        let sink = sink.clone();
        api.on_sync::<SessionInfoChangedEvent>(move |event, _ctx| {
            sink.lock().push(event.name.clone());
            Ok(None)
        })?;
        Ok(())
    });
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![extension, listener],
        ..Default::default()
    })
    .await;

    slot.lock()
        .as_ref()
        .unwrap()
        .set_session_name("first")
        .unwrap();
    harness.session.set_session_name("second");
    for _ in 0..200 {
        if seen.lock().len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    assert_eq!(*seen.lock(), [Some("first".into()), Some("second".into())]);
}

#[tokio::test]
async fn filters_newlines_when_agent_session_set_session_name_is_called() {
    let harness = create_harness(HarnessOptions::default()).await;

    harness.session.set_session_name("hello\nworld\r\nagain");

    assert_eq!(
        harness.session_manager.lock().get_session_name().as_deref(),
        Some("hello world again")
    );
    assert_eq!(
        session_name_events(&harness),
        [Some("hello world again".into())]
    );
}

#[tokio::test]
async fn filters_newlines_when_an_extension_calls_set_session_name() {
    let (slot, extension) = api_slot();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![extension],
        ..Default::default()
    })
    .await;

    slot.lock()
        .as_ref()
        .unwrap()
        .set_session_name("from\nextension")
        .unwrap();

    assert_eq!(
        harness.session_manager.lock().get_session_name().as_deref(),
        Some("from extension")
    );
    assert_eq!(
        session_name_events(&harness),
        [Some("from extension".into())]
    );
}

#[tokio::test]
async fn clears_branch_summary_state_when_session_before_tree_cancels_navigation() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            api.on_sync::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                Ok(Some(SessionBeforeTreeResult {
                    cancel: Some(true),
                    ..Default::default()
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let target = user_entry(&harness, "first");
    assistant_entry(&harness, "reply");
    let current_leaf = user_entry(&harness, "second");
    assert_eq!(leaf_id(&harness), Some(current_leaf.clone()));

    let result = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();

    assert!(result.cancelled);
    assert!(result.editor_text.is_none() && result.summary_entry.is_none());
    assert!(!harness.session.is_compacting());
    assert_eq!(leaf_id(&harness), Some(current_leaf));
}

#[tokio::test]
async fn allows_extensions_to_replace_finalized_assistant_usage_cost() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            api.on_sync::<MessageEndEvent>(move |event, _ctx| {
                let mut message = (*event.message).clone();
                if message["role"] != "assistant" {
                    return Ok(None);
                }
                message["usage"]["cost"]["total"] = json!(0.123);
                Ok(Some(MessageEndEventResult {
                    message: Some(CoreMessage::new(message)),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("hello")]);

    prompt(&harness, "hi").await;

    let assistant = harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "assistant")
        .expect("assistant message");
    assert_eq!(assistant["usage"]["cost"]["total"], 0.123);
    let end = harness
        .events
        .lock()
        .iter()
        .find_map(|event| match event {
            AgentSessionEvent::MessageEnd { message }
                if serde_json::to_value(message).unwrap()["role"] == "assistant" =>
            {
                Some(serde_json::to_value(message).unwrap())
            }
            _ => None,
        })
        .expect("assistant message_end");
    assert_eq!(end["usage"]["cost"]["total"], 0.123);
}

async fn retries_transient_error(error_message: &str, max_retries: u32) {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({
            "retry": {"enabled": true, "maxRetries": max_retries, "baseDelayMs": 1}
        }))),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        failed(error_message),
        reply("recovered after reconnect"),
    ]);

    prompt(&harness, "test").await;

    assert_eq!(call_count(&harness), 2);
    let starts: Vec<String> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AutoRetryStart { error_message, .. } => Some(error_message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(starts, [error_message]);
    let ends: Vec<bool> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AutoRetryEnd { success, .. } => Some(*success),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [true]);
    let texts: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "assistant")
        .map(message_text)
        .collect();
    assert!(texts.contains(&"recovered after reconnect".to_owned()));
}

#[tokio::test]
async fn retries_transient_network_connection_lost_failures() {
    retries_transient_error("Network connection lost.", 3).await;
}

const OPENAI_RETRY: &str = "An error occurred while processing your request. You can retry your request, or contact us through our help center at help.openai.com if the error persists. Please include the request ID req_******** in your message.";
const BEDROCK_RETRY: &str = "{\"message\":\"The system encountered an unexpected error during processing. Try your request again.\"}";

#[tokio::test]
async fn retries_openai_explicit_retry_guidance() {
    retries_transient_error(OPENAI_RETRY, 3).await;
}

#[tokio::test]
async fn retries_bedrock_explicit_retry_guidance() {
    retries_transient_error(BEDROCK_RETRY, 3).await;
}

#[tokio::test]
async fn lets_a_tool_call_handler_terminate_the_run_after_blocking_execution() {
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("echo", |_args| -> BoxedToolFuture {
            Box::pin(async { Err("tool should have been blocked".to_owned()) })
        })],
        extension_factories: vec![factory(move |api| {
            api.on_sync::<ToolCallEvent>(move |_event, _ctx| {
                Ok(Some(BeforeToolCallResult {
                    block: true,
                    reason: Some("Blocked by terminating policy".into()),
                    terminate: Some(true),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        crate::suite_support::tool_calls(vec![("echo", json!({"text": "hello"}))]),
        reply("should not run"),
    ]);

    prompt(&harness, "hi").await;

    assert_eq!(harness.pending_responses(), 1);
    let terminate = harness.events.lock().iter().find_map(|event| match event {
        AgentSessionEvent::ToolExecutionEnd { result, .. } => Some(result.terminate),
        _ => None,
    });
    assert_eq!(terminate, Some(Some(true)));
    assert!(harness.session.messages().iter().any(|message| {
        let value = serde_json::to_value(message).unwrap();
        value["role"] == "toolResult" && value["isError"] == true
    }));
    assert!(
        !harness
            .session
            .messages()
            .iter()
            .any(|message| message_text(message) == "should not run")
    );
}

#[derive(Clone, Debug, PartialEq)]
struct RecordedCompaction {
    kind: &'static str,
    reason: CompactionReason,
    will_retry: bool,
}

async fn compaction_harness(recorded: Arc<Mutex<Vec<RecordedCompaction>>>) -> Harness {
    let sink = recorded.clone();
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let before = sink.clone();
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                before.lock().push(RecordedCompaction {
                    kind: "session_before_compact",
                    reason: event.reason,
                    will_retry: event.will_retry,
                });
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "summary from extension".into(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                        details: Some(json!({})),
                        usage: None,
                    }),
                }))
            })?;
            let after = sink.clone();
            api.on_sync::<SessionCompactEvent>(move |event, _ctx| {
                after.lock().push(RecordedCompaction {
                    kind: "session_compact",
                    reason: event.reason,
                    will_retry: event.will_retry,
                });
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    prompt(&harness, "first").await;
    prompt(&harness, "second").await;
    harness
}

fn expected(reason: CompactionReason, will_retry: bool) -> Vec<RecordedCompaction> {
    vec![
        RecordedCompaction {
            kind: "session_before_compact",
            reason,
            will_retry,
        },
        RecordedCompaction {
            kind: "session_compact",
            reason,
            will_retry,
        },
    ]
}

#[tokio::test]
async fn reports_manual_reason_for_compact() {
    let recorded = Arc::default();
    let harness = compaction_harness(Arc::clone(&recorded)).await;

    harness.session.compact(None).await.unwrap();

    assert_eq!(*recorded.lock(), expected(CompactionReason::Manual, false));
}

#[tokio::test]
async fn reports_threshold_reason_for_auto_compaction() {
    let recorded = Arc::default();
    let harness = compaction_harness(Arc::clone(&recorded)).await;

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    assert_eq!(
        *recorded.lock(),
        expected(CompactionReason::Threshold, false)
    );
}

#[tokio::test]
async fn reports_overflow_reason_and_will_retry_for_overflow_recovery() {
    let recorded = Arc::default();
    let harness = compaction_harness(Arc::clone(&recorded)).await;

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Overflow, true)
        .await;

    assert_eq!(*recorded.lock(), expected(CompactionReason::Overflow, true));
}

fn dynamic_tools(session_start_tools: Vec<(&'static str, &'static str)>) -> Factory {
    factory(move |api| {
        let handle = api.clone();
        let tools = session_start_tools.clone();
        api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
            for (name, snippet) in &tools {
                let mut tool = text_tool(name, |_args| -> BoxedToolFuture {
                    Box::pin(async { Ok(text_result("ok")) })
                });
                tool.options.prompt_snippet = Some((*snippet).to_owned());
                handle.register_tool(tool)?;
            }
            Ok(None)
        })?;
        Ok(())
    })
}

fn extension_tools() -> Factory {
    dynamic_tools(vec![
        ("ask_question", "Ask a question"),
        ("dynamic_tool", "Run dynamic test behavior"),
    ])
}

fn tool_names(harness: &Harness) -> Vec<String> {
    let mut names: Vec<String> = harness
        .session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.sort();
    names
}

fn active_names(harness: &Harness) -> Vec<String> {
    let mut names = harness.session.get_active_tool_names();
    names.sort();
    names
}

#[tokio::test]
async fn filters_built_in_and_extension_tools_from_available_and_active_tools() {
    let harness = create_harness(HarnessOptions {
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        excluded_tool_names: Some(vec!["read".into(), "ask_question".into()]),
        extension_factories: vec![extension_tools()],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;

    let all = tool_names(&harness);
    assert!(!all.contains(&"read".to_owned()));
    assert!(!all.contains(&"ask_question".to_owned()));
    assert!(all.contains(&"bash".to_owned()));
    assert!(all.contains(&"dynamic_tool".to_owned()));
    assert_eq!(
        active_names(&harness),
        [
            "bash",
            "dynamic_tool",
            "edit",
            "find",
            "grep",
            "webfetch",
            "write"
        ]
    );
    let prompt = harness.session.system_prompt();
    assert!(!prompt.contains("- read:"));
    assert!(!prompt.contains("ask_question"));
    assert!(prompt.contains("- dynamic_tool: Run dynamic test behavior"));
}

#[tokio::test]
async fn lets_excluded_tools_override_the_allowlist() {
    let harness = create_harness(HarnessOptions {
        allowed_tool_names: Some(vec!["read".into(), "bash".into(), "ask_question".into()]),
        excluded_tool_names: Some(vec!["read".into(), "ask_question".into()]),
        initial_active_tool_names: Some(vec!["read".into(), "bash".into(), "ask_question".into()]),
        extension_factories: vec![extension_tools()],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;

    assert_eq!(tool_names(&harness), ["bash"]);
    assert_eq!(harness.session.get_active_tool_names(), ["bash"]);
    let prompt = harness.session.system_prompt();
    assert!(prompt.contains("- bash:"));
    assert!(!prompt.contains("- read:"));
    assert!(!prompt.contains("ask_question"));
}

#[tokio::test]
async fn matches_allowlist_and_denylist_patterns() {
    let harness = create_harness(HarnessOptions {
        allowed_tool_names: Some(vec!["*_tool".into(), "ask_*".into(), "re*".into()]),
        excluded_tool_names: Some(vec!["ask*".into()]),
        initial_active_tool_names: Some(vec!["*_tool".into(), "ask_*".into(), "re*".into()]),
        extension_factories: vec![extension_tools()],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;

    assert_eq!(tool_names(&harness), ["dynamic_tool", "read"]);
    assert_eq!(active_names(&harness), ["dynamic_tool", "read"]);
}

#[tokio::test]
async fn summarizes_tree_branches_when_request_auth_has_no_api_key() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    let response: pixy_ai::types::AssistantMessage = serde_json::from_value(json!({
        "content": [{"type": "text", "text": "branch summary text"}],
        "api": "faux", "provider": "faux", "model": "faux-1",
        "usage": {
            "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.25}
        },
        "stopReason": "stop", "timestamp": 1,
    }))
    .unwrap();
    let (stream_fn, requests) = scripted_stream_fn(response, Vec::new());
    harness.session.agent().set_stream_fn(stream_fn);
    let target = user_entry(&harness, "first branch");
    assistant_entry(&harness, "first reply");
    user_entry(&harness, "abandoned branch work");
    assistant_entry(&harness, "abandoned reply");

    let result = harness
        .session
        .navigate_tree(
            &target,
            NavigateTreeOptions {
                summarize: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!result.cancelled);
    assert_eq!(requests.len(), 1);
    assert!(requests.options(0).stream.api_key.is_none());
    let summary = result.summary_entry.expect("summary entry");
    assert_eq!(summary["type"], "branch_summary");
    assert!(
        summary["summary"]
            .as_str()
            .unwrap()
            .contains("branch summary text")
    );
    assert_eq!(summary["usage"]["cost"]["total"], 0.25);
}

#[tokio::test]
async fn treats_extension_origin_queued_slash_command_follow_ups_as_raw_user_text() {
    let command_runs: Arc<Mutex<Vec<String>>> = Arc::default();
    let (slot, capture) = api_slot();
    let runs = command_runs.clone();
    let command = factory(move |api| {
        let runs = runs.clone();
        api.register_command(
            "testcmd",
            CommandOptions {
                description: Some("Test command".into()),
                get_argument_completions: None,
                handler: Arc::new(move |(args, _ctx)| {
                    let runs = runs.clone();
                    Box::pin(async move {
                        runs.lock().push(args);
                        Ok(())
                    })
                }),
            },
        )
    });
    let release = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let (tool_release, tool_started) = (release.clone(), started.clone());
    let wait_tool = text_tool("wait", move |_args| -> BoxedToolFuture {
        let (release, started) = (tool_release.clone(), tool_started.clone());
        Box::pin(async move {
            started.notify_one();
            release.notified().await;
            Ok(text_result("released"))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![wait_tool],
        extension_factories: vec![capture, command],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("first turn complete"),
        reply("queued follow-up handled by model"),
    ]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt(
                "start",
                pixy_core::core::agent_session::PromptOptions::default(),
            )
            .await
    });
    started.notified().await;
    tokio::task::yield_now().await;
    slot.lock()
        .as_ref()
        .unwrap()
        .send_user_message(
            MessageContent::Text("/testcmd queued".into()),
            SendUserMessageOptions {
                deliver_as: Some(StreamingBehavior::FollowUp),
                expand_prompt_templates: None,
            },
        )
        .unwrap();
    release.notify_one();
    run.await.unwrap().unwrap();
    harness.session.wait_for_idle().await;

    assert!(command_runs.lock().is_empty());
    let users: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect();
    assert_eq!(users, ["start", "/testcmd queued"]);
    assert!(
        harness
            .session
            .messages()
            .iter()
            .any(|message| message_text(message) == "queued follow-up handled by model")
    );
}

#[tokio::test]
async fn a_synchronous_abort_from_an_auto_retry_start_subscriber_cancels_the_retry_delay() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({
            "retry": {"enabled": true, "maxRetries": 3, "baseDelayMs": 600000}
        }))),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        failed("Network connection lost."),
        reply("never used"),
    ]);
    let session = harness.session.clone();
    std::mem::forget(harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::AutoRetryStart { .. }) {
            session.abort_retry();
        }
    }));

    tokio::time::timeout(std::time::Duration::from_secs(20), prompt(&harness, "test"))
        .await
        .expect("the retry delay must be cancelled");

    assert_eq!(call_count(&harness), 1);
    let ends: Vec<bool> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AutoRetryEnd { success, .. } => Some(*success),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [false]);
}
