use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{FauxResponseStep, faux_assistant_message},
    types::{Message, TranscriptContext},
    utils::{
        get_system_message_text,
        transcript::{get_current_tools, resolve_transcript},
    },
};
use pixy_core::core::{
    agent_session::{ExtensionBindings, PromptOptions},
    extensions::{
        BeforeAgentStartEvent, CompactionResult, ContextEvent, ContextEventResult,
        ContextWithSystemEvent, ExtensionError, SessionBeforeCompactEvent,
        SessionBeforeCompactResult,
    },
    messages::AgentMessage,
};
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::{reply, settings},
    session_support::{Factory, Harness, HarnessOptions, create_harness, factory, role_of},
};

fn compact_via_hook() -> Factory {
    factory(|api| {
        api.on_sync::<SessionBeforeCompactEvent>(|event, _ctx| {
            Ok(Some(SessionBeforeCompactResult {
                cancel: None,
                compaction: Some(CompactionResult {
                    summary: "extension summary".to_owned(),
                    first_kept_entry_id: event.preparation["firstKeptEntryId"]
                        .as_str()
                        .map(str::to_owned),
                    tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                    details: Some(json!({ "source": "test" })),
                    usage: None,
                }),
            }))
        })?;
        Ok(())
    })
}

struct Request {
    messages: Arc<Mutex<Option<Vec<Message>>>>,
}

impl Request {
    fn capture(harness: &Harness, text: &'static str) -> Self {
        let messages = Arc::new(Mutex::new(None));
        let sink = messages.clone();
        harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
            let sink = sink.clone();
            async move {
                *sink.lock() = Some(request.context.messages.clone());
                Ok(faux_assistant_message(text, Default::default()))
            }
            .boxed()
        }))]);
        Self { messages }
    }

    fn messages(&self) -> Vec<Message> {
        self.messages.lock().clone().expect("a provider request")
    }
}

fn tool_names(messages: &[Message]) -> Vec<String> {
    get_current_tools(messages.iter())
        .iter()
        .map(|tool| tool.name.clone())
        .collect()
}

fn current_system_prompt(messages: &[Message]) -> String {
    let resolved = resolve_transcript(
        TranscriptContext {
            messages: messages.to_vec(),
        },
        false,
    );
    match resolved.messages.first() {
        Some(Message::System(system)) => get_system_message_text(system),
        _ => String::new(),
    }
}

fn system_messages(messages: &[Message]) -> Vec<&Message> {
    messages
        .iter()
        .filter(|message| matches!(message, Message::System(_)))
        .collect()
}

fn roles(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            serde_json::to_value(message).unwrap()["role"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

async fn compact_session(harness: &Harness) {
    harness
        .session
        .settings_manager()
        .lock()
        .apply_overrides(&settings(
            json!({ "compaction": { "keepRecentTokens": 1 } }),
        ));
    harness.set_responses(vec![reply("one"), reply("two")]);
    harness
        .session
        .prompt("first", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .prompt("second", PromptOptions::default())
        .await
        .unwrap();
    harness.session.compact(None).await.unwrap();
    let head: Vec<_> = harness
        .session
        .messages()
        .iter()
        .map(role_of)
        .take(2)
        .collect();
    assert_eq!(head, ["system", "compactionSummary"]);
}

fn slice_from_compaction_summary(messages: &[AgentMessage]) -> Vec<AgentMessage> {
    let summary = messages
        .iter()
        .position(|message| message["role"] == "compactionSummary")
        .unwrap_or(messages.len().saturating_sub(1));
    messages[summary..].to_vec()
}

async fn harness_with(factories: Vec<Factory>) -> Harness {
    let harness = create_harness(HarnessOptions {
        extension_factories: factories,
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness
}

#[tokio::test]
async fn keeps_the_prompt_and_tools_when_a_handler_slices_from_the_compaction_summary() {
    let seen = Arc::new(Mutex::new(Vec::<Vec<AgentMessage>>::new()));
    let sink = seen.clone();
    let harness = harness_with(vec![
        compact_via_hook(),
        factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<ContextEvent>(move |event, _ctx| {
                sink.lock().push(event.messages.clone());
                Ok(Some(ContextEventResult {
                    messages: Some(slice_from_compaction_summary(&event.messages)),
                }))
            })?;
            Ok(())
        }),
    ])
    .await;
    compact_session(&harness).await;
    let request = Request::capture(&harness, "after compaction");

    harness
        .session
        .prompt("third", PromptOptions::default())
        .await
        .unwrap();

    let messages = request.messages();
    assert!(
        !seen
            .lock()
            .last()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "system")
    );
    assert!(matches!(messages[0], Message::System(_)));
    assert_eq!(
        tool_names(&messages),
        harness.session.get_active_tool_names()
    );
    assert_eq!(
        current_system_prompt(&messages),
        harness.session.system_prompt()
    );
    assert_eq!(system_messages(&messages).len(), 1);
}

#[tokio::test]
async fn keeps_mid_conversation_system_messages_in_place_when_a_handler_leaves_the_conversation_unchanged()
 {
    let turn = Arc::new(Mutex::new(0));
    let counter = turn.clone();
    let harness = harness_with(vec![factory(move |api| {
        let counter = counter.clone();
        api.on_sync::<BeforeAgentStartEvent>(move |event, _ctx| {
            let mut turn = counter.lock();
            *turn += 1;
            if *turn == 2 {
                event
                    .prompt
                    .options
                    .write()
                    .sections
                    .insert("plan_mode".to_owned(), "Plan only.".to_owned());
            }
            Ok(None)
        })?;
        api.on_sync::<ContextEvent>(|event, _ctx| {
            Ok(Some(ContextEventResult {
                messages: Some(event.messages.clone()),
            }))
        })?;
        Ok(())
    })])
    .await;
    harness.set_responses(vec![reply("one")]);
    harness
        .session
        .prompt("first", PromptOptions::default())
        .await
        .unwrap();
    let request = Request::capture(&harness, "two");

    harness
        .session
        .prompt("second", PromptOptions::default())
        .await
        .unwrap();

    let messages = request.messages();
    let systems = system_messages(&messages);
    assert_eq!(systems.len(), 2);
    let Message::System(second) = systems[1] else {
        unreachable!()
    };
    let sections: Vec<_> = second
        .sections
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    assert_eq!(
        sections,
        [(
            "plan_mode".to_owned(),
            Some("<plan_mode>\nPlan only.\n</plan_mode>".to_owned())
        )]
    );
}

#[tokio::test]
async fn applies_in_place_edits_to_event_messages_without_a_return_value() {
    let harness = harness_with(vec![factory(|api| {
        api.on_sync::<ContextEvent>(|event, _ctx| {
            event.messages.insert(
                0,
                AgentMessage::new(json!({
                    "role": "user",
                    "content": [{ "type": "text", "text": "injected" }],
                    "timestamp": 0,
                })),
            );
            Ok(None)
        })?;
        Ok(())
    })])
    .await;
    let request = Request::capture(&harness, "done");

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();

    let messages = request.messages();
    assert_eq!(roles(&messages), ["system", "user", "user"]);
    assert_eq!(
        tool_names(&messages),
        harness.session.get_active_tool_names()
    );
}

#[tokio::test]
async fn keeps_system_messages_a_handler_adds_after_the_replayed_head() {
    let harness = harness_with(vec![factory(|api| {
        api.on_sync::<ContextEvent>(|event, _ctx| {
            let reminder = AgentMessage::new(
                json!({ "role": "system", "content": "ephemeral reminder", "timestamp": 0 }),
            );
            let messages = std::iter::once(reminder)
                .chain(event.messages.iter().cloned())
                .collect();
            Ok(Some(ContextEventResult {
                messages: Some(messages),
            }))
        })?;
        Ok(())
    })])
    .await;
    let request = Request::capture(&harness, "done");

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();

    let messages = request.messages();
    assert_eq!(roles(&messages), ["system", "system", "user"]);
    assert_eq!(
        tool_names(&messages),
        harness.session.get_active_tool_names()
    );
    let prompt = current_system_prompt(&messages);
    assert!(prompt.contains(&harness.session.system_prompt()));
    assert!(prompt.contains("ephemeral reminder"));
}

#[tokio::test]
async fn context_with_system_runs_after_context_handlers_on_the_restored_transcript_and_sends_its_output_verbatim()
 {
    let seen = Arc::new(Mutex::new(Vec::<Vec<AgentMessage>>::new()));
    let sink = seen.clone();
    let harness = harness_with(vec![
        compact_via_hook(),
        factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<ContextWithSystemEvent>(move |event, _ctx| {
                sink.lock().push(event.messages.clone());
                let messages = event
                    .messages
                    .iter()
                    .map(|message| {
                        if message["role"] == "system" && message["toolsAdded"].is_array() {
                            let mut value: Value = (**message).clone();
                            let kept: Vec<Value> = value["toolsAdded"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .filter(|tool| tool["name"] != "bash")
                                .cloned()
                                .collect();
                            value["toolsAdded"] = Value::Array(kept);
                            AgentMessage::new(value)
                        } else {
                            message.clone()
                        }
                    })
                    .collect();
                Ok(Some(ContextEventResult {
                    messages: Some(messages),
                }))
            })?;
            api.on_sync::<ContextEvent>(|event, _ctx| {
                Ok(Some(ContextEventResult {
                    messages: Some(slice_from_compaction_summary(&event.messages)),
                }))
            })?;
            Ok(())
        }),
    ])
    .await;
    compact_session(&harness).await;
    let request = Request::capture(&harness, "after compaction");

    harness
        .session
        .prompt("third", PromptOptions::default())
        .await
        .unwrap();

    let seen = seen.lock();
    let input = seen.last().unwrap();
    assert_eq!(input[0]["role"], "system");
    assert_eq!(input[1]["role"], "compactionSummary");
    let active = harness.session.get_active_tool_names();
    assert!(active.contains(&"bash".to_owned()));
    let expected: Vec<_> = active.into_iter().filter(|name| name != "bash").collect();
    assert_eq!(tool_names(&request.messages()), expected);
}

#[tokio::test]
async fn reports_a_handler_that_drops_the_leading_system_message_but_honors_its_output() {
    let harness = harness_with(vec![factory(|api| {
        api.on_sync::<ContextWithSystemEvent>(|event, _ctx| {
            Ok(Some(ContextEventResult {
                messages: Some(
                    event
                        .messages
                        .iter()
                        .filter(|message| message["role"] != "system")
                        .cloned()
                        .collect(),
                ),
            }))
        })?;
        Ok(())
    })])
    .await;
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    harness.session.extension_runner().on_error({
        let errors = errors.clone();
        move |error: &ExtensionError| {
            errors
                .lock()
                .push(format!("{}: {}", error.event, error.error));
        }
    });
    let request = Request::capture(&harness, "done");

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(roles(&request.messages()), ["user"]);
    let errors = errors.lock();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("context_with_system: Handler removed the leading system message"),
        "{}",
        errors[0]
    );
}
