use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_text,
    },
    types::{Content, ImageContent, InputContent, Message},
};
use pixy_core::core::extensions::{CustomMessage, MessageDelivery};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, PromptOptions},
    extensions::{
        AgentEndEvent, CommandOptions, InputEvent, InputEventResult, InputSource, MessageContent,
        SendMessageOptions, SendUserMessageOptions, StreamingBehavior,
    },
};
use serde_json::json;
use tokio::{sync::Notify, task::JoinHandle};

use crate::agent_session_compaction::{reply, tool_reply};
use crate::session_support::{
    Factory, Harness, HarnessOptions, create_harness, factory, llm_text, message_text, role_of,
    text_result, text_tool,
};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

struct Waiting {
    harness: Harness,
    release: Arc<Notify>,
    tool_started: Arc<Notify>,
}

async fn waiting_harness(extension_factories: Vec<Factory>) -> Waiting {
    let release = Arc::new(Notify::new());
    let tool_release = release.clone();
    let wait_tool = text_tool("wait", move |_args| {
        let release = tool_release.clone();
        Box::pin(async move {
            release.notified().await;
            Ok(text_result("released"))
        })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![wait_tool],
        extension_factories,
        ..Default::default()
    })
    .await;
    let tool_started = Arc::new(Notify::new());
    let started = tool_started.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::ToolExecutionStart { tool_name, .. } = event
            && tool_name == "wait"
        {
            started.notify_one();
        }
    });
    std::mem::forget(unsubscribe);
    Waiting {
        harness,
        release,
        tool_started,
    }
}

fn spawn_prompt(harness: &Harness, text: &'static str) -> JoinHandle<Result<(), String>> {
    let session = harness.session.clone();
    tokio::spawn(async move { session.prompt(text, PromptOptions::default()).await })
}

fn user_texts(harness: &Harness) -> Vec<String> {
    harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect()
}

fn assistant_texts(harness: &Harness) -> Vec<String> {
    harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "assistant")
        .map(message_text)
        .collect()
}

fn recording(seen: Arc<Mutex<Vec<Vec<Message>>>>, text: &'static str) -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(move |request| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.lock().push(request.context.messages.clone());
            Ok(faux_assistant_message(
                faux_text(text),
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))
}

fn user_message_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
        .map(llm_text)
        .collect()
}

fn command_extension() -> Factory {
    factory(|api| {
        api.register_command(
            "testcmd",
            CommandOptions {
                description: Some("Test command".into()),
                get_argument_completions: None,
                handler: Arc::new(|_| Box::pin(async { Ok(()) })),
            },
        )
    })
}

const NOT_QUEUEABLE: &str = "Extension command \"/testcmd\" cannot be queued. Use prompt() or execute the command when not streaming.";

#[tokio::test]
async fn delivers_extension_origin_steering_messages_before_the_next_llm_call() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness.set_responses(vec![
        tool_reply("wait"),
        FauxResponseStep::Factory(Arc::new(|request| {
            Box::pin(async move {
                let saw_steer = request.context.messages.iter().any(|message| {
                    matches!(message, Message::User(_)) && llm_text(message) == "steer now"
                });
                Ok(faux_assistant_message(
                    if saw_steer {
                        "saw steer"
                    } else {
                        "missing steer"
                    },
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    tokio::task::yield_now().await;
    harness
        .session
        .send_user_message(
            MessageContent::Text("steer now".into()),
            SendUserMessageOptions {
                deliver_as: Some(StreamingBehavior::Steer),
                expand_prompt_templates: None,
            },
        )
        .await
        .unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(user_texts(harness), ["start", "steer now"]);
    assert!(assistant_texts(harness).contains(&"saw steer".to_owned()));
}

#[tokio::test]
async fn delivers_follow_up_messages_only_after_the_current_run_finishes() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![
        tool_reply("wait"),
        recording(seen.clone(), "follow-up response"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness
        .session
        .follow_up("after current run", None, None)
        .await
        .unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(user_texts(harness), ["start", "after current run"]);
    let assistants_before: Vec<String> = seen.lock()[0]
        .iter()
        .filter(|message| matches!(message, Message::Assistant(_)))
        .map(llm_text)
        .collect();
    assert!(assistants_before.contains(&String::new()));
    assert!(assistant_texts(harness).contains(&"follow-up response".to_owned()));
}

#[tokio::test]
async fn runs_direct_steering_and_follow_up_messages_through_input_handlers() {
    type Seen = (String, InputSource, Option<StreamingBehavior>);
    let events: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let waiting = waiting_harness(vec![factory(move |api| {
        let sink = sink.clone();
        api.on_sync::<InputEvent>(move |event, _ctx| {
            sink.lock()
                .push((event.text.clone(), event.source, event.streaming_behavior));
            if event.text.starts_with("handle") {
                return Ok(Some(InputEventResult::Handled));
            }
            Ok(Some(InputEventResult::Transform {
                text: format!("transformed: {}", event.text),
                images: None,
            }))
        })?;
        Ok(())
    })])
    .await;
    let harness = &waiting.harness;
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("steered"),
        reply("followed up"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    events.lock().clear();
    let rpc = Some(InputSource::Rpc);
    harness.session.steer("steer me", None, rpc).await.unwrap();
    harness
        .session
        .steer("handle steer", None, rpc)
        .await
        .unwrap();
    harness
        .session
        .follow_up("follow me", None, rpc)
        .await
        .unwrap();
    harness
        .session
        .follow_up("handle follow", None, rpc)
        .await
        .unwrap();

    assert_eq!(
        *events.lock(),
        [
            (
                "steer me".to_owned(),
                InputSource::Rpc,
                Some(StreamingBehavior::Steer)
            ),
            (
                "handle steer".to_owned(),
                InputSource::Rpc,
                Some(StreamingBehavior::Steer)
            ),
            (
                "follow me".to_owned(),
                InputSource::Rpc,
                Some(StreamingBehavior::FollowUp)
            ),
            (
                "handle follow".to_owned(),
                InputSource::Rpc,
                Some(StreamingBehavior::FollowUp)
            ),
        ]
    );
    assert_eq!(
        harness.session.get_steering_messages(),
        ["transformed: steer me"]
    );
    assert_eq!(
        harness.session.get_follow_up_messages(),
        ["transformed: follow me"]
    );
    waiting.release.notify_one();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn delivers_multiple_steering_messages_in_order_in_one_at_a_time_mode() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("handled steer 1"),
        reply("handled steer 2"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness.session.steer("steer 1", None, None).await.unwrap();
    harness.session.steer("steer 2", None, None).await.unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(user_texts(harness), ["start", "steer 1", "steer 2"]);
    assert_eq!(
        assistant_texts(harness),
        ["", "handled steer 1", "handled steer 2"]
    );
}

#[tokio::test]
async fn delivers_multiple_follow_up_messages_in_order_in_one_at_a_time_mode() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("original turn complete"),
        reply("handled follow-up 1"),
        reply("handled follow-up 2"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness
        .session
        .follow_up("follow-up 1", None, None)
        .await
        .unwrap();
    harness
        .session
        .follow_up("follow-up 2", None, None)
        .await
        .unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(user_texts(harness), ["start", "follow-up 1", "follow-up 2"]);
    assert_eq!(
        assistant_texts(harness),
        [
            "",
            "original turn complete",
            "handled follow-up 1",
            "handled follow-up 2"
        ]
    );
}

#[tokio::test]
async fn delivers_all_steering_messages_in_one_batch_in_all_mode() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness
        .session
        .set_steering_mode(pixy_agent::types::QueueMode::All);
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![
        tool_reply("wait"),
        recording(seen.clone(), "batched steer response"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness.session.steer("steer 1", None, None).await.unwrap();
    harness.session.steer("steer 2", None, None).await.unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(
        user_message_texts(&seen.lock()[0]),
        ["start", "steer 1", "steer 2"]
    );
    assert_eq!(assistant_texts(harness), ["", "batched steer response"]);
}

#[tokio::test]
async fn delivers_all_follow_up_messages_in_one_batch_in_all_mode() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness
        .session
        .set_follow_up_mode(pixy_agent::types::QueueMode::All);
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![
        tool_reply("wait"),
        reply("original turn complete"),
        recording(seen.clone(), "batched follow-up response"),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness
        .session
        .follow_up("follow-up 1", None, None)
        .await
        .unwrap();
    harness
        .session
        .follow_up("follow-up 2", None, None)
        .await
        .unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert_eq!(
        user_message_texts(&seen.lock()[0]),
        ["start", "follow-up 1", "follow-up 2"]
    );
    assert_eq!(
        assistant_texts(harness),
        ["", "original turn complete", "batched follow-up response"]
    );
}

fn custom(text: &str) -> CustomMessage {
    CustomMessage {
        custom_type: "queue-test".into(),
        content: MessageContent::Text(text.into()),
        display: true,
        details: Some(json!({"value": 1})),
    }
}

fn saw_user_text(messages: &[Message], text: &str) -> bool {
    messages.iter().any(|message| match message {
        Message::User(user) => match &user.content {
            Content::Blocks(blocks) => blocks
                .iter()
                .any(|block| matches!(block, InputContent::Text(part) if part.text == text)),
            Content::Text(_) => false,
        },
        _ => false,
    })
}

async fn custom_message_queue_case(
    delivery: MessageDelivery,
    text: &'static str,
    responses: Vec<FauxResponseStep>,
) {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    let saw = Arc::new(Mutex::new(false));
    let sink = saw.clone();
    let mut steps = vec![tool_reply("wait")];
    steps.extend(responses);
    steps.push(FauxResponseStep::Factory(Arc::new(move |request| {
        let sink = sink.clone();
        Box::pin(async move {
            *sink.lock() = saw_user_text(&request.context.messages, text);
            Ok(faux_assistant_message(
                "done",
                FauxAssistantMessageOptions::default(),
            ))
        })
    })));
    harness.set_responses(steps);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness
        .session
        .send_custom_message(
            custom(text),
            SendMessageOptions {
                deliver_as: Some(delivery),
                trigger_turn: None,
            },
        )
        .await
        .unwrap();
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert!(*saw.lock());
    assert!(harness.session.messages().iter().any(|message| {
        role_of(message) == "custom"
            && serde_json::to_value(message).unwrap()["customType"] == "queue-test"
    }));
}

#[tokio::test]
async fn queues_custom_messages_with_deliver_as_steer_while_streaming() {
    custom_message_queue_case(MessageDelivery::Steer, "steer custom", Vec::new()).await;
}

#[tokio::test]
async fn queues_custom_messages_with_deliver_as_follow_up_while_streaming() {
    custom_message_queue_case(
        MessageDelivery::FollowUp,
        "follow-up custom",
        vec![reply("original turn complete")],
    )
    .await;
}

#[tokio::test]
async fn injects_next_turn_custom_messages_into_the_next_prompt() {
    let harness = create_harness(HarnessOptions::default()).await;
    let saw = Arc::new(Mutex::new(false));
    let sink = saw.clone();

    harness
        .session
        .send_custom_message(
            CustomMessage {
                custom_type: "next-turn".into(),
                content: MessageContent::Text("carry this".into()),
                display: true,
                details: Some(json!({})),
            },
            SendMessageOptions {
                deliver_as: Some(MessageDelivery::NextTurn),
                trigger_turn: None,
            },
        )
        .await
        .unwrap();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let sink = sink.clone();
        Box::pin(async move {
            *sink.lock() = saw_user_text(&request.context.messages, "carry this");
            Ok(faux_assistant_message(
                "done",
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    harness
        .session
        .prompt("normal prompt", PromptOptions::default())
        .await
        .unwrap();

    assert!(*saw.lock());
    assert_eq!(harness.roles(), ["system", "user", "custom", "assistant"]);
}

#[tokio::test]
async fn updates_pending_message_count_and_removes_queued_text_before_message_start_is_emitted() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    harness.set_responses(vec![tool_reply("wait"), reply("done")]);
    let counts = Arc::new(Mutex::new(Vec::new()));
    let sink = counts.clone();
    let session = harness.session.clone();
    let unsubscribe = harness.session.subscribe(move |event| {
        if let AgentSessionEvent::MessageStart { message } = event
            && role_of(message) == "user"
            && message_text(message) == "queued"
        {
            sink.lock().push(session.pending_message_count());
        }
    });
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness.session.steer("queued", None, None).await.unwrap();
    assert_eq!(harness.session.pending_message_count(), 1);
    waiting.release.notify_one();
    run.await.unwrap().unwrap();
    unsubscribe();

    assert_eq!(*counts.lock(), [0]);
    assert_eq!(harness.session.pending_message_count(), 0);
}

#[tokio::test]
async fn removes_an_image_only_steering_message_after_delivery() {
    let waiting = waiting_harness(Vec::new()).await;
    let harness = &waiting.harness;
    let saw_image = Arc::new(Mutex::new(false));
    let sink = saw_image.clone();
    harness.set_responses(vec![
        tool_reply("wait"),
        FauxResponseStep::Factory(Arc::new(move |request| {
            let sink = sink.clone();
            Box::pin(async move {
                let user = request
                    .context
                    .messages
                    .iter()
                    .rev()
                    .find(|message| matches!(message, Message::User(_)))
                    .cloned();
                *sink.lock() = match user {
                    Some(Message::User(user)) => match &user.content {
                        Content::Blocks(blocks) => blocks
                            .iter()
                            .any(|block| matches!(block, InputContent::Image(_))),
                        Content::Text(_) => false,
                    },
                    _ => false,
                };
                Ok(faux_assistant_message(
                    "done",
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
    ]);
    let run = spawn_prompt(harness, "start");

    waiting.tool_started.notified().await;
    harness
        .session
        .steer(
            "",
            Some(vec![ImageContent {
                data: TINY_PNG_BASE64.to_owned(),
                mime_type: "image/png".to_owned(),
            }]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(harness.session.pending_message_count(), 1);
    waiting.release.notify_one();
    run.await.unwrap().unwrap();

    assert!(*saw_image.lock());
    assert!(!harness.session.agent().has_queued_messages());
    assert_eq!(harness.session.pending_message_count(), 0);
}

#[tokio::test]
async fn throws_when_queueing_an_extension_command_with_steer() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![command_extension()],
        ..Default::default()
    })
    .await;

    let error = harness
        .session
        .steer("/testcmd queued", None, None)
        .await
        .unwrap_err();

    assert_eq!(error, NOT_QUEUEABLE);
}

#[tokio::test]
async fn throws_when_queueing_an_extension_command_with_follow_up() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![command_extension()],
        ..Default::default()
    })
    .await;

    let error = harness
        .session
        .follow_up("/testcmd queued", None, None)
        .await
        .unwrap_err();

    assert_eq!(error, NOT_QUEUEABLE);
}

#[tokio::test]
async fn delivers_follow_ups_queued_during_agent_end() {
    let sent = Arc::new(Mutex::new(false));
    let flag = sent.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (flag, api_handle) = (flag.clone(), api.clone());
            api.on_sync::<AgentEndEvent>(move |_event, _ctx| {
                let mut sent = flag.lock();
                if *sent {
                    return Ok(None);
                }
                *sent = true;
                api_handle.send_user_message(
                    MessageContent::Text("conflict report".into()),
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
    harness.set_responses(vec![reply("reply"), reply("follow-up reply")]);

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();
    harness.session.agent().wait_for_idle().await;

    assert_eq!(user_texts(&harness), ["hello", "conflict report"]);
}
