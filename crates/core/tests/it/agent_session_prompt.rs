use std::{fs, sync::Arc};

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_text,
        faux_tool_call,
    },
    types::{ImageContent, Message, StopReason},
};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, PromptDisposition, PromptOptions},
    extensions::{
        BeforeAgentStartEvent, BeforeAgentStartEventResult, BeforeAgentStartTrigger,
        CommandOptions, CustomMessage, InputEvent, MessageContent, SendMessageOptions,
        SendUserMessageOptions, StreamingBehavior,
    },
};
use serde_json::json;
use tokio::sync::oneshot;

use crate::session_support::{
    HarnessOptions, create_harness, factory, llm_text, message_text, role_of, text_result,
    text_tool,
};

const TINY_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn reply(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, FauxAssistantMessageOptions::default()).into()
}

fn tool_use(calls: Vec<(&str, serde_json::Value)>) -> FauxResponseStep {
    faux_assistant_message(
        calls
            .into_iter()
            .map(|(name, args)| faux_tool_call(name, args, None))
            .collect::<Vec<_>>(),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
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

fn first_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .find(|message| matches!(message, Message::User(_)))
        .map(llm_text)
        .unwrap_or_default()
}

#[tokio::test]
async fn prompts_while_idle_and_records_a_single_text_response() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("hello")]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(harness.roles(), ["system", "user", "assistant"]);
    assert_eq!(message_text(&harness.session.messages()[1]), "hi");
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn handles_a_tool_call_turn_and_waits_for_the_follow_up_response() {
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
        tool_use(vec![("echo", json!({"text": "hello"}))]),
        reply("done"),
    ]);

    harness
        .session
        .prompt("start", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*runs.lock(), ["hello"]);
    assert_eq!(
        harness.roles(),
        ["system", "user", "assistant", "toolResult", "assistant"]
    );
}

#[tokio::test]
async fn executes_multiple_tool_calls_from_one_response_and_continues_once() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let make = |name: &'static str, delay_ms: u64| {
        let runs = runs.clone();
        text_tool(name, move |args| {
            let runs = runs.clone();
            Box::pin(async move {
                let value = args["value"].as_str().unwrap_or_default().to_owned();
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                runs.lock().push(format!("{name}:{value}"));
                Ok(text_result(format!("{name}:{value}")))
            })
        })
    };
    let harness = create_harness(HarnessOptions {
        tools: vec![make("slow", 25), make("fast", 0)],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_use(vec![
            ("slow", json!({"value": "a"})),
            ("fast", json!({"value": "b"})),
        ]),
        FauxResponseStep::Factory(Arc::new(|request| {
            Box::pin(async move {
                let count = request
                    .context
                    .messages
                    .iter()
                    .filter(|message| matches!(message, Message::ToolResult(_)))
                    .count();
                Ok(faux_assistant_message(
                    format!("tool results: {count}").as_str(),
                    FauxAssistantMessageOptions::default(),
                ))
            })
        })),
    ]);

    harness
        .session
        .prompt("run tools", PromptOptions::default())
        .await
        .unwrap();

    let mut ran = runs.lock().clone();
    ran.sort();
    assert_eq!(ran, ["fast:b", "slow:a"]);
    let roles = harness.roles();
    assert_eq!(roles.iter().filter(|role| *role == "toolResult").count(), 2);
    assert_eq!(roles.last().map(String::as_str), Some("assistant"));
    let last = harness.session.messages().last().cloned().unwrap();
    assert_eq!(message_text(&last), "tool results: 2");
}

#[tokio::test]
async fn preserves_image_attachments_in_the_provider_context() {
    let harness = create_harness(HarnessOptions::default()).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "ok")]);

    harness
        .session
        .prompt(
            "describe",
            PromptOptions {
                images: Some(vec![ImageContent {
                    data: TINY_PNG.into(),
                    mime_type: "image/png".into(),
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let requests = seen.lock();
    let user = requests[0]
        .iter()
        .find_map(|message| match message {
            Message::User(user) => Some(user.clone()),
            _ => None,
        })
        .unwrap();
    let blocks = match &user.content {
        pixy_ai::types::Content::Blocks(blocks) => blocks.clone(),
        pixy_ai::types::Content::Text(_) => Vec::new(),
    };
    assert!(
        blocks
            .iter()
            .any(|block| matches!(block, pixy_ai::types::InputContent::Image(_)))
    );
}

#[tokio::test]
async fn expands_skill_commands_before_sending_the_prompt() {
    let temp = tempfile::TempDir::new().unwrap();
    let skill_dir = temp.path().join("skills").join("test");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test\ndescription: Test skill\n---\n\n# Test Skill\n\nUse the skill body.",
    )
    .unwrap();
    let harness = create_harness(HarnessOptions {
        skill_dirs: vec![skill_dir.clone()],
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "ok")]);

    harness
        .session
        .prompt("/skill:test explain this", PromptOptions::default())
        .await
        .unwrap();

    let expanded = first_user_text(&seen.lock()[0]);
    assert!(expanded.contains("<skill name=\"test\" location=\""));
    assert!(expanded.contains("Use the skill body."));
    assert!(expanded.contains("explain this"));
}

fn write_review_template(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("review.md");
    fs::write(
        &path,
        "---\ndescription: Review template\n---\nReview this code: $1",
    )
    .unwrap();
    path
}

#[tokio::test]
async fn expands_prompt_templates_before_sending_the_prompt() {
    let temp = tempfile::TempDir::new().unwrap();
    let harness = create_harness(HarnessOptions {
        prompt_template_paths: vec![write_review_template(temp.path())],
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "ok")]);

    harness
        .session
        .prompt("/review src/index.ts", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(
        first_user_text(&seen.lock()[0]),
        "Review this code: src/index.ts"
    );
}

#[tokio::test]
async fn send_user_message_can_opt_into_prompt_template_expansion() {
    let temp = tempfile::TempDir::new().unwrap();
    let harness = create_harness(HarnessOptions {
        prompt_template_paths: vec![write_review_template(temp.path())],
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "ok")]);

    harness
        .session
        .send_user_message(
            MessageContent::Text("/review src/index.ts".into()),
            SendUserMessageOptions {
                expand_prompt_templates: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(
        first_user_text(&seen.lock()[0]),
        "Review this code: src/index.ts"
    );
}

fn command_extension(runs: Arc<Mutex<Vec<String>>>) -> crate::session_support::Factory {
    factory(move |api| {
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
    })
}

#[tokio::test]
async fn dispatches_extension_commands_without_consuming_a_provider_response() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![command_extension(runs.clone())],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("should stay queued")]);

    harness
        .session
        .prompt("/testcmd hello world", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*runs.lock(), ["hello world"]);
    assert!(harness.session.messages().is_empty());
    assert_eq!(harness.pending_responses(), 1);
}

#[tokio::test]
async fn extension_send_user_message_can_opt_into_extension_command_dispatch() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let (api_tx, api_rx) = std::sync::mpsc::channel();
    let capture = factory(move |api| {
        let _ = api_tx.send(api);
        Ok(())
    });
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![command_extension(runs.clone()), capture],
        ..Default::default()
    })
    .await;
    let api = api_rx.try_iter().last().unwrap();

    api.send_user_message(
        MessageContent::Text("/testcmd hello world".into()),
        SendUserMessageOptions {
            expand_prompt_templates: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    for _ in 0..200 {
        if !runs.lock().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    assert_eq!(*runs.lock(), ["hello world"]);
    assert!(harness.session.messages().is_empty());
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn send_user_message_while_idle_triggers_a_turn() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("response")]);

    harness
        .session
        .send_user_message(
            MessageContent::Text("from extension".into()),
            SendUserMessageOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(harness.roles(), ["system", "user", "assistant"]);
    assert_eq!(
        message_text(&harness.session.messages()[1]),
        "from extension"
    );
}

fn input_recorder(
    seen: Arc<Mutex<Vec<Option<StreamingBehavior>>>>,
) -> crate::session_support::Factory {
    factory(move |api| {
        let seen = seen.clone();
        api.on_sync::<InputEvent>(move |event, _ctx| {
            seen.lock().push(event.streaming_behavior);
            Ok(None)
        })?;
        Ok(())
    })
}

#[tokio::test]
async fn does_not_report_streaming_behavior_to_input_handlers_while_idle() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![input_recorder(seen.clone())],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("ok")]);

    harness
        .session
        .prompt(
            "idle",
            PromptOptions {
                streaming_behavior: Some(StreamingBehavior::FollowUp),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(*seen.lock(), [None]);
}

fn wait_tool(
    started: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    release: Arc<tokio::sync::Notify>,
) -> pixy_core::core::extensions::ToolDefinition {
    text_tool("wait", move |_args| {
        let started = started.clone();
        let release = release.clone();
        Box::pin(async move {
            if let Some(started) = started.lock().take() {
                let _ = started.send(());
            }
            release.notified().await;
            Ok(text_result("released"))
        })
    })
}

#[tokio::test]
async fn reports_streaming_behavior_to_input_handlers_while_streaming() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = oneshot::channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = create_harness(HarnessOptions {
        tools: vec![wait_tool(
            Arc::new(Mutex::new(Some(started_tx))),
            release.clone(),
        )],
        extension_factories: vec![input_recorder(seen.clone())],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_use(vec![("wait", json!({}))]), reply("done")]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("start", PromptOptions::default()).await });
    started_rx.await.unwrap();
    harness
        .session
        .prompt(
            "queued",
            PromptOptions {
                streaming_behavior: Some(StreamingBehavior::FollowUp),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(*seen.lock(), [None, Some(StreamingBehavior::FollowUp)]);
    release.notify_one();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn throws_when_prompted_during_streaming_without_a_streaming_behavior() {
    let (started_tx, started_rx) = oneshot::channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = create_harness(HarnessOptions {
        tools: vec![wait_tool(
            Arc::new(Mutex::new(Some(started_tx))),
            release.clone(),
        )],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_use(vec![("wait", json!({}))]), reply("done")]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move { session.prompt("start", PromptOptions::default()).await });
    started_rx.await.unwrap();

    let error = harness
        .session
        .prompt("second", PromptOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
    );
    release.notify_one();
    run.await.unwrap().unwrap();
}

fn verdict_recorder(
    verdicts: Arc<Mutex<Vec<PromptDisposition>>>,
) -> Arc<dyn Fn(PromptDisposition) + Send + Sync> {
    Arc::new(move |verdict| verdicts.lock().push(verdict))
}

fn follow_up_options(verdicts: &Arc<Mutex<Vec<PromptDisposition>>>) -> PromptOptions {
    PromptOptions {
        streaming_behavior: Some(StreamingBehavior::FollowUp),
        preflight_result: Some(verdict_recorder(verdicts.clone())),
        ..Default::default()
    }
}

fn sorted_labels(verdicts: &Arc<Mutex<Vec<PromptDisposition>>>) -> Vec<&'static str> {
    let mut labels: Vec<&'static str> = verdicts
        .lock()
        .iter()
        .map(|verdict| match verdict {
            PromptDisposition::Handled => "handled",
            PromptDisposition::Queued => "queued",
            PromptDisposition::Started => "started",
        })
        .collect();
    labels.sort_unstable();
    labels
}

#[tokio::test]
async fn queues_the_second_prompt_into_the_run_the_first_one_started() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    let starts = Arc::new(Mutex::new(0));
    let counter = starts.clone();
    let _unsubscribe = harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::AgentStart) {
            *counter.lock() += 1;
        }
    });
    let verdicts = Arc::new(Mutex::new(Vec::new()));

    let (first, second) = tokio::join!(
        harness
            .session
            .prompt("first", follow_up_options(&verdicts)),
        harness
            .session
            .prompt("second", follow_up_options(&verdicts)),
    );
    first.unwrap();
    second.unwrap();

    assert_eq!(sorted_labels(&verdicts), ["queued", "started"]);
    assert_eq!(*starts.lock(), 1);
    let texts: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| {
            let role = role_of(message);
            role == "user" || role == "assistant"
        })
        .map(message_text)
        .collect();
    assert_eq!(texts, ["first", "one", "second", "two"]);
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn queues_prompts_released_together_from_async_input_handlers() {
    let release = Arc::new(tokio::sync::Notify::new());
    let held = Arc::new(Mutex::new(0usize));
    let both_held = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let counter = held.clone();
    let signal = both_held.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let gate = gate.clone();
            let counter = counter.clone();
            let signal = signal.clone();
            api.on::<InputEvent>(move |_event, _ctx| {
                let gate = gate.clone();
                let counter = counter.clone();
                let signal = signal.clone();
                Box::pin(async move {
                    let held = {
                        let mut counter = counter.lock();
                        *counter += 1;
                        *counter
                    };
                    if held == 2 {
                        signal.notify_one();
                    }
                    gate.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    let verdicts = Arc::new(Mutex::new(Vec::new()));

    let prompts = async {
        tokio::join!(
            harness
                .session
                .prompt("first", follow_up_options(&verdicts)),
            harness
                .session
                .prompt("second", follow_up_options(&verdicts)),
        )
    };
    let releasing = async {
        both_held.notified().await;
        release.notify_waiters();
    };
    let ((first, second), ()) = tokio::join!(prompts, releasing);
    first.unwrap();
    second.unwrap();

    assert_eq!(sorted_labels(&verdicts), ["queued", "started"]);
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn rejects_the_second_prompt_without_a_streaming_behavior_and_keeps_the_first_run() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("one")]);

    let (first, second) = tokio::join!(
        harness.session.prompt("first", PromptOptions::default()),
        harness.session.prompt("second", PromptOptions::default()),
    );

    assert!(first.is_ok());
    assert_eq!(
        second.unwrap_err(),
        "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."
    );
    assert!(harness.session.is_idle());
    assert_eq!(harness.pending_responses(), 0);
}

#[tokio::test]
async fn throws_when_prompting_without_a_model() {
    let harness = create_harness(HarnessOptions {
        without_initial_model: true,
        ..Default::default()
    })
    .await;

    let error = harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap_err();

    assert!(error.starts_with("No model selected."), "{error}");
}

#[tokio::test]
async fn names_the_selected_model_when_the_unknown_provider_has_no_api_key() {
    let harness = create_harness(HarnessOptions {
        provider: Some("unknown".into()),
        without_configured_auth: true,
        ..Default::default()
    })
    .await;

    let error = harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        error.lines().next(),
        Some("No API key found for the selected model.")
    );
}

#[tokio::test]
async fn throws_when_prompting_without_configured_auth() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;

    let error = harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap_err();

    assert!(
        error.starts_with(&format!(
            "No API key found for {}.",
            harness.model().provider
        )),
        "{error}"
    );
}

fn system_prompt_of(messages: &[Message]) -> String {
    let transcript = pixy_ai::types::TranscriptContext {
        messages: messages.to_vec(),
    };
    let resolved = pixy_ai::utils::transcript::resolve_transcript(transcript, false);
    match resolved.messages.first() {
        Some(Message::System(system)) => pixy_ai::utils::get_system_message_text(system),
        _ => String::new(),
    }
}

fn prompt_recorder(
    prompts: Arc<Mutex<Vec<String>>>,
    response: FauxResponseStep,
) -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(move |request| {
        let prompts = prompts.clone();
        let response = response.clone();
        Box::pin(async move {
            prompts
                .lock()
                .push(system_prompt_of(&request.context.messages));
            match response {
                FauxResponseStep::Message(message) => Ok(*message),
                FauxResponseStep::Factory(factory) => factory(request).await,
            }
        })
    }))
}

fn custom_note(custom_type: &str, text: &str) -> CustomMessage {
    CustomMessage {
        custom_type: custom_type.into(),
        content: MessageContent::Text(text.into()),
        display: true,
        details: None,
    }
}

fn trigger_turn() -> SendMessageOptions {
    SendMessageOptions {
        trigger_turn: Some(true),
        deliver_as: None,
    }
}

#[tokio::test]
async fn a_run_started_by_a_custom_message_keeps_the_same_system_prompt() {
    let triggers = Arc::new(Mutex::new(Vec::new()));
    let recorded = triggers.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("noop", |_args| {
            Box::pin(async { Ok(text_result("ok")) })
        })],
        extension_factories: vec![factory(move |api| {
            let recorded = recorded.clone();
            api.on_sync::<BeforeAgentStartEvent>(move |event, _ctx| {
                let kind = match &event.trigger {
                    BeforeAgentStartTrigger::User { .. } => "user".to_owned(),
                    BeforeAgentStartTrigger::Custom { message } => {
                        format!(
                            "custom:{}",
                            message["customType"].as_str().unwrap_or_default()
                        )
                    }
                };
                recorded.lock().push(kind);
                event
                    .prompt
                    .options
                    .write()
                    .sections
                    .insert("extension_rules".into(), "Answer in one word.".into());
                Ok(Some(BeforeAgentStartEventResult::default()))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let prompts = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![
        prompt_recorder(prompts.clone(), reply("hi")),
        prompt_recorder(prompts.clone(), tool_use(vec![("noop", json!({}))])),
        prompt_recorder(prompts.clone(), reply("done")),
    ]);

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .send_custom_message(
            custom_note("task-done", "background task finished"),
            trigger_turn(),
        )
        .await
        .unwrap();

    let prompts = prompts.lock();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[0].contains("Answer in one word."));
    let unique: std::collections::HashSet<_> = prompts.iter().collect();
    assert_eq!(unique.len(), 1);
    assert_eq!(*triggers.lock(), ["user", "custom:task-done"]);
}

#[tokio::test]
async fn includes_a_custom_message_sent_without_trigger_turn_while_the_run_starts() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            let handle = api.clone();
            api.on_sync::<BeforeAgentStartEvent>(move |_event, _ctx| {
                handle.send_message(
                    custom_note("note", "context from handler"),
                    SendMessageOptions {
                        trigger_turn: Some(false),
                        deliver_as: None,
                    },
                )?;
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "done")]);

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();

    let requests = seen.lock();
    assert_eq!(requests.len(), 1);
    assert!(
        serde_json::to_string(&requests[0])
            .unwrap()
            .contains("context from handler")
    );
}

#[tokio::test]
async fn aborts_a_run_when_abort_is_requested_while_before_agent_start_runs() {
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (signal, gate) = (started.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let signal = signal.clone();
            let gate = gate.clone();
            api.on::<BeforeAgentStartEvent>(move |_event, _ctx| {
                let signal = signal.clone();
                let gate = gate.clone();
                Box::pin(async move {
                    signal.notify_one();
                    gate.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("should not complete")]);

    let run = harness.session.send_custom_message(
        custom_note("task-done", "background task finished"),
        trigger_turn(),
    );
    let abort = async {
        started.notified().await;
        let aborting = harness.session.abort();
        release.notify_one();
        aborting.await;
    };
    let (run, ()) = tokio::join!(run, abort);
    run.unwrap();

    let last = harness.session.messages().last().cloned().unwrap();
    let value = serde_json::to_value(&last).unwrap();
    assert_eq!(value["role"], "assistant");
    assert_eq!(value["stopReason"], "aborted");
    assert!(harness.session.is_idle());
}

#[tokio::test]
async fn queues_a_custom_message_sent_while_before_agent_start_runs_into_the_starting_run() {
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (signal, gate) = (started.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let signal = signal.clone();
            let gate = gate.clone();
            api.on::<BeforeAgentStartEvent>(move |event, _ctx| {
                let signal = signal.clone();
                let gate = gate.clone();
                let first = matches!(
                    &event.trigger,
                    BeforeAgentStartTrigger::Custom { message } if message["customType"] == "first"
                );
                Box::pin(async move {
                    if first {
                        signal.notify_one();
                        gate.notified().await;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    harness.set_responses(vec![recording(seen.clone(), "handled both")]);

    let first = harness
        .session
        .send_custom_message(custom_note("first", "task one finished"), trigger_turn());
    let rest = async {
        started.notified().await;
        assert!(!harness.session.is_idle());
        let second = harness
            .session
            .send_custom_message(custom_note("second", "task two finished"), trigger_turn())
            .await;
        release.notify_one();
        second
    };
    let (first, second) = tokio::join!(first, rest);
    first.unwrap();
    second.unwrap();

    let requests = seen.lock();
    assert_eq!(requests.len(), 1);
    let texts: Vec<String> = requests[0]
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
        .map(llm_text)
        .collect();
    assert_eq!(texts, ["task one finished", "task two finished"]);
}
