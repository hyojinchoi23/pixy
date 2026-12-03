use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_text,
        faux_thinking, faux_tool_call,
    },
    types::StopReason,
};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, PromptOptions},
    extensions::{MessageEndEvent, MessageStartEvent},
};
use serde_json::{Value, json};

use crate::agent_session_compaction::{error_reply, reply, settings};
use crate::session_support::{
    Harness, HarnessOptions, create_harness, factory, role_of, text_result, text_tool,
};

fn retry_settings(
    max_retries: u32,
    base_delay_ms: u64,
) -> pixy_core::core::settings_manager::Settings {
    settings(
        json!({"retry": {"enabled": true, "maxRetries": max_retries, "baseDelayMs": base_delay_ms}}),
    )
}

fn overloaded() -> FauxResponseStep {
    error_reply("overloaded_error")
}

fn record_retry_events(harness: &Harness) -> Arc<Mutex<Vec<String>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let unsubscribe = harness.session.subscribe(move |event| match event {
        AgentSessionEvent::AutoRetryStart { attempt, .. } => {
            sink.lock().push(format!("start:{attempt}"));
        }
        AgentSessionEvent::AutoRetryEnd { success, .. } => {
            sink.lock().push(format!("end:{success}"));
        }
        _ => {}
    });
    std::mem::forget(unsubscribe);
    events
}

fn agent_end_will_retry(harness: &Harness) -> Vec<bool> {
    harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AgentEnd { will_retry, .. } => Some(*will_retry),
            _ => None,
        })
        .collect()
}

fn retry_starts(harness: &Harness) -> usize {
    harness
        .event_names()
        .iter()
        .filter(|name| **name == "auto_retry_start")
        .count()
}

async fn prompt(harness: &Harness, text: &str) -> Result<(), String> {
    harness.session.prompt(text, PromptOptions::default()).await
}

#[tokio::test]
async fn retries_after_a_transient_error_and_succeeds() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 1)),
        ..Default::default()
    })
    .await;
    let events = record_retry_events(&harness);
    harness.set_responses(vec![overloaded(), reply("recovered")]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(*events.lock(), ["start:1", "end:true"]);
    assert_eq!(agent_end_will_retry(&harness), [true, false]);
    assert_eq!(harness.faux.state().call_count, 2);
    assert!(!harness.session.is_retrying());
}

#[tokio::test]
async fn retries_multiple_transient_failures_and_succeeds_on_the_final_attempt() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 1)),
        ..Default::default()
    })
    .await;
    let events = record_retry_events(&harness);
    harness.set_responses(vec![overloaded(), overloaded(), reply("success")]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(*events.lock(), ["start:1", "start:2", "end:true"]);
    assert_eq!(harness.faux.state().call_count, 3);
}

#[tokio::test]
async fn finalizes_retry_state_when_abort_is_requested_after_a_retry_attempt_fails() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 0)),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![overloaded(), overloaded()]);
    let errors = Arc::new(Mutex::new(0usize));
    let counter = errors.clone();
    let session = harness.session.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        let AgentSessionEvent::MessageEnd { message } = event else {
            return;
        };
        if role_of(message) != "assistant" {
            return;
        }
        let stop = serde_json::to_value(message).unwrap()["stopReason"].clone();
        if stop == "error" {
            let mut count = counter.lock();
            *count += 1;
            if *count == 2 {
                let session = session.clone();
                let mut abort = Box::pin(async move { session.abort().await });
                let waker = futures::task::noop_waker();
                let mut context = std::task::Context::from_waker(&waker);
                if abort.as_mut().poll(&mut context).is_pending() {
                    tokio::spawn(abort);
                }
            }
        }
    });

    prompt(&harness, "test").await.unwrap();
    unsubscribe();

    assert_eq!(harness.session.retry_attempt(), 0);
    assert_eq!(agent_end_will_retry(&harness).last(), Some(&false));
    let last_end = harness
        .events
        .lock()
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentSessionEvent::AutoRetryEnd {
                success,
                attempt,
                final_error,
            } => Some((*success, *attempt, final_error.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(last_end, (false, 1, Some("Retry cancelled".to_owned())));
}

#[tokio::test]
async fn exhausts_max_retries_and_emits_a_failure_event() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(2, 1)),
        ..Default::default()
    })
    .await;
    let events = record_retry_events(&harness);
    harness.set_responses(vec![overloaded(), overloaded(), overloaded()]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(*events.lock(), ["start:1", "start:2", "end:false"]);
    assert_eq!(agent_end_will_retry(&harness), [true, true, false]);
    assert_eq!(harness.faux.state().call_count, 3);
    assert!(!harness.session.is_retrying());
}

fn slow_message_end() -> crate::session_support::Factory {
    factory(|api| {
        api.on::<MessageEndEvent>(|event, _ctx| {
            let assistant = event.message["role"] == "assistant";
            Box::pin(async move {
                if assistant {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                Ok(None)
            })
        })?;
        Ok(())
    })
}

#[tokio::test]
async fn prompt_waits_for_retry_completion_even_when_assistant_message_end_handling_is_delayed() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 1)),
        extension_factories: vec![slow_message_end()],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![overloaded(), reply("recovered")]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 2);
    assert!(!harness.session.is_retrying());
}

#[tokio::test]
async fn does_not_retry_when_retry_is_disabled() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"retry": {"enabled": false}}))),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![overloaded()]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 1);
    assert_eq!(retry_starts(&harness), 0);
}

#[tokio::test]
async fn does_not_retry_non_retryable_errors() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 1)),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![error_reply("invalid_api_key")]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 1);
    assert_eq!(retry_starts(&harness), 0);
}

#[tokio::test]
async fn cancels_retry_sleep_when_abort_retry_is_called() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 100)),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![overloaded()]);
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::AutoRetryStart { .. }) {
            signal.notify_one();
        }
    });

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("test", PromptOptions::default()).await });
    started.notified().await;
    harness.session.abort_retry();
    run.await.unwrap().unwrap();
    unsubscribe();

    assert!(!harness.session.is_retrying());
    let finals: Vec<Option<String>> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::AutoRetryEnd { final_error, .. } => Some(final_error.clone()),
            _ => None,
        })
        .collect();
    assert!(finals.contains(&Some("Retry cancelled".to_owned())));
    assert_eq!(harness.faux.state().call_count, 1);
}

#[tokio::test]
async fn waits_for_the_full_loop_when_retry_recovery_produces_tool_calls() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let sink = runs.clone();
    let echo = text_tool("echo", move |args| {
        let sink = sink.clone();
        Box::pin(async move {
            let text = args["text"].as_str().unwrap_or_default().to_owned();
            sink.lock().push(text.clone());
            Ok(text_result(format!("echo:{text}")))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![echo],
        settings: Some(retry_settings(3, 1)),
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        overloaded(),
        faux_assistant_message(
            vec![faux_tool_call("echo", json!({"text": "hello"}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        reply("final answer"),
    ]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 3);
    assert_eq!(*runs.lock(), ["hello"]);
    assert!(!harness.session.is_streaming());
    harness.set_responses(vec![reply("again")]);
    prompt(&harness, "follow-up").await.unwrap();
    assert_eq!(harness.faux.state().call_count, 4);
}

#[tokio::test]
async fn emits_extension_events_before_public_event_subscribers() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (start_sink, end_sink) = (order.clone(), order.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let start_sink = start_sink.clone();
            let end_sink = end_sink.clone();
            api.on_sync::<MessageStartEvent>(move |event, _ctx| {
                start_sink.lock().push(format!(
                    "extension:message_start:{}",
                    event.message["role"].as_str().unwrap_or_default()
                ));
                Ok(None)
            })?;
            api.on_sync::<MessageEndEvent>(move |event, _ctx| {
                end_sink.lock().push(format!(
                    "extension:message_end:{}",
                    event.message["role"].as_str().unwrap_or_default()
                ));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let public = order.clone();
    let unsubscribe = harness.session.subscribe(move |event| match event {
        AgentSessionEvent::MessageStart { message } => {
            public
                .lock()
                .push(format!("public:message_start:{}", role_of(message)));
        }
        AgentSessionEvent::MessageEnd { message } => {
            public
                .lock()
                .push(format!("public:message_end:{}", role_of(message)));
        }
        _ => {}
    });
    harness.set_responses(vec![reply("done")]);

    prompt(&harness, "hi").await.unwrap();
    unsubscribe();

    assert_eq!(
        *order.lock(),
        [
            "extension:message_start:system",
            "public:message_start:system",
            "extension:message_end:system",
            "public:message_end:system",
            "extension:message_start:user",
            "public:message_start:user",
            "extension:message_end:user",
            "public:message_end:user",
            "extension:message_start:assistant",
            "public:message_start:assistant",
            "extension:message_end:assistant",
            "public:message_end:assistant",
        ]
    );
}

fn normalized_event_order(harness: &Harness) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for event in harness.events.lock().iter() {
        let label = match event {
            AgentSessionEvent::MessageStart { message } => {
                format!("message_start:{}", role_of(message))
            }
            AgentSessionEvent::MessageEnd { message } => {
                format!("message_end:{}", role_of(message))
            }
            AgentSessionEvent::ToolExecutionStart { tool_name, .. } => {
                format!("tool_execution_start:{tool_name}")
            }
            AgentSessionEvent::ToolExecutionEnd { tool_name, .. } => {
                format!("tool_execution_end:{tool_name}")
            }
            other => crate::session_support::event_name(other).to_owned(),
        };
        if label == "message_update"
            && normalized
                .last()
                .is_some_and(|last| last == "message_update")
        {
            continue;
        }
        normalized.push(label);
    }
    normalized
}

#[tokio::test]
async fn emits_the_expected_event_order_for_a_single_prompt() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("hello")]);

    prompt(&harness, "hi").await.unwrap();

    assert_eq!(
        normalized_event_order(&harness),
        [
            "agent_start",
            "turn_start",
            "message_start:system",
            "message_end:system",
            "message_start:user",
            "message_end:user",
            "message_start:assistant",
            "message_update",
            "message_end:assistant",
            "turn_end",
            "agent_end",
            "agent_settled",
        ]
    );
}

#[tokio::test]
async fn emits_the_expected_event_order_for_a_tool_call_turn() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let sink = runs.clone();
    let echo = text_tool("echo", move |args| {
        let sink = sink.clone();
        Box::pin(async move {
            let text = args["text"].as_str().unwrap_or_default().to_owned();
            sink.lock().push(text.clone());
            Ok(text_result(format!("echo:{text}")))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![echo],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("echo", json!({"text": "hello"}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        reply("done"),
    ]);

    prompt(&harness, "hi").await.unwrap();

    assert_eq!(*runs.lock(), ["hello"]);
    assert_eq!(
        normalized_event_order(&harness),
        [
            "agent_start",
            "turn_start",
            "message_start:system",
            "message_end:system",
            "message_start:user",
            "message_end:user",
            "message_start:assistant",
            "message_update",
            "message_end:assistant",
            "tool_execution_start:echo",
            "tool_execution_end:echo",
            "message_start:toolResult",
            "message_end:toolResult",
            "turn_end",
            "turn_start",
            "message_start:assistant",
            "message_update",
            "message_end:assistant",
            "turn_end",
            "agent_end",
            "agent_settled",
        ]
    );
}

#[tokio::test]
async fn emits_streaming_deltas_for_text_thinking_and_tool_calls_in_message_update_events() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        faux_assistant_message(
            vec![
                faux_thinking("plan"),
                faux_text("answer"),
                faux_tool_call("echo", json!({"text": "hello"}), None),
            ],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
    ]);

    let _ = prompt(&harness, "hi").await;

    let updates: Vec<Value> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::MessageUpdate {
                assistant_message_event,
                ..
            } => Some(serde_json::to_value(assistant_message_event).unwrap()["type"].clone()),
            _ => None,
        })
        .collect();
    for expected in ["thinking_delta", "text_delta", "toolcall_delta"] {
        assert!(updates.contains(&json!(expected)), "{expected} missing");
    }
}

#[tokio::test]
async fn emits_agent_end_for_error_responses() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![error_reply("broken")]);

    prompt(&harness, "hi").await.unwrap();

    assert_eq!(
        harness
            .event_names()
            .iter()
            .filter(|name| **name == "agent_end")
            .count(),
        1
    );
    assert_eq!(harness.event_names().last(), Some(&"agent_settled"));
}

#[tokio::test]
async fn emits_agent_end_for_aborted_runs_and_persists_the_aborted_assistant_message() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply(&"x".repeat(20_000))]);
    let updated = Arc::new(tokio::sync::Notify::new());
    let signal = updated.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::MessageUpdate { .. }) {
            signal.notify_one();
        }
    });

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("hi", PromptOptions::default()).await });
    updated.notified().await;
    harness.session.abort().await;
    run.await.unwrap().unwrap();
    unsubscribe();

    assert_eq!(
        harness
            .event_names()
            .iter()
            .filter(|name| **name == "agent_end")
            .count(),
        1
    );
    assert_eq!(harness.event_names().last(), Some(&"agent_settled"));
    let messages = harness.session.messages();
    let last = serde_json::to_value(messages.last().unwrap()).unwrap();
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["stopReason"], "aborted");
}

#[tokio::test]
async fn caps_agent_retry_delay() {
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(
            json!({"retry": {"enabled": true, "maxRetries": 5, "baseDelayMs": 1, "maxAgentDelayMs": 5}}),
        )),
        ..Default::default()
    })
    .await;
    let delays = Arc::new(Mutex::new(Vec::new()));
    let sink = delays.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::AutoRetryStart { delay_ms, .. } = event {
            sink.lock().push(*delay_ms);
        }
    });
    harness.set_responses(vec![
        overloaded(),
        overloaded(),
        overloaded(),
        overloaded(),
        reply("Success"),
    ]);

    prompt(&harness, "Test").await.unwrap();
    unsubscribe();

    assert_eq!(*delays.lock(), [1, 2, 4, 5]);
}

#[tokio::test]
async fn retries_provider_network_error_failures() {
    let harness = create_harness(HarnessOptions {
        settings: Some(retry_settings(3, 1)),
        ..Default::default()
    })
    .await;
    let events = record_retry_events(&harness);
    harness.set_responses(vec![
        error_reply("Provider finish_reason: network_error"),
        reply("Recovered after retry"),
    ]);

    prompt(&harness, "Test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 2);
    assert_eq!(*events.lock(), ["start:1", "end:true"]);
}

#[tokio::test]
async fn retries_the_turn_without_the_failed_partial_response_or_re_running_completed_tools() {
    let error_message = "Codex error: Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue.";
    let runs = Arc::new(Mutex::new(0usize));
    let counter = runs.clone();
    let record = text_tool("record", move |_args| {
        let counter = counter.clone();
        Box::pin(async move {
            *counter.lock() += 1;
            Ok(text_result("completed once"))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![record],
        settings: Some(retry_settings(2, 0)),
        ..Default::default()
    })
    .await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let unsubscribe = harness.session.subscribe(move |event| match event {
        AgentSessionEvent::AutoRetryStart {
            attempt,
            error_message,
            ..
        } => sink.lock().push(format!("start:{attempt}:{error_message}")),
        AgentSessionEvent::AutoRetryEnd {
            success, attempt, ..
        } => sink.lock().push(format!("end:{success}:{attempt}")),
        _ => {}
    });
    std::mem::forget(unsubscribe);
    let retry_saw_error = Arc::new(Mutex::new(None));
    let seen = retry_saw_error.clone();
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call(
                "record",
                json!({}),
                Some("completed_call".to_owned()),
            )],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message(
            vec![faux_thinking("unfinished thinking")],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::Error),
                error_message: Some(error_message.to_owned()),
                ..Default::default()
            },
        )
        .into(),
        FauxResponseStep::Factory(Arc::new(move |request| {
            *seen.lock() = Some(request.context.messages.iter().any(|message| {
                matches!(message, pixy_ai::types::Message::Assistant(assistant)
                    if assistant.stop_reason == StopReason::Error)
            }));
            Box::pin(async {
                Ok(faux_assistant_message(
                    "recovered",
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
    ]);

    prompt(&harness, "test").await.unwrap();

    assert_eq!(harness.faux.state().call_count, 3);
    assert_eq!(*runs.lock(), 1);
    assert_eq!(*retry_saw_error.lock(), Some(false));
    assert_eq!(
        *events.lock(),
        [format!("start:1:{error_message}"), "end:true:1".to_owned()]
    );
    let last_text = harness
        .session
        .messages()
        .iter()
        .rev()
        .find_map(|message| {
            serde_json::to_value(message)
                .ok()
                .filter(|value| value["role"] == "assistant")
        })
        .and_then(|value| value["content"][0]["text"].as_str().map(str::to_owned));
    assert_eq!(last_text.as_deref(), Some("recovered"));
}
