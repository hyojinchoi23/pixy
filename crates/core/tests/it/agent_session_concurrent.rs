use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_text,
        faux_tool_call,
    },
    types::StopReason,
};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, PromptOptions, QueuedInputDisposition},
    extensions::{
        InputEvent, InputSource, MessageContent, SendUserMessageOptions, StreamingBehavior,
    },
    session_manager::SessionStorage,
};
use serde_json::json;

use crate::session_support::{Harness, HarnessOptions, create_harness, factory};

fn blocking_until_abort() -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(|request| {
        Box::pin(async move {
            if let Some(signal) = request.options.stream.signal.clone() {
                signal.cancelled().await;
            }
            Ok(faux_assistant_message(
                "Aborted",
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::Aborted),
                    ..Default::default()
                },
            ))
        })
    }))
}

async fn wait_for_streaming(harness: &Harness) {
    for _ in 0..1000 {
        if harness.session.is_streaming() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("Timed out waiting for streaming");
}

async fn streaming_harness(options: HarnessOptions) -> Harness {
    let harness = create_harness(options).await;
    harness.set_responses(vec![blocking_until_abort()]);
    harness
}

#[tokio::test]
async fn throws_when_prompt_is_called_while_streaming() {
    let harness = streaming_harness(HarnessOptions::default()).await;
    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .prompt("First message", PromptOptions::default())
            .await
    });
    wait_for_streaming(&harness).await;

    assert!(harness.session.is_streaming());
    let error = harness
        .session
        .prompt("Second message", PromptOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
    );

    harness.session.abort().await;
    let _ = first.await;
}

#[tokio::test]
async fn allows_steer_while_streaming() {
    let harness = streaming_harness(HarnessOptions::default()).await;
    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .prompt("First message", PromptOptions::default())
            .await
    });
    wait_for_streaming(&harness).await;

    let result = harness.session.steer("Steering message", None, None).await;
    assert_eq!(result, Ok(QueuedInputDisposition::Queued));
    assert_eq!(harness.session.pending_message_count(), 1);

    harness.session.abort().await;
    let _ = first.await;
}

#[tokio::test]
async fn allows_follow_up_while_streaming() {
    let harness = streaming_harness(HarnessOptions::default()).await;
    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .prompt("First message", PromptOptions::default())
            .await
    });
    wait_for_streaming(&harness).await;

    let result = harness
        .session
        .follow_up("Follow-up message", None, None)
        .await;
    assert_eq!(result, Ok(QueuedInputDisposition::Queued));
    assert_eq!(harness.session.pending_message_count(), 1);

    harness.session.abort().await;
    let _ = first.await;
}

#[tokio::test]
async fn queues_extension_origin_steering_messages_while_streaming() {
    let (api_tx, api_rx) = std::sync::mpsc::channel();
    let sources = Arc::new(Mutex::new(Vec::new()));
    let recorded = sources.clone();
    let harness = streaming_harness(HarnessOptions {
        extension_factories: vec![
            factory(move |api| {
                let _ = api_tx.send(api);
                Ok(())
            }),
            factory(move |api| {
                let recorded = recorded.clone();
                api.on_sync::<InputEvent>(move |event, _ctx| {
                    recorded.lock().push(event.source);
                    Ok(None)
                })?;
                Ok(())
            }),
        ],
        ..Default::default()
    })
    .await;
    let queue_events = Arc::new(Mutex::new(Vec::new()));
    let sink = queue_events.clone();
    let _unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::QueueUpdate { steering, .. } = event {
            sink.lock().push(steering.clone());
        }
    });
    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .prompt("First message", PromptOptions::default())
            .await
    });
    wait_for_streaming(&harness).await;

    let api = api_rx.try_iter().last().unwrap();
    api.send_user_message(
        MessageContent::Text("Steer from extension".into()),
        SendUserMessageOptions {
            deliver_as: Some(StreamingBehavior::Steer),
            expand_prompt_templates: None,
        },
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(harness.session.pending_message_count(), 1);
    assert!(
        harness
            .session
            .get_steering_messages()
            .contains(&"Steer from extension".to_owned())
    );
    assert_eq!(sources.lock().last(), Some(&InputSource::Extension));
    assert!(
        queue_events
            .lock()
            .iter()
            .any(|steering| steering.contains(&"Steer from extension".to_owned()))
    );

    harness.session.abort().await;
    let _ = first.await;
}

#[tokio::test]
async fn allows_prompt_after_previous_completes() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        faux_assistant_message("Done", FauxAssistantMessageOptions::default()).into(),
        faux_assistant_message("Again", FauxAssistantMessageOptions::default()).into(),
    ]);

    harness
        .session
        .prompt("First message", PromptOptions::default())
        .await
        .unwrap();
    assert!(!harness.session.is_streaming());
    harness
        .session
        .prompt("Second message", PromptOptions::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn queues_a_custom_message_while_streaming_unless_trigger_turn_is_false() {
    use pixy_core::core::extensions::{CustomMessage, MessageContent, SendMessageOptions};
    let note = |text: &str| CustomMessage {
        custom_type: "note".into(),
        content: MessageContent::Text(text.into()),
        display: true,
        details: None,
    };
    let harness = streaming_harness(HarnessOptions::default()).await;
    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .prompt("First message", PromptOptions::default())
            .await
    });
    wait_for_streaming(&harness).await;

    harness
        .session
        .send_custom_message(
            note("deferred"),
            SendMessageOptions {
                trigger_turn: Some(false),
                deliver_as: None,
            },
        )
        .await
        .unwrap();
    assert!(!harness.session.agent().has_queued_messages());

    harness
        .session
        .send_custom_message(note("queued"), SendMessageOptions::default())
        .await
        .unwrap();
    assert!(harness.session.agent().has_queued_messages());

    harness.session.abort().await;
    let _ = first.await;
}

fn dummy_tool() -> pixy_core::core::extensions::ToolDefinition {
    crate::session_support::text_tool("dummy", |args| {
        Box::pin(async move {
            Ok(crate::session_support::text_result(format!(
                "result:{}",
                args["q"].as_str().unwrap_or_default()
            )))
        })
    })
}

fn tool_use_with(blocks: Vec<pixy_ai::providers::faux::FauxContentBlock>) -> FauxResponseStep {
    faux_assistant_message(
        blocks,
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

fn message_roles(harness: &Harness) -> Vec<String> {
    harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| {
            entry["message"]["role"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn should_wait_for_queued_agent_events_before_emitting_tool_call() {
    let snapshots: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = snapshots.clone();
    let manager_slot: Arc<
        Mutex<Option<Arc<Mutex<pixy_core::core::session_manager::SessionManager>>>>,
    > = Arc::new(Mutex::new(None));
    let manager_for_hook = manager_slot.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![dummy_tool()],
        extension_factories: vec![factory(move |api| {
            let (sink, manager) = (sink.clone(), manager_for_hook.clone());
            api.on_sync::<pixy_core::core::extensions::ToolCallEvent>(move |_event, _ctx| {
                let roles: Vec<String> = manager
                    .lock()
                    .as_ref()
                    .map(|manager| {
                        manager
                            .lock()
                            .get_entries()
                            .iter()
                            .filter(|entry| entry["type"] == "message")
                            .map(|entry| {
                                entry["message"]["role"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                sink.lock().push(roles);
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *manager_slot.lock() = Some(harness.session_manager.clone());
    harness.set_responses(vec![
        tool_use_with(vec![
            faux_tool_call("dummy", json!({"q": "x"}), None),
            faux_tool_call("dummy", json!({"q": "y"}), None),
        ]),
        faux_assistant_message("done", FauxAssistantMessageOptions::default()).into(),
    ]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();
    harness.session.agent().wait_for_idle().await;

    assert_eq!(
        *snapshots.lock(),
        [
            vec!["system", "user", "assistant"],
            vec!["system", "user", "assistant"]
        ]
    );
}

#[tokio::test]
async fn should_persist_message_end_events_in_order_with_slow_extension_handlers() {
    let harness = create_harness(HarnessOptions {
        base_tools_override: Some(indexmap::IndexMap::from([(
            "dummy".to_owned(),
            dummy_tool(),
        )])),
        extension_factories: vec![factory(|api| {
            api.on::<pixy_core::core::extensions::MessageEndEvent>(|event, _ctx| {
                let assistant = event.message["role"] == "assistant";
                Box::pin(async move {
                    if assistant {
                        tokio::time::sleep(Duration::from_millis(40)).await;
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
        tool_use_with(vec![
            faux_text("calling tool"),
            faux_tool_call("dummy", json!({"q": "x"}), None),
        ]),
        faux_assistant_message("done", FauxAssistantMessageOptions::default()).into(),
    ]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();
    harness.session.agent().wait_for_idle().await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(
        message_roles(&harness),
        ["system", "user", "assistant", "toolResult", "assistant"]
    );
}
