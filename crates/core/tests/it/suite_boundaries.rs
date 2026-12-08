use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::types::StopReason;
use pixy_core::core::{
    agent_session::AgentSessionEvent,
    extensions::CompactionResult as ExtensionCompaction,
    extensions::{
        AgentBeforeSettleEvent, AgentEndEvent, AgentSettledEvent, AgentStartEvent, BoundaryResult,
        CustomMessage, MessageContent, MessageEndEvent, SendMessageOptions, SendUserMessageOptions,
        SessionBeforeCompactEvent, SessionBeforeCompactResult, SessionBoundaryDraft,
        StreamingBehavior, TurnEndEvent,
    },
    session_manager::SummaryMetadata,
};
use serde_json::{Value, json};

use crate::agent_session_compaction::{
    AssistantOptions, append_assistant, append_user, assistant_for, now, settings, tool_reply,
};
use crate::session_support::{
    Factory, HarnessOptions, create_harness, factory, text_result, text_tool,
};
use crate::suite_support::{
    call_count, commit, continue_with, count_events, custom, edit, entries, entries_of_type,
    failed, has_custom_message, last_user_entry_id, message_ids_with_roles, model_def,
    projected_texts, prompt, recording, reply, seen, stopped, with_timestamp,
};

fn handoff(summary: &str) -> SessionBoundaryDraft {
    SessionBoundaryDraft::Compaction {
        summary: summary.to_owned(),
        first_kept_entry_id: None,
        details: None,
        usage: None,
    }
}

fn custom_message(custom_type: &str, content: &str, display: bool) -> SessionBoundaryDraft {
    SessionBoundaryDraft::CustomMessage(CustomMessage {
        custom_type: custom_type.to_owned(),
        content: MessageContent::Text(content.to_owned()),
        display,
        details: None,
    })
}

fn summary_from_preparation(summary: &'static str) -> Factory {
    factory(move |api| {
        api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
            Ok(Some(SessionBeforeCompactResult {
                cancel: None,
                compaction: Some(ExtensionCompaction {
                    summary: summary.to_owned(),
                    first_kept_entry_id: event.preparation["firstKeptEntryId"]
                        .as_str()
                        .map(str::to_owned),
                    tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                    details: None,
                    usage: None,
                }),
            }))
        })?;
        Ok(())
    })
}

fn once() -> Arc<Mutex<bool>> {
    Arc::new(Mutex::new(false))
}

fn first_time(flag: &Arc<Mutex<bool>>) -> bool {
    !std::mem::replace(&mut *flag.lock(), true)
}

#[tokio::test]
async fn commits_a_retain_none_turn_end_compaction_and_explicitly_continues_once() {
    let handled = once();
    let observed: Arc<Mutex<Vec<String>>> = Arc::default();
    let requests = seen();
    let (flag, ids) = (handled.clone(), observed.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, ids) = (flag.clone(), ids.clone());
            api.on_sync::<TurnEndEvent>(move |event, _ctx| {
                ids.lock().push(event.message_entry_id.clone());
                if !first_time(&flag) {
                    return Ok(None);
                }
                Ok(Some(continue_with(vec![
                    SessionBoundaryDraft::Compaction {
                        summary: "exact handoff".into(),
                        first_kept_entry_id: None,
                        details: Some(json!({"source": "test"})),
                        usage: None,
                    },
                ])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply("discarded response"),
        recording(&requests, "continued from handoff"),
    ]);

    prompt(&harness, "discarded prompt").await;

    let compactions = entries_of_type(&harness, "compaction");
    let compaction = compactions.first().expect("compaction entry");
    assert_eq!(compaction["summary"], "exact handoff");
    assert_eq!(compaction["firstKeptEntryId"], compaction["id"]);
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("exact handoff"));
    assert!(!requests[0].contains("discarded prompt"));
    assert!(!requests[0].contains("discarded response"));
    assert_eq!(observed.lock().len(), 2);
    assert_eq!(count_events(&harness, "agent_settled"), 1);
}

async fn preserves_queue_scheduling(kind: &'static str) {
    let handled = once();
    let requests = seen();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<TurnEndEvent>(move |_event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                if kind == "steering" || kind == "both" {
                    handle.send_user_message(
                        MessageContent::Text("queued steering".into()),
                        SendUserMessageOptions {
                            deliver_as: Some(StreamingBehavior::Steer),
                            expand_prompt_templates: None,
                        },
                    )?;
                }
                if kind == "follow-up" || kind == "both" {
                    handle.send_user_message(
                        MessageContent::Text("queued follow-up".into()),
                        SendUserMessageOptions {
                            deliver_as: Some(StreamingBehavior::FollowUp),
                            expand_prompt_templates: None,
                        },
                    )?;
                }
                Ok(Some(continue_with(vec![handoff("exact handoff")])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply("first"),
        recording(&requests, "second"),
        recording(&requests, "third"),
    ]);

    prompt(&harness, "start").await;

    let requests = requests.lock();
    assert!(requests[0].contains("exact handoff"));
    match kind {
        "steering" => {
            assert_eq!(call_count(&harness), 2);
            assert!(requests[0].contains("queued steering"));
            assert!(!requests[0].contains("queued follow-up"));
        }
        "follow-up" => {
            assert_eq!(call_count(&harness), 2);
            assert!(requests[0].contains("queued follow-up"));
        }
        _ => {
            assert_eq!(call_count(&harness), 3);
            assert!(requests[0].contains("queued steering"));
            assert!(!requests[0].contains("queued follow-up"));
            assert!(requests[1].contains("queued follow-up"));
        }
    }
}

#[tokio::test]
async fn preserves_steering_queue_scheduling_around_a_turn_end_handoff() {
    preserves_queue_scheduling("steering").await;
}

#[tokio::test]
async fn preserves_follow_up_queue_scheduling_around_a_turn_end_handoff() {
    preserves_queue_scheduling("follow-up").await;
}

#[tokio::test]
async fn preserves_both_queue_scheduling_around_a_turn_end_handoff() {
    preserves_queue_scheduling("both").await;
}

fn compaction_settings() -> pixy_core::core::settings_manager::Settings {
    settings(json!({"compaction": {"enabled": true, "keepRecentTokens": 1, "reserveTokens": 0}}))
}

#[tokio::test]
async fn keeps_a_boundary_replacement_verbatim_through_threshold_compaction() {
    let handled = once();
    let requests = seen();
    let instruction = "EXACT-REPLACEMENT-INSTRUCTION ".repeat(100);
    let (flag, text) = (handled.clone(), instruction.clone());
    let mut settings = compaction_settings();
    settings.insert("toolMode".into(), json!("codemode"));
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 2_000, 100)],
        settings: Some(settings),
        uses_default_tools: true,
        extension_factories: vec![
            factory(move |api| {
                let (flag, text) = (flag.clone(), text.clone());
                api.on_sync::<TurnEndEvent>(move |event, ctx| {
                    if !first_time(&flag) {
                        return Ok(None);
                    }
                    let branch = ctx.with_session_manager(|manager| manager.get_branch(None))?;
                    let user = last_user_entry_id(&branch);
                    Ok(Some(continue_with(vec![
                        edit(&user, json!({"content": text})),
                        edit(&event.message_entry_id, Value::Null),
                        custom("bookkeeping", json!({"source": "test"})),
                    ])))
                })?;
                Ok(())
            }),
            summary_from_preparation("older history summary"),
        ],
        ..Default::default()
    })
    .await;
    append_user(&harness, "older input", now() - 2);
    let older = with_timestamp("older answer", StopReason::Stop, now() - 1);
    append_assistant(&harness, &older);
    harness.session.refresh_context();
    harness.set_responses(vec![
        reply("answered original input"),
        recording(&requests, "answered replacement"),
    ]);

    prompt(&harness, "original input").await;

    assert!(count_events(&harness, "compaction_start") > 0);
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("EXACT-REPLACEMENT-INSTRUCTION"));
}

#[tokio::test]
async fn keeps_boundary_input_verbatim_through_threshold_compaction_when_metadata_follows_it() {
    let handled = once();
    let requests = seen();
    let instruction = "EXACT-UNSENT-INSTRUCTION ".repeat(100);
    let (flag, text) = (handled.clone(), instruction.clone());
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 2_000, 100)],
        settings: Some(compaction_settings()),
        extension_factories: vec![
            factory(move |api| {
                let (flag, text) = (flag.clone(), text.clone());
                api.on_sync::<TurnEndEvent>(move |_event, _ctx| {
                    if !first_time(&flag) {
                        return Ok(None);
                    }
                    Ok(Some(continue_with(vec![
                        custom_message("next-work", &text, false),
                        custom("bookkeeping", json!({"source": "test"})),
                    ])))
                })?;
                Ok(())
            }),
            summary_from_preparation("older history summary"),
        ],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), recording(&requests, "second")]);

    prompt(&harness, &"old input ".repeat(500)).await;

    assert!(count_events(&harness, "compaction_start") > 0);
    let requests = requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains("EXACT-UNSENT-INSTRUCTION"));
}

#[tokio::test]
async fn refreshes_canonical_context_before_publishing_boundary_entry_notifications() {
    let handled = once();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let flag = flag.clone();
            api.on_sync::<TurnEndEvent>(move |_event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                Ok(Some(commit(vec![
                    custom("metadata", json!(true)),
                    custom_message("visible-context", "committed context", true),
                ])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let snapshots: Arc<Mutex<Vec<String>>> = Arc::default();
    let (sink, session) = (snapshots.clone(), harness.session.clone());
    std::mem::forget(harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::EntryAppended { .. }) {
            sink.lock()
                .push(serde_json::to_string(&session.messages()).unwrap());
        }
    }));
    harness.set_responses(vec![reply("done")]);

    prompt(&harness, "start").await;

    let snapshots = snapshots.lock();
    assert_eq!(snapshots.len(), 2);
    assert!(
        snapshots
            .iter()
            .all(|snapshot| snapshot.contains("committed context"))
    );
}

#[tokio::test]
async fn continues_from_an_agent_before_settle_custom_message_before_final_settlement() {
    let requested = once();
    let requests = seen();
    let flag = requested.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let flag = flag.clone();
            api.on_sync::<AgentBeforeSettleEvent>(move |_event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                Ok(Some(continue_with(vec![custom_message(
                    "test-continuation",
                    "continue now",
                    false,
                )])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), recording(&requests, "second")]);

    prompt(&harness, "start").await;

    assert!(requests.lock()[0].contains("continue now"));
    assert!(
        entries(&harness)
            .iter()
            .any(|entry| entry["type"] == "custom_message"
                && entry["customType"] == "test-continuation"
                && entry["display"] == false)
    );
    assert_eq!(count_events(&harness, "agent_start"), 2);
    assert_eq!(count_events(&harness, "agent_settled"), 1);
}

#[tokio::test]
async fn persists_custom_context_queued_by_agent_end_before_pre_settlement_continuation() {
    let first_run = Arc::new(Mutex::new(true));
    let continued = once();
    let requests = seen();
    let (run, done) = (first_run.clone(), continued.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (run, handle) = (run.clone(), api.clone());
            api.on_sync::<AgentEndEvent>(move |_event, _ctx| {
                if !std::mem::replace(&mut *run.lock(), false) {
                    return Ok(None);
                }
                handle.send_message(
                    CustomMessage {
                        custom_type: "agent-end-context".into(),
                        content: MessageContent::Text("queued after agent end".into()),
                        display: false,
                        details: None,
                    },
                    SendMessageOptions {
                        trigger_turn: Some(false),
                        deliver_as: None,
                    },
                )?;
                Ok(None)
            })?;
            let done = done.clone();
            api.on_sync::<AgentBeforeSettleEvent>(move |event, _ctx| {
                if !first_time(&done) {
                    return Ok(None);
                }
                let pending = serde_json::to_string(
                    &event
                        .proposal
                        .context
                        .pending_messages
                        .iter()
                        .map(|m| (**m).clone())
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                let context = serde_json::to_string(
                    &event
                        .proposal
                        .context
                        .context_messages
                        .iter()
                        .map(|m| (**m).clone())
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                assert!(pending.contains("queued after agent end"));
                assert!(!context.contains("queued after agent end"));
                Ok(Some(BoundaryResult {
                    entries: None,
                    should_continue: Some(true),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), recording(&requests, "second")]);

    prompt(&harness, "start").await;

    assert!(requests.lock()[0].contains("queued after agent end"));
    assert!(has_custom_message(&harness, "agent-end-context"));
}

#[tokio::test]
async fn keeps_a_pre_settlement_follow_up_deferred_until_the_explicit_continuation_would_stop() {
    let handled = once();
    let requests = seen();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<AgentBeforeSettleEvent>(move |_event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                handle.send_user_message(
                    MessageContent::Text("queued follow-up".into()),
                    SendUserMessageOptions {
                        deliver_as: Some(StreamingBehavior::FollowUp),
                        expand_prompt_templates: None,
                    },
                )?;
                Ok(Some(continue_with(vec![custom_message(
                    "boundary",
                    "boundary context",
                    false,
                )])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply("first"),
        recording(&requests, "second"),
        recording(&requests, "follow-up response"),
    ]);

    prompt(&harness, "start").await;

    assert_eq!(call_count(&harness), 3);
    let requests = requests.lock();
    assert!(requests[0].contains("boundary context"));
    assert!(!requests[0].contains("queued follow-up"));
    assert!(requests[1].contains("queued follow-up"));
}

#[tokio::test]
async fn defers_runs_started_by_agent_settled_handlers_until_every_settled_handler_completes() {
    let triggered = once();
    let lifecycle: Arc<Mutex<Vec<String>>> = Arc::default();
    let (flag, log) = (triggered.clone(), lifecycle.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let log_start = log.clone();
            api.on_sync::<AgentStartEvent>(move |_event, _ctx| {
                log_start.lock().push("start".into());
                Ok(None)
            })?;
            let (flag, log_first, handle) = (flag.clone(), log.clone(), api.clone());
            api.on_sync::<AgentSettledEvent>(move |_event, ctx| {
                log_first
                    .lock()
                    .push(format!("settled-first:{}", ctx.is_idle()?));
                if !first_time(&flag) {
                    return Ok(None);
                }
                handle.send_message(
                    CustomMessage {
                        custom_type: "settled-trigger".into(),
                        content: MessageContent::Text("start later".into()),
                        display: false,
                        details: None,
                    },
                    SendMessageOptions {
                        trigger_turn: Some(true),
                        deliver_as: None,
                    },
                )?;
                Ok(None)
            })?;
            let log_second = log.clone();
            api.on_sync::<AgentSettledEvent>(move |_event, ctx| {
                log_second
                    .lock()
                    .push(format!("settled-second:{}", ctx.is_idle()?));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), reply("second")]);

    prompt(&harness, "start").await;
    harness.session.wait_for_idle().await;

    assert_eq!(
        *lifecycle.lock(),
        [
            "start",
            "settled-first:true",
            "settled-second:true",
            "start",
            "settled-first:true",
            "settled-second:true",
        ]
    );
}

#[tokio::test]
async fn does_not_let_an_invalid_explicit_continuation_suppress_natural_tool_continuation() {
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("noop", |_args| {
            Box::pin(async { Ok(text_result("done")) })
        })],
        extension_factories: vec![factory(move |api| {
            api.on_sync::<TurnEndEvent>(move |event, ctx| {
                let branch = ctx.with_session_manager(|manager| manager.get_branch(None))?;
                let user = last_user_entry_id(&branch);
                let mut targets = vec![user, event.message_entry_id.clone()];
                targets.extend(event.tool_result_entry_ids.iter().cloned());
                Ok(Some(continue_with(
                    targets
                        .iter()
                        .map(|target| edit(target, Value::Null))
                        .collect(),
                )))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_reply("noop"), reply("must not run")]);

    prompt(&harness, "start").await;

    assert_eq!(call_count(&harness), 2);
}

#[tokio::test]
async fn does_not_compact_from_usage_belonging_to_a_boundary_omitted_assistant() {
    let handled = once();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 10_000, 100)],
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "keepRecentTokens": 1, "reserveTokens": 300}}),
        )),
        extension_factories: vec![factory(move |api| {
            api.on_sync::<MessageEndEvent>(move |event, _ctx| {
                let mut message = (*event.message).clone();
                if message["role"] != "assistant" {
                    return Ok(None);
                }
                message["usage"]["input"] = json!(9_800);
                message["usage"]["output"] = json!(1);
                message["usage"]["totalTokens"] = json!(9_801);
                Ok(Some(message_end_result(message)))
            })?;
            let flag = flag.clone();
            api.on_sync::<TurnEndEvent>(move |event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                Ok(Some(commit(vec![edit(
                    &event.message_entry_id,
                    Value::Null,
                )])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("short response")]);

    prompt(&harness, "small prompt").await;

    assert_eq!(count_events(&harness, "compaction_start"), 0);
    let tokens = harness
        .session
        .get_context_usage()
        .and_then(|usage| usage.tokens);
    assert!(tokens.unwrap_or(0) < 2_000);
}

#[tokio::test]
async fn does_not_trigger_successful_response_overflow_from_usage_captured_before_a_boundary_edit()
{
    let handled = once();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 5_000, 100)],
        settings: Some(compaction_settings()),
        extension_factories: vec![factory(move |api| {
            api.on_sync::<MessageEndEvent>(move |event, _ctx| {
                let mut message = (*event.message).clone();
                if message["role"] != "assistant" {
                    return Ok(None);
                }
                message["usage"]["input"] = json!(5_100);
                message["usage"]["output"] = json!(1);
                message["usage"]["totalTokens"] = json!(5_101);
                Ok(Some(message_end_result(message)))
            })?;
            let flag = flag.clone();
            api.on_sync::<TurnEndEvent>(move |_event, ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                let branch = ctx.with_session_manager(|manager| manager.get_branch(None))?;
                let user = last_user_entry_id(&branch);
                Ok(Some(commit(vec![edit(&user, Value::Null)])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("done")]);

    prompt(&harness, "large input that is later omitted").await;

    assert_eq!(count_events(&harness, "compaction_start"), 0);
    let tokens = harness
        .session
        .get_context_usage()
        .and_then(|usage| usage.tokens);
    assert!(tokens.unwrap_or(0) < 2_000);
}

fn message_end_result(message: Value) -> pixy_core::core::extensions::MessageEndEventResult {
    pixy_core::core::extensions::MessageEndEventResult {
        message: Some(pixy_core::core::messages::AgentMessage::new(message)),
    }
}

#[tokio::test]
async fn persists_custom_context_sent_during_pre_settlement_before_continuing() {
    let handled = once();
    let requests = seen();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<AgentBeforeSettleEvent>(move |_event, _ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                handle.send_message(
                    CustomMessage {
                        custom_type: "pending-boundary".into(),
                        content: MessageContent::Text("persist before continue".into()),
                        display: false,
                        details: None,
                    },
                    SendMessageOptions {
                        trigger_turn: Some(false),
                        deliver_as: None,
                    },
                )?;
                Ok(Some(BoundaryResult {
                    entries: None,
                    should_continue: Some(true),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), recording(&requests, "second")]);

    prompt(&harness, "start").await;

    assert_eq!(call_count(&harness), 2);
    assert!(requests.lock()[0].contains("persist before continue"));
    assert!(has_custom_message(&harness, "pending-boundary"));
}

#[tokio::test]
async fn does_not_consume_queued_input_when_pre_settlement_drafts_leave_system_only_context() {
    let handled = once();
    let flag = handled.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<AgentBeforeSettleEvent>(move |_event, ctx| {
                if !first_time(&flag) {
                    return Ok(None);
                }
                handle.send_user_message(
                    MessageContent::Text("still queued".into()),
                    SendUserMessageOptions {
                        deliver_as: Some(StreamingBehavior::FollowUp),
                        expand_prompt_templates: None,
                    },
                )?;
                let branch = ctx.with_session_manager(|manager| manager.get_branch(None))?;
                let targets = message_ids_with_roles(&branch, &["user", "assistant", "toolResult"]);
                Ok(Some(continue_with(
                    targets
                        .iter()
                        .map(|target| edit(target, Value::Null))
                        .collect(),
                )))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), reply("must not run")]);

    prompt(&harness, "start").await;

    assert_eq!(call_count(&harness), 1);
    assert_eq!(harness.session.pending_message_count(), 1);
}

#[tokio::test]
async fn commits_pre_settlement_drafts_but_suppresses_continuation_when_aborted_during_the_hook() {
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (started_hook, release_hook) = (started.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (started, release) = (started_hook.clone(), release_hook.clone());
            api.on::<AgentBeforeSettleEvent>(move |_event, _ctx| {
                let (started, release) = (started.clone(), release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(Some(continue_with(vec![custom(
                        "committed-after-abort",
                        json!(true),
                    )])))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), reply("must not run")]);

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
    let abort = harness.session.abort();
    release.notify_one();
    abort.await;
    run.await.unwrap().unwrap();

    assert_eq!(call_count(&harness), 1);
    assert!(
        entries(&harness)
            .iter()
            .any(|entry| entry["type"] == "custom"
                && entry["customType"] == "committed-after-abort"
                && entry["data"] == true)
    );
    let settled: Vec<_> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AgentSettled { aborted } => Some(*aborted),
            _ => None,
        })
        .collect();
    assert_eq!(settled, [true]);
}

#[tokio::test]
async fn does_not_trigger_threshold_compaction_from_post_edit_usage_captured_before_a_later_compaction()
 {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 10_000, 100)],
        settings: Some(compaction_settings()),
        ..Default::default()
    })
    .await;
    let user_id = append_user(&harness, "small input", now() - 3);
    harness
        .session_manager
        .lock()
        .append_context_edit(&user_id, json!({"content": "edited input"}))
        .unwrap();
    let mut response = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Stop,
            error_message: None,
            total_tokens: 50_001,
            timestamp: now() - 2,
        },
    );
    response.usage.input = 50_000;
    response.usage.output = 1;
    append_assistant(&harness, &response);
    harness
        .session_manager
        .lock()
        .append_compaction(
            "small summary",
            Some(&user_id),
            50_001,
            SummaryMetadata::default(),
        )
        .unwrap();
    harness.session.refresh_context();
    let error = assistant_for(
        &harness,
        AssistantOptions {
            stop_reason: StopReason::Error,
            error_message: Some("invalid_api_key"),
            total_tokens: 0,
            timestamp: now() + 1_000,
        },
    );

    let ran = harness.session.check_compaction(&error, false).await;

    assert!(!ran);
    assert_eq!(count_events(&harness, "compaction_start"), 0);
}

#[tokio::test]
async fn does_not_treat_retained_pre_compaction_assistant_usage_as_post_compaction_usage() {
    let harness = create_harness(HarnessOptions::default()).await;
    let mut retained = with_timestamp("retained", StopReason::Stop, now());
    retained.usage.input = 10_000;
    retained.usage.total_tokens = 10_001;
    let retained_id = append_assistant(&harness, &retained);
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(&retained_id),
            10_001,
            SummaryMetadata::default(),
        )
        .unwrap();
    harness.session.refresh_context();

    let usage = harness.session.get_context_usage().expect("usage");
    assert!(usage.tokens.is_none());
}

#[tokio::test]
async fn keeps_truncated_tool_attempts_in_context_for_the_natural_next_turn() {
    let executed = once();
    let requests = seen();
    let ran = executed.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("unsafe_truncated_tool", move |_args| {
            *ran.lock() = true;
            Box::pin(async { Ok(text_result("executed")) })
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        truncated_tool_call("unsafe_truncated_tool", json!({"value": "partial"})),
        recording(&requests, "completed natural continuation"),
    ]);

    prompt(&harness, "start").await;

    assert!(!*executed.lock());
    assert_eq!(call_count(&harness), 2);
    assert!(requests.lock()[0].contains("may be truncated"));
    assert!(entries_of_type(&harness, "context_edit").is_empty());
}

fn truncated_tool_call(name: &str, args: Value) -> pixy_ai::providers::faux::FauxResponseStep {
    pixy_ai::providers::faux::faux_assistant_message(
        vec![pixy_ai::providers::faux::faux_tool_call(name, args, None)],
        pixy_ai::providers::faux::FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Length),
            ..Default::default()
        },
    )
    .into()
}

fn recovery_summary_factory() -> Factory {
    summary_from_preparation("recovered input")
}

fn recovery_settings() -> pixy_core::core::settings_manager::Settings {
    settings(json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}))
}

fn stamped(
    text: &'static str,
    stop_reason: StopReason,
    offset: i64,
) -> pixy_ai::providers::faux::FauxResponseStep {
    pixy_ai::providers::faux::FauxResponseStep::Factory(Arc::new(move |_request| {
        let message = with_timestamp(text, stop_reason, now() + offset);
        Box::pin(async move { Ok(message) })
    }))
}

fn length_assistant_ids(harness: &crate::session_support::Harness) -> Vec<String> {
    entries_of_type(harness, "message")
        .iter()
        .filter(|entry| {
            entry["message"]["role"] == "assistant" && entry["message"]["stopReason"] == "length"
        })
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect()
}

fn omitted_ids(harness: &crate::session_support::Harness) -> Vec<String> {
    entries_of_type(harness, "context_edit")
        .iter()
        .map(|entry| entry["targetId"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn resets_length_recovery_after_a_successful_intermediate_assistant_turn() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1000, 100)],
        settings: Some(recovery_settings()),
        tools: vec![text_tool("noop", |_args| {
            Box::pin(async { Ok(text_result("done")) })
        })],
        extension_factories: vec![recovery_summary_factory()],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        stopped("first partial", StopReason::Length),
        tool_reply("noop"),
        stamped("second partial", StopReason::Length, 1_000),
        stamped("completed second recovery", StopReason::Stop, 2_000),
    ]);

    prompt(&harness, &"x".repeat(5000)).await;

    let length = length_assistant_ids(&harness);
    let omitted = omitted_ids(&harness);
    assert_eq!(length.len(), 2);
    assert!(length.iter().all(|id| omitted.contains(id)));
    assert_eq!(call_count(&harness), 3);
}

#[tokio::test]
async fn gives_a_distinct_queued_follow_up_its_own_length_recovery_budget() {
    let queued = once();
    let flag = queued.clone();
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1000, 100)],
        settings: Some(recovery_settings()),
        extension_factories: vec![
            recovery_summary_factory(),
            factory(move |api| {
                let (flag, handle) = (flag.clone(), api.clone());
                api.on_sync::<AgentEndEvent>(move |event, _ctx| {
                    if *flag.lock()
                        || !event
                            .messages
                            .iter()
                            .any(|message| message["content"][0]["text"] == "first recovered")
                    {
                        return Ok(None);
                    }
                    *flag.lock() = true;
                    handle.send_user_message(
                        MessageContent::Text("distinct follow-up".into()),
                        SendUserMessageOptions {
                            deliver_as: Some(StreamingBehavior::FollowUp),
                            expand_prompt_templates: None,
                        },
                    )?;
                    Ok(None)
                })?;
                Ok(())
            }),
        ],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        stopped("first partial", StopReason::Length),
        reply("first recovered"),
        stamped("follow-up partial", StopReason::Length, 1_000),
        stamped("follow-up recovered", StopReason::Stop, 2_000),
    ]);

    prompt(&harness, &"x".repeat(5000)).await;

    let length = length_assistant_ids(&harness);
    let omitted = omitted_ids(&harness);
    assert_eq!(length.len(), 2);
    assert!(length.iter().all(|id| omitted.contains(id)));
    assert_eq!(call_count(&harness), 4);
}

#[tokio::test]
async fn finishes_retry_bookkeeping_when_a_retry_receives_a_nonretryable_error() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 2, "baseDelayMs": 1}}),
        )),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![failed("overloaded_error"), failed("invalid_api_key")]);

    prompt(&harness, "start").await;

    assert_eq!(call_count(&harness), 2);
    assert!(harness.events.lock().iter().any(|event| matches!(
        event,
        AgentSessionEvent::AutoRetryEnd { success: false, attempt: 1, final_error: Some(error) }
            if error == "invalid_api_key"
    )));
}

#[tokio::test]
async fn omits_a_recoverable_projected_replacement_by_its_source_entry_id() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1_000, 100)],
        settings: Some(compaction_settings()),
        uses_default_tools: true,
        extension_factories: vec![factory(move |api| {
            api.on_sync::<SessionBeforeCompactEvent>(move |_event, _ctx| {
                Ok(Some(SessionBeforeCompactResult {
                    cancel: Some(true),
                    compaction: None,
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    append_user(&harness, &"x".repeat(5_000), now() - 2);
    let partial = with_timestamp("original partial", StopReason::Length, now() - 1);
    let partial_id = append_assistant(&harness, &partial);
    harness
        .session_manager
        .lock()
        .append_context_edit(
            &partial_id,
            json!({"content": [{"type": "text", "text": "edited partial"}]}),
        )
        .unwrap();
    harness.session.refresh_context();
    harness.set_responses(vec![reply("new answer")]);

    prompt(&harness, "next prompt").await;

    let edits = entries_of_type(&harness, "context_edit");
    let last = edits
        .iter()
        .rev()
        .find(|entry| entry["targetId"] == partial_id.as_str())
        .expect("edit for partial");
    assert!(last["replacement"].is_null());
    assert!(!projected_texts(&harness).contains(&"edited partial".to_owned()));
}

#[tokio::test]
async fn recovers_an_explicit_overflow_error_after_a_retained_boundary_replacement() {
    let replaced = once();
    let overflow_id: Arc<Mutex<Option<String>>> = Arc::default();
    let (flag, sink) = (replaced.clone(), overflow_id.clone());
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1_000, 100)],
        settings: Some(compaction_settings()),
        extension_factories: vec![
            factory(move |api| {
                let (flag, sink) = (flag.clone(), sink.clone());
                api.on_sync::<TurnEndEvent>(move |event, _ctx| {
                    if *flag.lock()
                        || !matches!(
                            event.outcome,
                            pixy_core::core::extensions::AgentActivityOutcome::Error
                        )
                    {
                        return Ok(None);
                    }
                    *flag.lock() = true;
                    *sink.lock() = Some(event.message_entry_id.clone());
                    Ok(Some(commit(vec![edit(
                        &event.message_entry_id,
                        json!({"content": [{"type": "text", "text": "retained error"}]}),
                    )])))
                })?;
                Ok(())
            }),
            summary_from_preparation("recovered overflow"),
        ],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        error_with_text("retained error", "prompt is too long"),
        reply("recovered"),
    ]);

    prompt(&harness, &"x".repeat(5_000)).await;

    assert_eq!(call_count(&harness), 2);
    let overflow = overflow_id.lock().clone().expect("overflow id");
    let edits = entries_of_type(&harness, "context_edit");
    let last = edits
        .iter()
        .rev()
        .find(|entry| entry["targetId"] == overflow.as_str())
        .expect("edit for overflow");
    assert!(last["replacement"].is_null());
}

fn error_with_text(text: &str, message: &str) -> pixy_ai::providers::faux::FauxResponseStep {
    pixy_ai::providers::faux::faux_assistant_message(
        text,
        pixy_ai::providers::faux::FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::Error),
            error_message: Some(message.to_owned()),
            ..Default::default()
        },
    )
    .into()
}

#[tokio::test]
async fn keeps_follow_up_work_behind_an_automatic_error_retry() {
    let queued = once();
    let requests = seen();
    let lifecycle: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let flag = queued.clone();
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 2, "baseDelayMs": 1}}),
        )),
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<TurnEndEvent>(move |event, _ctx| {
                if *flag.lock()
                    || !matches!(
                        event.outcome,
                        pixy_core::core::extensions::AgentActivityOutcome::Error
                    )
                {
                    return Ok(None);
                }
                *flag.lock() = true;
                handle.send_user_message(
                    MessageContent::Text("queued follow-up".into()),
                    SendUserMessageOptions {
                        deliver_as: Some(StreamingBehavior::FollowUp),
                        expand_prompt_templates: None,
                    },
                )?;
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let log = lifecycle.clone();
    std::mem::forget(harness.session.subscribe(move |event| match event {
        AgentSessionEvent::AgentEnd { .. } => log.lock().push("agent_end"),
        AgentSessionEvent::AutoRetryStart { .. } => log.lock().push("auto_retry_start"),
        _ => {}
    }));
    harness.set_responses(vec![
        failed("overloaded_error"),
        recording(&requests, "retry recovered"),
        recording(&requests, "follow-up completed"),
    ]);

    prompt(&harness, "start").await;
    harness.session.wait_for_idle().await;

    assert_eq!(call_count(&harness), 3);
    let requests = requests.lock();
    assert!(!requests[0].contains("queued follow-up"));
    assert!(requests[1].contains("queued follow-up"));
    assert_eq!(lifecycle.lock()[..2], ["agent_end", "auto_retry_start"]);
}

#[tokio::test]
async fn marks_the_exhausted_retry_run_as_final() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 1, "baseDelayMs": 1}}),
        )),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![failed("overloaded_error"), failed("overloaded_error")]);

    prompt(&harness, "start").await;

    let will_retry: Vec<bool> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AgentEnd { will_retry, .. } => Some(*will_retry),
            _ => None,
        })
        .collect();
    assert_eq!(will_retry, [true, false]);
    assert!(harness.events.lock().iter().any(|event| matches!(
        event,
        AgentSessionEvent::AutoRetryEnd {
            success: false,
            attempt: 1,
            ..
        }
    )));
}

#[tokio::test]
async fn keeps_omissions_and_does_not_retry_when_recovery_compaction_fails() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1000, 100)],
        settings: Some(settings(json!({
            "compaction": {"keepRecentTokens": 1, "reserveTokens": 0},
            "retry": {"enabled": false, "maxRetries": 0, "baseDelayMs": 1}
        }))),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        stopped("partial response", StopReason::Length),
        error_with_text("", "summary failed"),
        reply("must not retry"),
    ]);

    prompt(&harness, &"x".repeat(5000)).await;

    assert!(!entries_of_type(&harness, "context_edit").is_empty());
    assert!(entries_of_type(&harness, "compaction").is_empty());
    assert!(
        entries_of_type(&harness, "message")
            .iter()
            .any(|entry| entry["message"]["content"][0]["text"] == "partial response")
    );
    assert!(!projected_texts(&harness).contains(&"partial response".to_owned()));
    assert_eq!(call_count(&harness), 2);
}

#[tokio::test]
async fn dispatches_actionable_turn_end_for_synthetic_run_failures() {
    let turn_ends: Arc<Mutex<usize>> = Arc::default();
    let counter = turn_ends.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let counter = counter.clone();
            api.on_sync::<TurnEndEvent>(move |event, _ctx| {
                *counter.lock() += 1;
                assert!(matches!(
                    event.outcome,
                    pixy_core::core::extensions::AgentActivityOutcome::Error
                ));
                Ok(Some(commit(vec![custom("failure-boundary", json!(true))])))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.session.agent().update_options(|options| {
        options.hooks.prepare_request = Some(Arc::new(|_| {
            Box::pin(async {
                Err(pixy_ai::types::StreamError::new(
                    "request preparation failed",
                ))
            })
        }));
    });

    prompt(&harness, "start").await;

    assert_eq!(*turn_ends.lock(), 1);
    assert_eq!(call_count(&harness), 0);
    assert!(
        entries(&harness)
            .iter()
            .any(|entry| entry["type"] == "custom" && entry["customType"] == "failure-boundary")
    );
}
