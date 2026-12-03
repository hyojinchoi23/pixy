use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{Message, StopReason, Tool, TranscriptContext},
    utils::{
        get_system_message_text,
        transcript::{get_current_tools, resolve_transcript},
    },
};
use pixy_core::core::{
    agent_session::{ExtensionBindings, PromptOptions},
    extensions::{
        BeforeAgentStartEvent, BeforeAgentStartEventResult, ExtensionAPI, ToolDefinition,
    },
};
use serde_json::json;

use crate::session_support::{Factory, HarnessOptions, create_harness, factory, text_result};

fn declaration(name: &str, description: &str) -> Tool {
    Tool {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters: json!({ "type": "object", "properties": {} }),
        constrained_sampling: None,
    }
}

fn register_switch_tools(api: &ExtensionAPI) -> Result<(), String> {
    let switcher = api.clone();
    let mut switch = ToolDefinition::new(
        declaration("switch_tools", "Switch the active extension tool set"),
        "Switch Tools",
        Arc::new(move |_| {
            let switcher = switcher.clone();
            async move {
                switcher.set_active_tools(vec!["after_switch".to_owned()])?;
                Ok(text_result("switched"))
            }
            .boxed()
        }),
    );
    switch.options.prompt_snippet = Some("Switch to the next extension tool".to_owned());
    api.register_tool(switch)?;
    let mut after = ToolDefinition::new(
        declaration(
            "after_switch",
            "Tool that should be available after switching",
        ),
        "After Switch",
        Arc::new(|_| async { Ok(text_result("after")) }.boxed()),
    );
    after.options.prompt_snippet = Some("Run after the active tool set changes".to_owned());
    api.register_tool(after)
}

fn provider_tool_names(messages: &[Message]) -> Vec<String> {
    let mut names: Vec<String> = get_current_tools(messages.iter())
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    names.sort();
    names
}

fn provider_system_prompt(messages: &[Message]) -> String {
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

#[derive(Clone, Debug)]
struct Request {
    tools: Vec<String>,
    provider_prompt: String,
    session_prompt: String,
}

async fn run(extension: Factory) -> (Vec<Request>, Vec<String>) {
    let harness = Arc::new(
        create_harness(HarnessOptions {
            extension_factories: vec![extension],
            ..Default::default()
        })
        .await,
    );
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness
        .session
        .set_active_tools_by_name(&["switch_tools".to_owned()]);
    assert_eq!(harness.session.get_active_tool_names(), ["switch_tools"]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let step = |switch: bool| {
        let (seen, harness) = (seen.clone(), harness.clone());
        FauxResponseStep::Factory(Arc::new(move |request| {
            let (seen, harness) = (seen.clone(), harness.clone());
            async move {
                seen.lock().push(Request {
                    tools: provider_tool_names(&request.context.messages),
                    provider_prompt: provider_system_prompt(&request.context.messages),
                    session_prompt: harness.session.system_prompt(),
                });
                Ok(if switch {
                    faux_assistant_message(
                        vec![faux_tool_call("switch_tools", json!({}), None)],
                        FauxAssistantMessageOptions {
                            stop_reason: Some(StopReason::ToolUse),
                            ..Default::default()
                        },
                    )
                } else {
                    faux_assistant_message("done", Default::default())
                })
            }
            .boxed()
        }))
    };
    harness.set_responses(vec![step(true), step(false)]);
    harness
        .session
        .prompt("start", PromptOptions::default())
        .await
        .unwrap();
    let active = harness.session.get_active_tool_names();
    let observed = seen.lock().clone();
    (observed, active)
}

#[tokio::test]
async fn applies_set_active_tools_before_the_next_provider_request_in_the_same_run() {
    let (seen, active) = run(factory(|api| register_switch_tools(&api))).await;
    assert_eq!(active, ["after_switch"]);
    let names: Vec<_> = seen.iter().map(|request| request.tools.clone()).collect();
    assert_eq!(
        names,
        [
            vec!["switch_tools".to_owned()],
            vec!["after_switch".to_owned()]
        ]
    );
}

#[tokio::test]
async fn reports_the_refreshed_system_prompt_during_the_run() {
    let (seen, _) = run(factory(|api| register_switch_tools(&api))).await;
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0].provider_prompt, seen[1].provider_prompt);
    let provider: Vec<_> = seen
        .iter()
        .map(|request| &request.provider_prompt)
        .collect();
    let session: Vec<_> = seen.iter().map(|request| &request.session_prompt).collect();
    assert_eq!(session, provider);
}

#[tokio::test]
async fn preserves_before_agent_start_system_prompt_overrides_when_tools_change_mid_run() {
    let (seen, _) = run(factory(|api| {
        api.on_sync::<BeforeAgentStartEvent>(|event, _ctx| {
            Ok(Some(BeforeAgentStartEventResult {
                system_prompt: Some(format!(
                    "{}\n\nkeep this run override",
                    event.prompt.render()
                )),
                ..Default::default()
            }))
        })?;
        register_switch_tools(&api)
    }))
    .await;
    let names: Vec<_> = seen.iter().map(|request| request.tools.clone()).collect();
    assert_eq!(
        names,
        [
            vec!["switch_tools".to_owned()],
            vec!["after_switch".to_owned()]
        ]
    );
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert!(
            request.provider_prompt.contains("keep this run override"),
            "{}",
            request.provider_prompt
        );
    }
}
