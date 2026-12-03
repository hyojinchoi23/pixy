use std::{sync::Arc, time::Duration};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{FauxResponseStep, faux_assistant_message},
    types::AssistantMessage,
};
use pixy_core::core::{
    agent_session::{
        AgentSessionEvent, CompactionEventReason, ExtensionBindings, PromptDisposition,
        PromptOptions,
    },
    extensions::CompactionResult as ExtensionCompaction,
    extensions::{
        AgentEndEvent, AgentSettledEvent, CommandOptions, ExtensionCommandContextActions,
        InputSource, MessageContent, SendUserMessageOptions, SessionBeforeCompactEvent,
        SessionBeforeCompactResult, StreamingBehavior,
    },
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::agent_session_compaction::{now, seed_compactable_session, settings};
use crate::session_support::{
    BoxedToolFuture, Factory, Harness, HarnessOptions, create_harness, factory, message_text,
    role_of, text_result, text_tool,
};
use crate::suite_support::{
    call_count, count_events, entries, entries_of_type, failed, model_def, prompt, reply,
    user_entry,
};
use crate::summary_support::scripted_stream_fn;

fn scripted(stop_reason: &str, text: &str, error_message: Option<&str>) -> AssistantMessage {
    let mut value = json!({
        "content": if text.is_empty() { json!([]) } else { json!([{"type": "text", "text": text}]) },
        "api": "faux", "provider": "faux", "model": "faux-1",
        "usage": {
            "input": 10, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 10,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        },
        "stopReason": stop_reason, "timestamp": 1,
    });
    if let Some(error) = error_message {
        value["errorMessage"] = json!(error);
    }
    serde_json::from_value(value).unwrap()
}

fn use_script(
    harness: &Harness,
    script: Vec<AssistantMessage>,
) -> crate::summary_support::Requests {
    let mut script = script;
    let last = script.pop().expect("script");
    let (stream_fn, requests) = scripted_stream_fn(last, script);
    harness.session.agent().set_stream_fn(stream_fn);
    requests
}

fn override_settings(harness: &Harness, value: Value) {
    harness
        .session
        .settings_manager()
        .lock()
        .apply_overrides(&settings(value));
}

fn retry_events(harness: &Harness) -> (Vec<AgentSessionEvent>, usize) {
    let events = harness.events.lock();
    let scheduled = events
        .iter()
        .filter(|event| matches!(event, AgentSessionEvent::SummarizationRetryScheduled { .. }))
        .cloned()
        .collect();
    let finished = events
        .iter()
        .filter(|event| matches!(event, AgentSessionEvent::SummarizationRetryFinished))
        .count();
    (scheduled, finished)
}

async fn unconfigured_compaction_harness(retry: Value) -> Harness {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    seed_compactable_session(&harness);
    override_settings(&harness, json!({"retry": retry}));
    harness
}

#[tokio::test]
async fn retries_a_transient_terminated_summarization_error_and_compacts_successfully() {
    let harness = unconfigured_compaction_harness(
        json!({"enabled": true, "maxRetries": 3, "baseDelayMs": 0}),
    )
    .await;
    let requests = use_script(
        &harness,
        vec![
            scripted("error", "", Some("terminated")),
            scripted("error", "", Some("terminated")),
            scripted("stop", "recovered summary", None),
        ],
    );

    let result = harness.session.compact(None).await.unwrap();

    assert!(result.summary.contains("recovered summary"));
    assert_eq!(requests.len(), 3);
    let (scheduled, finished) = retry_events(&harness);
    assert_eq!(scheduled.len(), 2);
    assert_eq!(finished, 1);
    assert!(matches!(
        &scheduled[0],
        AgentSessionEvent::SummarizationRetryScheduled { attempt: 1, max_attempts: 3, error_message, .. }
            if error_message == "terminated"
    ));
    assert!(matches!(
        &scheduled[1],
        AgentSessionEvent::SummarizationRetryScheduled {
            attempt: 2,
            max_attempts: 3,
            ..
        }
    ));
}

#[tokio::test]
async fn does_not_retry_a_non_retryable_error_insufficient_quota() {
    let harness = unconfigured_compaction_harness(
        json!({"enabled": true, "maxRetries": 3, "baseDelayMs": 0}),
    )
    .await;
    let requests = use_script(
        &harness,
        vec![scripted("error", "", Some("insufficient_quota"))],
    );

    let error = harness.session.compact(None).await.unwrap_err();

    assert!(error.contains("insufficient_quota"), "{error}");
    assert_eq!(requests.len(), 1);
    assert!(retry_events(&harness).0.is_empty());
}

#[tokio::test]
async fn does_not_retry_when_retry_is_disabled() {
    let harness = unconfigured_compaction_harness(
        json!({"enabled": false, "maxRetries": 3, "baseDelayMs": 0}),
    )
    .await;
    let requests = use_script(&harness, vec![scripted("error", "", Some("terminated"))]);

    let error = harness.session.compact(None).await.unwrap_err();

    assert!(error.contains("terminated"), "{error}");
    assert_eq!(requests.len(), 1);
    assert!(retry_events(&harness).0.is_empty());
}

#[tokio::test]
async fn stops_retrying_after_max_retries_and_reports_failure() {
    let harness = unconfigured_compaction_harness(
        json!({"enabled": true, "maxRetries": 2, "baseDelayMs": 0}),
    )
    .await;
    let error_reply = || scripted("error", "", Some("terminated"));
    let requests = use_script(&harness, vec![error_reply(), error_reply(), error_reply()]);

    let error = harness.session.compact(None).await.unwrap_err();

    assert!(error.contains("terminated"), "{error}");
    assert_eq!(requests.len(), 3);
    let (scheduled, finished) = retry_events(&harness);
    assert_eq!(scheduled.len(), 2);
    assert_eq!(finished, 1);
}

#[tokio::test]
async fn aborts_an_in_flight_retry_backoff_via_abort_compaction() {
    let harness = unconfigured_compaction_harness(
        json!({"enabled": true, "maxRetries": 5, "baseDelayMs": 30_000}),
    )
    .await;
    let error_reply = || scripted("error", "", Some("terminated"));
    use_script(&harness, vec![error_reply(), error_reply(), error_reply()]);

    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    for _ in 0..400 {
        if !retry_events(&harness).0.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    harness.session.abort_compaction();

    assert!(compact.await.unwrap().is_err());
    let last_end = harness
        .events
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentSessionEvent::CompactionEnd { aborted, .. } => Some(*aborted),
            _ => None,
        });
    assert_eq!(last_end, Some(true));
}

#[tokio::test]
async fn does_not_persist_a_length_limited_summary() {
    let harness = create_harness(HarnessOptions::default()).await;
    seed_compactable_session(&harness);
    harness.set_responses(vec![crate::suite_support::stopped(
        "partial summar",
        pixy_ai::types::StopReason::Length,
    )]);

    let error = harness.session.compact(None).await.unwrap_err();

    assert!(error.contains("generation hit the token cap"), "{error}");
    assert!(entries_of_type(&harness, "compaction").is_empty());
}

#[tokio::test]
async fn rejects_an_rpc_prompt_while_manual_compaction_is_in_progress() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (hook_started, hook_release) = (started.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let (started, release) = (hook_started.clone(), hook_release.clone());
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let (started, release) = (started.clone(), release.clone());
                let first_kept = event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned);
                let tokens_before = event.preparation["tokensBefore"].as_u64().unwrap_or(0);
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: None,
                        compaction: Some(ExtensionCompaction {
                            summary: "manual compacted".into(),
                            first_kept_entry_id: first_kept,
                            tokens_before,
                            details: Some(json!({})),
                            usage: None,
                        }),
                    }))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    user_entry(&harness, "old user message");
    crate::suite_support::assistant_entry(&harness, "old assistant response");
    harness.session.refresh_context();
    harness.set_responses(vec![reply("probe response")]);

    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    started.notified().await;

    let preflight: Arc<Mutex<Option<PromptDisposition>>> = Arc::default();
    let sink = preflight.clone();
    let result = harness
        .session
        .prompt(
            "PROBE-7150",
            PromptOptions {
                source: Some(InputSource::Rpc),
                preflight_result: Some(Arc::new(move |result| *sink.lock() = Some(result))),
                ..Default::default()
            },
        )
        .await;
    release.notify_one();
    compact.await.unwrap().unwrap();

    assert!(preflight.lock().is_none());
    let error = result.unwrap_err();
    assert!(error.contains("compaction is in progress"), "{error}");
    let user_texts: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect();
    assert!(!user_texts.contains(&"PROBE-7150".to_owned()));
    assert!(
        !entries(&harness)
            .iter()
            .any(|entry| entry["type"] == "message"
                && entry["message"].to_string().contains("PROBE-7150"))
    );
    assert_eq!(count_events(&harness, "agent_start"), 0);
    assert_eq!(count_events(&harness, "agent_settled"), 0);
}

#[tokio::test]
async fn persists_the_aborted_response_before_running_the_requested_manual_compaction() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (second_started, second_release) = (started.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 1000, 1000)],
        settings: Some(settings(json!({
            "compaction": {"enabled": true, "reserveTokens": 200, "keepRecentTokens": 2}
        }))),
        tools: vec![text_tool("noop", |_args| -> BoxedToolFuture {
            Box::pin(async { Ok(text_result("done")) })
        })],
        extension_factories: vec![factory(move |api| {
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "manual summary".into(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                        details: Some(json!({})),
                        usage: None,
                    }),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        crate::agent_session_compaction::tool_reply("noop"),
        FauxResponseStep::Factory(Arc::new(move |_request| {
            let (started, release) = (second_started.clone(), second_release.clone());
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(faux_assistant_message(
                    format!("second response:{}", "x".repeat(4000)).as_str(),
                    Default::default(),
                ))
            })
        })),
    ]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt(
                "Run the tool, then continue responding.",
                PromptOptions::default(),
            )
            .await
    });
    started.notified().await;
    let session = harness.session.clone();
    let compact = tokio::spawn(async move { session.compact(None).await });
    tokio::task::yield_now().await;
    release.notify_one();
    run.await.unwrap().unwrap();
    let result = compact.await.unwrap().unwrap();

    assert_eq!(result.summary, "manual summary");
    let reasons = |wanted: &str| -> Vec<CompactionEventReason> {
        harness
            .events
            .lock()
            .iter()
            .filter_map(|event| match (wanted, event) {
                ("start", AgentSessionEvent::CompactionStart { reason }) => Some(*reason),
                ("end", AgentSessionEvent::CompactionEnd { reason, .. }) => Some(*reason),
                _ => None,
            })
            .collect()
    };
    assert_eq!(reasons("start"), [CompactionEventReason::Manual]);
    assert_eq!(reasons("end"), [CompactionEventReason::Manual]);
    let all = entries(&harness);
    let aborted = all.iter().position(|entry| {
        entry["type"] == "message"
            && entry["message"]["role"] == "assistant"
            && entry["message"]["stopReason"] == "aborted"
    });
    let compaction = all.iter().position(|entry| entry["type"] == "compaction");
    assert!(aborted.is_some());
    assert!(compaction > aborted);
    assert_eq!(entries_of_type(&harness, "compaction").len(), 1);
}

fn zero_usage_assistant(harness: &Harness) -> AssistantMessage {
    let model = harness.model();
    serde_json::from_value(json!({
        "content": [{"type": "text", "text": "response"}],
        "api": model.api, "provider": model.provider, "model": model.id,
        "usage": {
            "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        },
        "stopReason": "stop", "timestamp": now(),
    }))
    .unwrap()
}

async fn zero_usage_check(user_text: &str) -> Vec<(CompactionEventReason, bool)> {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 100, 20)],
        settings: Some(settings(
            json!({"compaction": {"enabled": true, "reserveTokens": 10}}),
        )),
        ..Default::default()
    })
    .await;
    let assistant = zero_usage_assistant(&harness);
    let messages: Vec<AgentMessage> = vec![
        serde_json::from_value(json!({
            "role": "user",
            "content": [{"type": "text", "text": user_text}],
            "timestamp": now() - 1,
        }))
        .unwrap(),
        serde_json::from_value(
            serde_json::to_value(pixy_ai::types::Message::Assistant(Arc::new(
                assistant.clone(),
            )))
            .unwrap(),
        )
        .unwrap(),
    ];
    harness.session.agent().set_messages(messages);
    let calls: Arc<Mutex<Vec<(CompactionEventReason, bool)>>> = Arc::default();
    let sink = calls.clone();
    let runner =
        move |reason: CompactionEventReason, will_retry: bool| -> BoxFuture<'static, bool> {
            sink.lock().push((reason, will_retry));
            Box::pin(async { false })
        };
    harness
        .session
        .check_compaction_with(&assistant, false, &runner)
        .await;
    calls.lock().clone()
}

#[tokio::test]
async fn uses_the_message_estimate_when_no_assistant_has_reported_usage() {
    assert_eq!(
        zero_usage_check(&"x".repeat(400)).await,
        [(CompactionEventReason::Threshold, false)]
    );
}

#[tokio::test]
async fn does_not_compact_when_the_zero_usage_message_estimate_is_below_the_threshold() {
    assert!(zero_usage_check("short").await.is_empty());
}

#[tokio::test]
async fn emits_one_agent_settled_event_after_automatic_retry_finishes() {
    let extension_events: Arc<Mutex<Vec<String>>> = Arc::default();
    let public_events: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let log = extension_events.clone();
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 3, "baseDelayMs": 1}}),
        )),
        extension_factories: vec![factory(move |api| {
            let log_end = log.clone();
            api.on_sync::<AgentEndEvent>(move |_event, _ctx| {
                log_end.lock().push("agent_end".into());
                Ok(None)
            })?;
            let log_settled = log.clone();
            api.on_sync::<AgentSettledEvent>(move |_event, ctx| {
                log_settled
                    .lock()
                    .push(format!("agent_settled:{}", ctx.is_idle()?));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let sink = public_events.clone();
    std::mem::forget(harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::AgentSettled { .. }) {
            sink.lock().push("agent_settled");
        }
    }));
    harness.set_responses(vec![failed("overloaded_error"), reply("recovered")]);

    prompt(&harness, "test").await;
    harness.session.wait_for_idle().await;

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
    let settled: Vec<bool> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AgentSettled { aborted } => Some(*aborted),
            _ => None,
        })
        .collect();
    assert_eq!(settled, [false]);
    assert_eq!(
        *extension_events.lock(),
        ["agent_end", "agent_end", "agent_settled:true"]
    );
    assert_eq!(*public_events.lock(), ["agent_settled"]);
}

#[tokio::test]
async fn settles_only_after_follow_ups_queued_by_agent_end_handlers_run() {
    let queued = Arc::new(Mutex::new(false));
    let idle_states: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (flag, idle) = (queued.clone(), idle_states.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, handle) = (flag.clone(), api.clone());
            api.on_sync::<AgentEndEvent>(move |_event, _ctx| {
                if std::mem::replace(&mut *flag.lock(), true) {
                    return Ok(None);
                }
                handle.send_user_message(
                    MessageContent::Text("status follow-up".into()),
                    SendUserMessageOptions {
                        deliver_as: Some(StreamingBehavior::FollowUp),
                        expand_prompt_templates: None,
                    },
                )?;
                Ok(None)
            })?;
            let idle = idle.clone();
            api.on_sync::<AgentSettledEvent>(move |_event, ctx| {
                idle.lock().push(ctx.is_idle()?);
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("first"), reply("second")]);

    prompt(&harness, "hello").await;
    harness.session.wait_for_idle().await;

    let users: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect();
    assert_eq!(users, ["hello", "status follow-up"]);
    assert_eq!(count_events(&harness, "agent_end"), 2);
    assert_eq!(count_events(&harness, "agent_settled"), 1);
    assert_eq!(*idle_states.lock(), [true]);
}

fn after_idle_command(started: Arc<Notify>, results: Arc<Mutex<Vec<bool>>>) -> Factory {
    factory(move |api| {
        let (started, results) = (started.clone(), results.clone());
        api.register_command(
            "after-idle",
            CommandOptions {
                description: Some("Wait for idle".into()),
                get_argument_completions: None,
                handler: Arc::new(move |(_args, ctx)| {
                    let (started, results) = (started.clone(), results.clone());
                    Box::pin(async move {
                        started.notify_one();
                        ctx.wait_for_idle().await?;
                        results.lock().push(ctx.session.is_idle()?);
                        Ok(())
                    })
                }),
            },
        )
    })
}

#[tokio::test]
async fn extension_command_wait_for_idle_waits_for_session_level_settlement() {
    let release = Arc::new(Notify::new());
    let tool_started = Arc::new(Notify::new());
    let command_started = Arc::new(Notify::new());
    let results: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (tool_release, started_signal) = (release.clone(), tool_started.clone());
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("wait", move |_args| -> BoxedToolFuture {
            let (release, started) = (tool_release.clone(), started_signal.clone());
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(text_result("released"))
            })
        })],
        extension_factories: vec![after_idle_command(command_started.clone(), results.clone())],
        ..Default::default()
    })
    .await;
    let waiting = harness.session.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            command_context_actions: Some(ExtensionCommandContextActions {
                wait_for_idle: Some(Arc::new(move |()| {
                    let session = waiting.clone();
                    Box::pin(async move { session.wait_for_idle().await })
                })),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    harness.set_responses(vec![
        crate::suite_support::tool_calls(vec![("wait", json!({}))]),
        reply("done"),
    ]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("start", PromptOptions::default()).await });
    tool_started.notified().await;
    let session = harness.session.clone();
    let command = tokio::spawn(async move {
        session
            .prompt("/after-idle", PromptOptions::default())
            .await
    });
    command_started.notified().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!command.is_finished());

    release.notify_one();
    run.await.unwrap().unwrap();
    command.await.unwrap().unwrap();

    assert_eq!(*results.lock(), [true]);
    assert_eq!(count_events(&harness, "agent_settled"), 1);
}

#[tokio::test]
async fn retries_a_transient_dns_lookup_failure() {
    let message = "The pending stream has been canceled (caused by: getaddrinfo ENOTFOUND bedrock-runtime.us-east-1.amazonaws.com)";
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 3, "baseDelayMs": 1}}),
        )),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![failed(message), reply("recovered after DNS retry")]);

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
    assert_eq!(starts, [message]);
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
}

fn seed_long_session(harness: &Harness) {
    let model = harness.model();
    harness
        .session_manager
        .lock()
        .append_message(pixy_core::core::messages::AgentMessage::new(json!({
            "role": "user",
            "content": [{"type": "text", "text": "x".repeat(500)}],
            "timestamp": 1,
        })))
        .unwrap();
    let mut assistant =
        crate::suite_support::with_timestamp(&"y".repeat(200), pixy_ai::types::StopReason::Stop, 2);
    assistant.api = model.api.clone();
    assistant.provider = model.provider.clone();
    assistant.model = model.id.clone();
    assistant.usage = crate::agent_session_compaction::usage_of(100);
    crate::agent_session_compaction::append_assistant(harness, &assistant);
    harness.session.refresh_context();
}

fn cancel_compaction_extension() -> Factory {
    factory(move |api| {
        api.on_sync::<SessionBeforeCompactEvent>(move |_event, _ctx| {
            Ok(Some(SessionBeforeCompactResult {
                cancel: Some(true),
                compaction: None,
            }))
        })?;
        Ok(())
    })
}

fn last_compaction_end(harness: &Harness) -> Option<(bool, Option<String>)> {
    harness
        .events
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentSessionEvent::CompactionEnd {
                aborted,
                error_message,
                ..
            } => Some((*aborted, error_message.clone())),
            _ => None,
        })
}

#[tokio::test]
async fn does_not_start_post_run_auto_compaction_after_abort() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 200, 50)],
        settings: Some(settings(json!({
            "compaction": {"enabled": true, "reserveTokens": 50, "keepRecentTokens": 1},
            "retry": {"enabled": false}
        }))),
        extension_factories: vec![cancel_compaction_extension()],
        ..Default::default()
    })
    .await;
    seed_long_session(&harness);
    harness.set_responses(vec![failed("Synthetic network failure")]);
    let session = harness.session.clone();
    std::mem::forget(harness.session.subscribe(move |event| {
        if let AgentSessionEvent::MessageEnd { message } = event
            && role_of(message) == "assistant"
        {
            session.abort_compaction();
            let _ = futures::FutureExt::now_or_never(session.abort());
        }
    }));

    prompt(&harness, &"z".repeat(1000)).await;
    harness.session.wait_for_idle().await;

    assert_eq!(count_events(&harness, "compaction_start"), 0);
}

struct ScriptedAuth {
    wait_for_cancel: bool,
    kind: pixy_ai::auth::types::AuthErrorKind,
    message: &'static str,
    started: Arc<Notify>,
    signal: Arc<Mutex<Option<tokio_util::sync::CancellationToken>>>,
}

impl pixy_ai::auth::types::ApiKeyAuth for ScriptedAuth {
    fn name(&self) -> &str {
        "Scripted API key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
        _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
        signal: &'a tokio_util::sync::CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
        Box::pin(async move {
            *self.signal.lock() = Some(signal.clone());
            self.started.notify_one();
            if self.wait_for_cancel {
                signal.cancelled().await;
            }
            Err(pixy_ai::auth::types::AuthError::new(
                self.kind,
                self.message,
            ))
        })
    }
}

fn install_scripted_auth(harness: &Harness, auth: ScriptedAuth) {
    let model = harness.model();
    let mut runtime = harness.session.model_runtime().lock();
    runtime.remove_runtime_api_key(&model.provider);
    runtime.unregister_provider(&model.provider);
    let mut provider = pixy_core::core::provider_composer::ModelProvider::new(
        &model.provider,
        "Scripted",
        pixy_ai::auth::types::ProviderAuth {
            api_key: Some(Arc::new(auth)),
            oauth: None,
        },
    );
    provider.models = vec![Arc::new(crate::support::model(
        crate::support::model_value(&model.provider, &model.id),
    ))];
    runtime.register_native_provider(provider).unwrap();
}

#[tokio::test]
async fn cancels_summarization_authentication() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        ..Default::default()
    })
    .await;
    seed_long_session(&harness);
    let started = Arc::new(Notify::new());
    let signal = Arc::new(Mutex::new(None));
    install_scripted_auth(
        &harness,
        ScriptedAuth {
            wait_for_cancel: true,
            kind: pixy_ai::auth::types::AuthErrorKind::Cancelled,
            message: "Operation aborted",
            started: started.clone(),
            signal: signal.clone(),
        },
    );

    let session = harness.session.clone();
    let compaction = tokio::spawn(async move {
        session
            .run_auto_compaction(CompactionEventReason::Threshold, false)
            .await
    });
    started.notified().await;
    let started_events = count_events(&harness, "compaction_start");
    let was_compacting = harness.session.is_compacting();
    harness.session.abort().await;
    compaction.await.unwrap();

    assert_eq!(started_events, 1);
    assert!(was_compacting);
    assert!(signal.lock().as_ref().unwrap().is_cancelled());
    assert_eq!(last_compaction_end(&harness).map(|end| end.0), Some(true));
}

#[tokio::test]
async fn cancels_synchronously_from_compaction_start() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        ..Default::default()
    })
    .await;
    seed_long_session(&harness);
    let session = harness.session.clone();
    std::mem::forget(harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::CompactionStart { .. }) {
            session.abort_compaction();
        }
    }));

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    assert_eq!(call_count(&harness), 0);
    assert_eq!(last_compaction_end(&harness).map(|end| end.0), Some(true));
}

async fn reports_auth_error_as_failure(
    kind: pixy_ai::auth::types::AuthErrorKind,
    message: &'static str,
) {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        ..Default::default()
    })
    .await;
    seed_long_session(&harness);
    install_scripted_auth(
        &harness,
        ScriptedAuth {
            wait_for_cancel: false,
            kind,
            message,
            started: Arc::new(Notify::new()),
            signal: Arc::default(),
        },
    );

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    let (aborted, error_message) = last_compaction_end(&harness).expect("compaction_end");
    assert!(!aborted);
    let text = error_message.expect("error message");
    assert!(text.contains(message), "{text}");
}

#[tokio::test]
async fn reports_matching_error_text_as_a_failure() {
    reports_auth_error_as_failure(
        pixy_ai::auth::types::AuthErrorKind::Auth,
        "Compaction cancelled",
    )
    .await;
}

#[tokio::test]
async fn reports_an_unrelated_cancelled_error_as_a_failure() {
    reports_auth_error_as_failure(
        pixy_ai::auth::types::AuthErrorKind::Cancelled,
        "auth failed",
    )
    .await;
}

#[tokio::test]
async fn reports_extension_cancellation_as_aborted() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![cancel_compaction_extension()],
        ..Default::default()
    })
    .await;
    seed_long_session(&harness);

    harness
        .session
        .run_auto_compaction(CompactionEventReason::Threshold, false)
        .await;

    assert_eq!(last_compaction_end(&harness).map(|end| end.0), Some(true));
}

#[tokio::test]
async fn compacts_length_stop_overflow_before_a_new_prompt_without_continuing_from_an_assistant_message()
 {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 100, 100)],
        settings: Some(settings(json!({
            "compaction": {"enabled": true, "keepRecentTokens": 1, "reserveTokens": 0}
        }))),
        extension_factories: vec![factory(move |api| {
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "pre-prompt summary".into(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                        details: Some(json!({})),
                        usage: None,
                    }),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    user_entry(&harness, "previous prompt");
    let model = harness.model();
    let mut stopped = crate::suite_support::with_timestamp(
        "length-stop assistant response",
        pixy_ai::types::StopReason::Length,
        now() - 500,
    );
    stopped.api = model.api.clone();
    stopped.provider = model.provider.clone();
    stopped.model = model.id.clone();
    stopped.usage = crate::agent_session_compaction::usage_of(100);
    crate::agent_session_compaction::append_assistant(&harness, &stopped);
    harness.session.refresh_context();
    harness.set_responses(vec![reply("answered next prompt")]);

    prompt(&harness, "next prompt").await;

    let end = harness
        .events
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentSessionEvent::CompactionEnd {
                reason,
                aborted,
                will_retry,
                ..
            } => Some((*reason, *aborted, *will_retry)),
            _ => None,
        });
    assert_eq!(end, Some((CompactionEventReason::Overflow, false, true)));
    let users: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect();
    assert!(users.contains(&"next prompt".to_owned()));
    assert_eq!(call_count(&harness), 1);
}

const COPILOT_413: &str =
    "github-copilot API error (413): {\"message\":\"failed to parse request\",\"code\":\"\"}";
const OPENCODE_GO_400: &str = "400: {\"param\":null,\"type\":\"invalid_request_error\",\"code\":\"invalid_request_error\",\"message\":\"Upstream request failed: [invalid_request_error] decoded body exceeds 50331648 bytes (request_id: gw-ede9672ddf8c-33635dd)\"}";
const OPENCODE_GO_LIMIT: usize = 50_331_648;

fn seed_image_history(harness: &Harness, image_data: &str) {
    let timestamp = now() - 10_000;
    let model = harness.model();
    let manager = &harness.session_manager;
    let append = |value: Value| {
        manager
            .lock()
            .append_message(pixy_core::core::messages::AgentMessage::new(value))
            .unwrap();
    };
    let assistant = |content: Value, stop_reason: &str| {
        json!({
            "role": "assistant", "content": content,
            "api": model.api, "provider": model.provider, "model": model.id,
            "usage": {
                "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
            },
            "stopReason": stop_reason, "timestamp": timestamp,
        })
    };
    append(json!({"role": "user", "content": "Review the old images", "timestamp": timestamp}));
    append(assistant(
        json!([{"type": "toolCall", "id": "read-images", "name": "read", "arguments": {"path": "old-images"}}]),
        "toolUse",
    ));
    append(json!({
        "role": "toolResult", "toolCallId": "read-images", "toolName": "read",
        "content": (0..140).map(|_| json!({"type": "image", "mimeType": "image/png", "data": image_data})).collect::<Vec<_>>(),
        "isError": false, "timestamp": timestamp,
    }));
    append(assistant(
        json!([{"type": "text", "text": "Finished reviewing the old images"}]),
        "stop",
    ));
    append(json!({
        "role": "user",
        "content": format!("Recent task notes: {}", "x".repeat(80_000)),
        "timestamp": timestamp,
    }));
    append(assistant(
        json!([{"type": "text", "text": "Ready to continue"}]),
        "stop",
    ));
    harness.session.refresh_context();
}

async fn recovers_from_request_size_error(provider: &str, error_message: &'static str) {
    let harness = create_harness(HarnessOptions {
        provider: Some(provider.to_owned()),
        models: vec![FauxModelDefinitionExt::model(
            &format!("faux-{provider}"),
            1_000_000,
        )],
        ..Default::default()
    })
    .await;
    seed_image_history(&harness, &"A".repeat(384 * 1024));
    harness.set_responses(vec![
        FauxResponseStep::Factory(Arc::new(move |request| {
            let bytes = serde_json::to_string(&request.context).unwrap().len();
            assert!(bytes > OPENCODE_GO_LIMIT);
            Box::pin(async move { Err(pixy_ai::types::StreamError::new(error_message)) })
        })),
        FauxResponseStep::Factory(Arc::new(|_request| {
            Box::pin(async {
                Ok(faux_assistant_message(
                    "The old images have been reviewed. Continue with the recent task.",
                    Default::default(),
                ))
            })
        })),
        FauxResponseStep::Factory(Arc::new(|request| {
            let rendered = serde_json::to_string(&request.context).unwrap();
            assert!(!rendered.contains("\"type\":\"image\""));
            Box::pin(async {
                Ok(faux_assistant_message(
                    "Continued after compaction",
                    Default::default(),
                ))
            })
        })),
    ]);

    prompt(&harness, "Continue the task using the recent notes.").await;
    harness.session.wait_for_idle().await;

    assert_eq!(call_count(&harness), 3);
    let starts: Vec<CompactionEventReason> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::CompactionStart { reason } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(starts, [CompactionEventReason::Overflow]);
    let end = harness
        .events
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentSessionEvent::CompactionEnd {
                reason,
                aborted,
                will_retry,
                ..
            } => Some((*reason, *aborted, *will_retry)),
            _ => None,
        });
    assert_eq!(end, Some((CompactionEventReason::Overflow, false, true)));
    assert_eq!(
        harness.session.get_last_assistant_text().as_deref(),
        Some("Continued after compaction")
    );
}

struct FauxModelDefinitionExt;

impl FauxModelDefinitionExt {
    fn model(id: &str, context_window: i64) -> pixy_ai::providers::faux::FauxModelDefinition {
        pixy_ai::providers::faux::FauxModelDefinition {
            id: id.to_owned(),
            context_window: Some(context_window),
            ..Default::default()
        }
    }
}

#[tokio::test]
async fn compacts_an_image_heavy_history_and_retries_after_the_real_github_copilot_error() {
    recovers_from_request_size_error("github-copilot", COPILOT_413).await;
}

#[tokio::test]
async fn compacts_an_image_heavy_history_and_retries_after_the_real_opencode_go_error() {
    recovers_from_request_size_error("opencode-go", OPENCODE_GO_400).await;
}

#[tokio::test]
async fn pre_prompt_recovery_of_a_resumed_length_stop_omits_the_truncated_call_and_its_result() {
    let harness = create_harness(HarnessOptions {
        models: vec![model_def("faux-1", 100_000, 1_000)],
        settings: Some(settings(json!({"compaction": {"enabled": true}}))),
        extension_factories: vec![factory(move |api| {
            api.on_sync::<SessionBeforeCompactEvent>(move |event, _ctx| {
                Ok(Some(SessionBeforeCompactResult {
                    cancel: None,
                    compaction: Some(ExtensionCompaction {
                        summary: "summary".into(),
                        first_kept_entry_id: event.preparation["firstKeptEntryId"]
                            .as_str()
                            .map(str::to_owned),
                        tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                        details: Some(json!({})),
                        usage: None,
                    }),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let model = harness.model();
    let now = now();
    {
        let mut manager = harness.session_manager.lock();
        manager
            .append_message(pixy_core::core::messages::AgentMessage::new(json!({
                "role": "user", "content": "check status", "timestamp": now - 1000,
            })))
            .unwrap();
        manager
            .append_message(pixy_core::core::messages::AgentMessage::new(json!({
                "role": "assistant",
                "content": [{"type": "toolCall", "id": "call_truncated", "name": "bash", "arguments": {"command": "echo"}}],
                "api": model.api, "provider": model.provider, "model": model.id,
                "usage": crate::summary_support::mock_usage(100, 16, 0, 0),
                "stopReason": "length", "timestamp": now - 500,
            })))
            .unwrap();
        manager
            .append_message(pixy_core::core::messages::AgentMessage::new(json!({
                "role": "toolResult", "toolCallId": "call_truncated", "toolName": "bash",
                "isError": true,
                "content": [{"type": "text", "text": "Not executed: output token limit reached."}],
                "timestamp": now - 400,
            })))
            .unwrap();
    }
    harness.session.refresh_context();
    let captured: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = captured.clone();
    harness.set_responses(vec![pixy_ai::providers::faux::FauxResponseStep::Factory(
        Arc::new(move |request| {
            *sink.lock() = request
                .context
                .messages
                .iter()
                .map(|message| serde_json::to_value(message).unwrap())
                .collect();
            Box::pin(async {
                Ok(pixy_ai::providers::faux::faux_assistant_message(
                    "done",
                    Default::default(),
                ))
            })
        }),
    )]);

    prompt(&harness, "continue").await;

    let messages = captured.lock();
    assert!(
        messages
            .iter()
            .all(|message| message["role"] != "toolResult")
    );
    assert!(
        !messages
            .iter()
            .any(|message| message["role"] == "assistant" && message["stopReason"] == "length")
    );
}
