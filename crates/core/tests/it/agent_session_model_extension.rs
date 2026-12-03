use std::sync::Arc;

use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_agent::types::{AgentToolResult, BeforeToolCallResult, ThinkingLevel};
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxResponseStep, faux_assistant_message,
        faux_tool_call,
    },
    types::{Content, InputContent, Message, StopReason, TextContent, Usage},
};
use pixy_core::core::{
    agent_session::{CycleDirection, ExtensionBindings, ModelMutationOptions, PromptOptions},
    extensions::{
        BeforeAgentStartEvent, BeforeAgentStartEventResult, ContextEvent, ContextEventResult,
        CustomMessage, InputEvent, InputEventResult, MessageContent, ModelSelectEvent,
        SessionShutdownEvent, SessionStartEvent, ToolCallEvent, ToolResultEvent,
        ToolResultEventResult,
    },
    messages::AgentMessage as CoreMessage,
    model_config::ConfiguredModel,
    model_resolver::ScopedModel,
    session_manager::SessionStorage,
};
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::settings,
    session_support::{
        Harness, HarnessOptions, create_harness, factory, message_text, role_of, text_result,
        text_tool,
    },
};

fn models(definitions: &[(&str, &str, bool)]) -> Vec<FauxModelDefinition> {
    definitions
        .iter()
        .map(|(id, name, reasoning)| FauxModelDefinition {
            id: (*id).to_owned(),
            name: Some((*name).to_owned()),
            reasoning: Some(*reasoning),
            ..Default::default()
        })
        .collect()
}

fn reasoning_pair() -> Vec<FauxModelDefinition> {
    models(&[("faux-1", "One", true), ("faux-2", "Two", true)])
}

fn scoped(harness: &Harness, id: &str, level: Option<ThinkingLevel>) -> ScopedModel {
    ScopedModel {
        model: Arc::new(ConfiguredModel {
            model: harness.faux.get_model(Some(id)).unwrap(),
            input_limits: None,
            prompt_cache: None,
        }),
        thinking_level: level,
    }
}

fn current_model_id(harness: &Harness) -> Option<String> {
    harness.session.model().map(|model| model.id.clone())
}

fn model_changes(harness: &Harness) -> Vec<String> {
    harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "model_change")
        .map(|entry| {
            format!(
                "{}/{}",
                entry["provider"].as_str().unwrap_or_default(),
                entry["modelId"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

fn default_model(harness: &Harness) -> Option<String> {
    harness
        .session
        .settings_manager()
        .lock()
        .get_default_model()
        .map(str::to_owned)
}

fn default_provider(harness: &Harness) -> Option<String> {
    harness
        .session
        .settings_manager()
        .lock()
        .get_default_provider()
        .map(str::to_owned)
}

fn default_thinking(harness: &Harness) -> Option<ThinkingLevel> {
    harness
        .session
        .settings_manager()
        .lock()
        .get_default_thinking_level()
}

fn inspecting(inspect: impl Fn(&[Message]) -> String + Send + Sync + 'static) -> FauxResponseStep {
    let inspect = Arc::new(inspect);
    FauxResponseStep::Factory(Arc::new(move |request| {
        let inspect = inspect.clone();
        Box::pin(async move {
            let text = inspect(&request.context.messages);
            Ok(faux_assistant_message(
                text.as_str(),
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))
}

fn tool_result_text(messages: &[Message]) -> String {
    messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult(result) => Some(
                result
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        InputContent::Text(text) => Some(text.text.as_str()),
                        InputContent::Image(_) => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

fn user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .find_map(|message| match message {
            Message::User(user) => Some(match &user.content {
                Content::Text(text) => text.clone(),
                Content::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(|part| match part {
                        InputContent::Text(text) => Some(text.text.as_str()),
                        InputContent::Image(_) => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            }),
            _ => None,
        })
        .unwrap_or_default()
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

fn usage(values: [i64; 5], cost: [f64; 5]) -> Usage {
    serde_json::from_value(json!({
        "input": values[0], "output": values[1], "cacheRead": values[2], "cacheWrite": values[3],
        "totalTokens": values[4],
        "cost": {"input": cost[0], "output": cost[1], "cacheRead": cost[2], "cacheWrite": cost[3], "total": cost[4]},
    }))
    .unwrap()
}

#[tokio::test]
async fn set_model_saves_the_model_to_the_session_and_emits_model_select() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = events.clone();
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        extension_factories: vec![factory(move |api| {
            let sink = sink.clone();
            api.on_sync::<ModelSelectEvent>(move |event, _ctx| {
                sink.lock().push(format!(
                    "{}->{}:{:?}",
                    event
                        .previous_model
                        .as_ref()
                        .map_or("none", |model| model.id.as_str()),
                    event.model.id,
                    event.source
                ));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let next = harness.faux.get_model(Some("faux-2")).unwrap();

    harness.session.set_model(next.clone()).await.unwrap();

    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));
    assert_eq!(*events.lock(), ["faux-1->faux-2:Set"]);
    assert_eq!(
        model_changes(&harness),
        [format!("{}/{}", next.provider, next.id)]
    );
    assert_eq!(default_provider(&harness), None);
    assert_eq!(default_model(&harness), None);
}

#[tokio::test]
async fn only_persists_model_and_thinking_defaults_when_requested() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        ..Default::default()
    })
    .await;
    let next = harness.faux.get_model(Some("faux-2")).unwrap();

    harness.session.set_model(next.clone()).await.unwrap();
    assert_eq!(default_provider(&harness), None);
    assert_eq!(default_model(&harness), None);

    harness.session.set_thinking_level(ThinkingLevel::Low);
    assert_eq!(default_thinking(&harness), None);

    harness
        .session
        .set_model_with(next.clone(), ModelMutationOptions { persist: true })
        .await
        .unwrap();
    assert_eq!(default_provider(&harness), Some(next.provider.clone()));
    assert_eq!(default_model(&harness), Some(next.id.clone()));

    harness
        .session
        .set_thinking_level_with(ThinkingLevel::High, ModelMutationOptions { persist: true });
    assert_eq!(default_thinking(&harness), Some(ThinkingLevel::High));
}

#[tokio::test]
async fn persists_the_requested_default_thinking_level_even_when_the_current_model_clamps_it() {
    let harness = create_harness(HarnessOptions {
        models: models(&[("faux-1", "faux-1", true)]),
        ..Default::default()
    })
    .await;

    harness
        .session
        .set_thinking_level_with(ThinkingLevel::Max, ModelMutationOptions { persist: true });

    assert_eq!(harness.session.thinking_level(), ThinkingLevel::High);
    assert_eq!(default_thinking(&harness), Some(ThinkingLevel::Max));
}

#[tokio::test]
async fn cycle_model_and_cycle_thinking_level_are_session_only_by_default() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        settings: Some(settings(json!({
            "defaultProvider": "faux",
            "defaultModel": "faux-1",
            "defaultThinkingLevel": "low",
        }))),
        ..Default::default()
    })
    .await;

    harness
        .session
        .cycle_model(CycleDirection::Forward, ModelMutationOptions::default())
        .await
        .unwrap();
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));
    assert_eq!(default_model(&harness).as_deref(), Some("faux-1"));

    harness.session.set_thinking_level(ThinkingLevel::Off);
    assert_eq!(
        harness
            .session
            .cycle_thinking_level(ModelMutationOptions::default()),
        Some(ThinkingLevel::Minimal)
    );
    assert_eq!(default_thinking(&harness), Some(ThinkingLevel::Low));
}

#[tokio::test]
async fn applies_per_model_thinking_level_override_on_model_switch() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        settings: Some(settings(json!({"defaultThinkingLevel": "medium"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .settings_manager()
        .lock()
        .set_model_thinking_level("faux", "faux-2", ThinkingLevel::Low);

    harness.session.set_thinking_level(ThinkingLevel::High);
    assert_eq!(harness.session.thinking_level(), ThinkingLevel::High);

    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-2")).unwrap())
        .await
        .unwrap();
    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Low);

    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-1")).unwrap())
        .await
        .unwrap();
    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Medium);
}

#[tokio::test]
async fn falls_back_to_the_current_session_thinking_level_when_no_default_is_configured() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        ..Default::default()
    })
    .await;

    harness.session.set_thinking_level(ThinkingLevel::High);
    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-2")).unwrap())
        .await
        .unwrap();

    assert_eq!(harness.session.thinking_level(), ThinkingLevel::High);
}

#[tokio::test]
async fn per_model_override_takes_priority_over_the_global_default_during_model_switch() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        settings: Some(settings(json!({
            "defaultThinkingLevel": "high",
            "modelThinkingLevels": {"faux/faux-2": "minimal"},
        }))),
        ..Default::default()
    })
    .await;

    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-2")).unwrap())
        .await
        .unwrap();

    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Minimal);
}

#[tokio::test]
async fn cycles_through_scoped_models_and_preserves_the_scoped_thinking_preference() {
    let harness = create_harness(HarnessOptions {
        models: models(&[("faux-1", "One", true), ("faux-2", "Two", false)]),
        ..Default::default()
    })
    .await;
    harness.session.set_scoped_models(vec![
        scoped(&harness, "faux-1", Some(ThinkingLevel::High)),
        scoped(&harness, "faux-2", None),
    ]);
    harness.session.set_thinking_level(ThinkingLevel::High);

    harness
        .session
        .cycle_model(CycleDirection::Forward, ModelMutationOptions::default())
        .await
        .unwrap();
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));
    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Off);

    harness
        .session
        .cycle_model(CycleDirection::Forward, ModelMutationOptions::default())
        .await
        .unwrap();
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-1"));
    assert_eq!(harness.session.thinking_level(), ThinkingLevel::High);
}

#[tokio::test]
async fn cycles_to_the_only_scoped_model_and_to_the_first_scoped_model_from_outside_the_scope() {
    let harness = create_harness(HarnessOptions {
        models: models(&[
            ("faux-1", "One", false),
            ("faux-2", "Two", false),
            ("faux-3", "Three", false),
        ]),
        ..Default::default()
    })
    .await;
    let forward = || (CycleDirection::Forward, ModelMutationOptions::default());

    harness
        .session
        .set_scoped_models(vec![scoped(&harness, "faux-2", None)]);
    let (direction, options) = forward();
    let cycled = harness
        .session
        .cycle_model(direction, options)
        .await
        .unwrap();
    assert_eq!(cycled.unwrap().model.id, "faux-2");
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));
    let (direction, options) = forward();
    assert!(
        harness
            .session
            .cycle_model(direction, options)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));

    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-1")).unwrap())
        .await
        .unwrap();
    harness.session.set_scoped_models(vec![
        scoped(&harness, "faux-2", None),
        scoped(&harness, "faux-3", None),
    ]);
    let (direction, options) = forward();
    harness
        .session
        .cycle_model(direction, options)
        .await
        .unwrap();
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-2"));

    harness
        .session
        .set_model(harness.faux.get_model(Some("faux-1")).unwrap())
        .await
        .unwrap();
    harness
        .session
        .cycle_model(CycleDirection::Backward, ModelMutationOptions::default())
        .await
        .unwrap();
    assert_eq!(current_model_id(&harness).as_deref(), Some("faux-3"));
}

#[tokio::test]
async fn clamps_thinking_levels_to_model_capabilities_and_cycles_available_levels() {
    let harness = create_harness(HarnessOptions {
        models: models(&[("faux-1", "faux-1", false)]),
        ..Default::default()
    })
    .await;

    harness.session.set_thinking_level(ThinkingLevel::High);

    assert_eq!(harness.session.thinking_level(), ThinkingLevel::Off);
    assert_eq!(
        harness
            .session
            .cycle_thinking_level(ModelMutationOptions::default()),
        None
    );
}

#[tokio::test]
async fn cycles_xhigh_before_max_when_both_are_supported() {
    let harness = create_harness(HarnessOptions {
        models: models(&[("faux-1", "faux-1", true)]),
        ..Default::default()
    })
    .await;
    let mut model = (*harness.model()).clone();
    model.thinking_level_map = IndexMap::from([
        (ThinkingLevel::Xhigh, Some("xhigh".to_owned())),
        (ThinkingLevel::Max, Some("max".to_owned())),
    ]);
    harness.session.agent().set_model(Arc::new(model));

    assert_eq!(
        harness.session.get_available_thinking_levels(),
        [
            ThinkingLevel::Off,
            ThinkingLevel::Minimal,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Xhigh,
            ThinkingLevel::Max,
        ]
    );
    harness.session.set_thinking_level(ThinkingLevel::High);
    let cycle = || {
        harness
            .session
            .cycle_thinking_level(ModelMutationOptions::default())
    };
    assert_eq!(cycle(), Some(ThinkingLevel::Xhigh));
    assert_eq!(cycle(), Some(ThinkingLevel::Max));
    assert_eq!(cycle(), Some(ThinkingLevel::Off));
}

#[tokio::test]
async fn throws_when_set_model_is_called_without_configured_auth() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    let provider = harness.model().provider.clone();

    let error = harness
        .session
        .set_model(harness.faux.get_model(Some("faux-2")).unwrap())
        .await
        .unwrap_err();

    assert_eq!(error, format!("No API key for {provider}/faux-2"));
}

#[tokio::test]
async fn allows_extension_tool_call_handlers_to_block_tool_execution() {
    let echo = text_tool("echo", |_args| {
        Box::pin(async { Err("tool should have been blocked".to_owned()) })
    });
    let harness = create_harness(HarnessOptions {
        tools: vec![echo],
        extension_factories: vec![factory(|api| {
            api.on_sync::<ToolCallEvent>(|_event, _ctx| {
                Ok(Some(BeforeToolCallResult {
                    block: true,
                    reason: Some("Blocked by test".into()),
                    terminate: None,
                }))
            })?;
            Ok(())
        })],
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
        inspecting(tool_result_text),
    ]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    assert!(assistant_texts(&harness).contains(&"Blocked by test".to_owned()));
    assert!(harness.session.messages().iter().any(|message| {
        role_of(message) == "toolResult"
            && serde_json::to_value(message).unwrap()["isError"] == json!(true)
    }));
}

#[tokio::test]
async fn allows_extension_tool_result_handlers_to_modify_tool_results() {
    let tool_usage = usage([1, 2, 3, 4, 10], [0.1, 0.2, 0.3, 0.4, 1.0]);
    let patched_usage = usage([5, 6, 7, 8, 26], [0.5, 0.6, 0.7, 0.8, 2.6]);
    let observed = Arc::new(Mutex::new(None::<Usage>));
    let echo = {
        let tool_usage = tool_usage.clone();
        text_tool("echo", move |args| {
            let tool_usage = tool_usage.clone();
            Box::pin(async move {
                let text = args["text"].as_str().unwrap_or_default().to_owned();
                Ok(AgentToolResult {
                    usage: Some(tool_usage),
                    details: Some(json!({"text": text})),
                    ..text_result(text)
                })
            })
        })
    };
    let harness = create_harness(HarnessOptions {
        tools: vec![echo],
        extension_factories: vec![factory({
            let observed = observed.clone();
            let patched_usage = patched_usage.clone();
            move |api| {
                let observed = observed.clone();
                let patched_usage = patched_usage.clone();
                api.on_sync::<ToolResultEvent>(move |event, _ctx| {
                    *observed.lock() = event.result.usage.clone();
                    Ok(Some(ToolResultEventResult {
                        content: Some(vec![InputContent::Text(TextContent::from(
                            "patched result",
                        ))]),
                        details: Some(json!({"patched": true})),
                        usage: Some(patched_usage.clone()),
                        ..Default::default()
                    }))
                })?;
                Ok(())
            }
        })],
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
        inspecting(tool_result_text),
    ]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    assert!(assistant_texts(&harness).contains(&"patched result".to_owned()));
    let patched = harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|value| value["role"] == "toolResult" && value["details"]["patched"] == json!(true))
        .unwrap();
    assert_eq!(
        serde_json::to_value(observed.lock().clone().unwrap()).unwrap(),
        serde_json::to_value(&tool_usage).unwrap()
    );
    assert_eq!(
        patched["usage"],
        serde_json::to_value(&patched_usage).unwrap()
    );
}

fn text_blocks(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

#[tokio::test]
async fn allows_extension_context_handlers_to_modify_messages_before_the_llm_call() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            api.on_sync::<ContextEvent>(|event, _ctx| {
                let messages = event
                    .messages
                    .iter()
                    .map(|message| {
                        if message["role"] == "user" {
                            let mut value = (**message).clone();
                            value["content"] = text_blocks("rewritten");
                            CoreMessage::new(value)
                        } else {
                            message.clone()
                        }
                    })
                    .collect();
                Ok(Some(ContextEventResult {
                    messages: Some(messages),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let provider_user_text = Arc::new(Mutex::new(String::new()));
    let sink = provider_user_text.clone();
    harness.set_responses(vec![inspecting(move |messages| {
        *sink.lock() = user_text(messages);
        "done".to_owned()
    })]);

    harness
        .session
        .prompt("original", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*provider_user_text.lock(), "rewritten");
    let stored = harness
        .session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|value| value["role"] == "user")
        .unwrap();
    assert_eq!(stored["content"], text_blocks("original"));
}

#[tokio::test]
async fn allows_extension_input_handlers_to_transform_or_handle_input() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            api.on_sync::<InputEvent>(|event, _ctx| {
                if event.text == "ping" {
                    return Ok(Some(InputEventResult::Handled));
                }
                Ok(Some(InputEventResult::Transform {
                    text: format!("transformed:{}", event.text),
                    images: None,
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let provider_user_text = Arc::new(Mutex::new(String::new()));
    let sink = provider_user_text.clone();
    harness.set_responses(vec![inspecting(move |messages| {
        *sink.lock() = user_text(messages);
        "done".to_owned()
    })]);

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .prompt("ping", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*provider_user_text.lock(), "transformed:hello");
    assert_eq!(
        harness
            .session
            .messages()
            .iter()
            .filter(|message| role_of(message) == "user")
            .count(),
        1
    );
}

#[tokio::test]
async fn allows_before_agent_start_handlers_to_inject_custom_messages_and_modify_the_system_prompt()
{
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            api.on_sync::<BeforeAgentStartEvent>(|event, _ctx| {
                Ok(Some(BeforeAgentStartEventResult {
                    message: Some(CustomMessage {
                        custom_type: "before-start".into(),
                        content: MessageContent::Text("injected".into()),
                        display: true,
                        details: Some(json!({"injected": true})),
                    }),
                    system_prompt: Some(format!("{}\n\nextra instructions", event.prompt.render())),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let provider_system_prompt = Arc::new(Mutex::new(String::new()));
    let saw_injected = Arc::new(Mutex::new(false));
    let (prompt_sink, injected_sink) = (provider_system_prompt.clone(), saw_injected.clone());
    harness.set_responses(vec![inspecting(move |messages| {
        let transcript = pixy_ai::types::TranscriptContext {
            messages: messages.to_vec(),
        };
        let resolved = pixy_ai::utils::transcript::resolve_transcript(transcript, false);
        if let Some(Message::System(system)) = resolved.messages.first() {
            *prompt_sink.lock() = pixy_ai::utils::get_system_message_text(system);
        }
        *injected_sink.lock() = messages.iter().any(|message| {
            matches!(message, Message::User(_))
                && user_text(std::slice::from_ref(message)) == "injected"
        });
        "done".to_owned()
    })]);

    harness
        .session
        .prompt("hello", PromptOptions::default())
        .await
        .unwrap();

    assert!(provider_system_prompt.lock().contains("extra instructions"));
    assert!(*saw_injected.lock());
    assert!(harness.session.messages().iter().any(|message| {
        let value = serde_json::to_value(message).unwrap();
        value["role"] == "custom" && value["customType"] == "before-start"
    }));
}

#[tokio::test]
async fn bind_extensions_emits_session_start_and_reload_emits_session_shutdown_then_session_start()
{
    let lifecycle = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lifecycle.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let start = sink.clone();
            api.on_sync::<SessionStartEvent>(move |event, _ctx| {
                start.lock().push(format!("start:{:?}", event.reason));
                Ok(None)
            })?;
            let shutdown = sink.clone();
            api.on_sync::<SessionShutdownEvent>(move |event, _ctx| {
                shutdown.lock().push(format!("shutdown:{:?}", event.reason));
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;

    harness
        .session
        .bind_extensions(ExtensionBindings {
            shutdown_handler: Some(Arc::new(|| {})),
            ..Default::default()
        })
        .await;
    harness.session.reload(Default::default()).await.unwrap();

    assert_eq!(
        *lifecycle.lock(),
        ["start:Startup", "shutdown:Reload", "start:Reload"]
    );
}

fn scoped_ids(harness: &Harness) -> Vec<String> {
    harness
        .session
        .scoped_models()
        .iter()
        .map(|scoped| format!("{}/{}", scoped.model.provider, scoped.model.id))
        .collect()
}

fn enabled_models(harness: &Harness) -> Option<Vec<String>> {
    harness
        .session
        .settings_manager()
        .lock()
        .get_enabled_models()
}

#[tokio::test]
async fn adds_a_persisted_default_to_an_existing_scoped_model_list() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        settings: Some(settings(json!({"enabledModels": ["faux/faux-1"]}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .set_scoped_models(vec![scoped(&harness, "faux-1", None)]);
    let other = harness.faux.get_model(Some("faux-2")).unwrap();

    harness
        .session
        .set_model_with(other.clone(), ModelMutationOptions { persist: true })
        .await
        .unwrap();

    assert_eq!(default_provider(&harness), Some(other.provider.clone()));
    assert_eq!(default_model(&harness), Some(other.id.clone()));
    assert_eq!(scoped_ids(&harness), ["faux/faux-1", "faux/faux-2"]);
    assert_eq!(
        enabled_models(&harness),
        Some(vec!["faux/faux-1".to_owned(), "faux/faux-2".to_owned()])
    );
}

#[tokio::test]
async fn does_not_create_a_scoped_model_list_when_all_models_are_available() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        ..Default::default()
    })
    .await;

    harness
        .session
        .set_model_with(
            harness.faux.get_model(Some("faux-2")).unwrap(),
            ModelMutationOptions { persist: true },
        )
        .await
        .unwrap();

    assert!(scoped_ids(&harness).is_empty());
    assert_eq!(enabled_models(&harness), None);
}

#[tokio::test]
async fn keeps_session_only_model_changes_out_of_scope() {
    let harness = create_harness(HarnessOptions {
        models: reasoning_pair(),
        settings: Some(settings(json!({"enabledModels": ["faux/faux-1"]}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .set_scoped_models(vec![scoped(&harness, "faux-1", None)]);

    harness
        .session
        .set_model_with(
            harness.faux.get_model(Some("faux-2")).unwrap(),
            ModelMutationOptions { persist: false },
        )
        .await
        .unwrap();

    assert_eq!(scoped_ids(&harness), ["faux/faux-1"]);
    assert_eq!(
        enabled_models(&harness),
        Some(vec!["faux/faux-1".to_owned()])
    );
}
