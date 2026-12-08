use std::sync::Arc;

use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{Message, StopReason, Tool},
    utils::transcript::get_current_tools,
};
use pixy_core::core::{
    agent_session::{ExtensionBindings, PromptOptions},
    extensions::{
        ExecuteToolOptions, ExtensionToolContext, ToolCallEvent, ToolDefinition, ToolExposure,
        ToolLoadoutChanges,
    },
};
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::settings,
    session_support::{HarnessOptions, create_harness, factory, text_result, text_tool},
};

fn declaration(name: &str, description: &str) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        parameters: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
        constrained_sampling: None,
    }
}

fn result_text(outcome: &pixy_agent::types::AgentToolCallOutcome) -> String {
    match outcome
        .result
        .content
        .as_ref()
        .and_then(|content| content.first())
    {
        Some(pixy_ai::types::InputContent::Text(text)) => text.text.clone(),
        _ => String::new(),
    }
}

pub(crate) fn orchestrator() -> crate::session_support::Factory {
    factory(|api| {
        let mut echo = text_tool("echo", |args| {
            Box::pin(async move {
                Ok(text_result(format!(
                    "echo: {}",
                    args["text"].as_str().unwrap_or_default()
                )))
            })
        });
        echo.declaration = Arc::new(declaration("echo", "Echo text."));
        api.register_tool(echo)?;

        let mut helper = text_tool("helper", |_args| {
            Box::pin(async { Ok(text_result("helped")) })
        });
        helper.options.exposure = ToolExposure::Codemode;
        api.register_tool(helper)?;

        let mut run_tools = ToolDefinition::new(
            declaration("run_tools", "Runs tools."),
            "run_tools",
            Arc::new(|(_execution, ctx): (ToolExecution, ExtensionToolContext)| {
                Box::pin(async move {
                    let helper = ctx
                        .execute_tool("helper", json!({}), ExecuteToolOptions::default())
                        .await?;
                    let echo = ctx
                        .execute_tool("echo", json!({"text": "hi"}), ExecuteToolOptions::default())
                        .await?;
                    let own = ctx
                        .execute_tool("run_tools", json!({}), ExecuteToolOptions::default())
                        .await?;
                    let text = [helper, echo, own]
                        .iter()
                        .map(result_text)
                        .collect::<Vec<_>>()
                        .join(" | ");
                    Ok(text_result(text))
                })
            }),
        );
        run_tools.options.exposure = ToolExposure::ModelOnly;
        run_tools.options.prepare_loadout = Some(Arc::new(|loadout| {
            let callable: Vec<&str> = loadout.callable.iter().map(|tool| tool.name()).collect();
            let mut changes = ToolLoadoutChanges::default();
            changes.descriptions.insert(
                "run_tools".into(),
                format!("Runs tools: {}", callable.join(", ")),
            );
            changes.descriptions.insert(
                "echo".into(),
                "Echo text (also callable from run_tools).".into(),
            );
            changes.hidden_declarations = vec!["echo".into()];
            Some(changes)
        }));
        api.register_tool(run_tools)?;
        Ok(())
    })
}

#[tokio::test]
async fn sends_default_builtin_tools_to_the_model_in_order() {
    let harness = create_harness(HarnessOptions {
        uses_default_tools: true,
        ..Default::default()
    })
    .await;
    let request_tools = Arc::new(Mutex::new(Vec::new()));
    let sink = request_tools.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let sink = sink.clone();
        Box::pin(async move {
            sink.lock().extend(
                get_current_tools(request.context.messages.iter())
                    .iter()
                    .map(|tool| tool.name.clone()),
            );
            Ok(faux_assistant_message(
                "done",
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))]);

    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();

    let tools = request_tools.lock();
    assert!(
        matches!(tools.as_slice(), [tool] if tool == "bash" || cfg!(windows) && tool == "powershell"),
        "{tools:?}"
    );
}

#[tokio::test]
async fn supports_tools_that_call_other_tools_under_any_name_through_the_extension_api() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(Vec::new()),
        extension_factories: vec![
            orchestrator(),
            factory(move |api| {
                let recorded = recorded.clone();
                api.on_sync::<ToolCallEvent>(move |event, _ctx| {
                    recorded.lock().push(format!(
                        "{}:{}",
                        event.call.tool_name,
                        event.call.parent_tool_call_id.as_deref().unwrap_or("top")
                    ));
                    Ok(None)
                })?;
                Ok(())
            }),
        ],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;

    assert_eq!(
        harness.session.get_active_tool_names(),
        ["echo", "run_tools"]
    );
    assert_eq!(
        harness.session.get_callable_tool_names(),
        ["echo", "helper"]
    );
    let tools = harness.session.state().tools;
    let describe = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.declaration().name == name)
            .map(|tool| tool.declaration().description.clone())
    };
    assert_eq!(
        describe("run_tools").as_deref(),
        Some("Runs tools: echo, helper")
    );
    assert_eq!(
        describe("echo").as_deref(),
        Some("Echo text (also callable from run_tools).")
    );

    let request_tools = Arc::new(Mutex::new(Vec::new()));
    let sink = request_tools.clone();
    harness.set_responses(vec![
        FauxResponseStep::Factory(Arc::new(move |request| {
            let sink = sink.clone();
            Box::pin(async move {
                let names: Vec<String> = get_current_tools(request.context.messages.iter())
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect();
                sink.lock().push(names);
                Ok(faux_assistant_message(
                    vec![faux_tool_call("run_tools", json!({}), None)],
                    FauxAssistantMessageOptions {
                        stop_reason: Some(StopReason::ToolUse),
                        ..Default::default()
                    },
                ))
            })
        })),
        faux_assistant_message("done", FauxAssistantMessageOptions::default()).into(),
    ]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(request_tools.lock()[0], ["run_tools"]);
    harness.session.refresh_context();
    let messages = harness.session.messages();
    let result = messages
        .iter()
        .find_map(|message| match message {
            pixy_agent::types::AgentMessage::Llm(Message::ToolResult(result)) => {
                Some(result.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        crate::session_support::message_text(&pixy_agent::types::AgentMessage::Llm(
            Message::ToolResult(result.clone())
        )),
        "helped | echo: hi | Tool run_tools not found"
    );
    let parent = result.tool_call_id.clone();
    assert_eq!(
        *calls.lock(),
        [
            "run_tools:top".to_owned(),
            format!("helper:{parent}"),
            format!("echo:{parent}")
        ]
    );
    let nested = &result.metadata["nestedCalls"]["calls"];
    let summary: Vec<(String, String, String)> = nested
        .as_array()
        .unwrap()
        .iter()
        .map(|call| {
            (
                call["id"].as_str().unwrap().to_owned(),
                call["name"].as_str().unwrap().to_owned(),
                call["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (format!("{parent}/1"), "helper".into(), "ok".into()),
            (format!("{parent}/2"), "echo".into(), "ok".into()),
            (format!("{parent}/3"), "run_tools".into(), "error".into()),
        ]
    );
    let persisted: Value = {
        let manager = harness.session_manager.lock();
        manager
            .get_branch(None)
            .iter()
            .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "toolResult")
            .map(|entry| entry["message"]["nestedCalls"].clone())
            .unwrap()
    };
    assert_eq!(persisted["calls"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn leaves_results_without_nested_calls_unchanged() {
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(Vec::new()),
        extension_factories: vec![orchestrator()],
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("echo", json!({"text": "x"}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", FauxAssistantMessageOptions::default()).into(),
    ]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();

    harness.session.refresh_context();
    let result = harness
        .session
        .messages()
        .iter()
        .find_map(|message| match message {
            pixy_agent::types::AgentMessage::Llm(Message::ToolResult(result)) => {
                Some(result.clone())
            }
            _ => None,
        })
        .unwrap();
    assert!(!result.metadata.contains_key("nestedCalls"));
}

#[tokio::test]
async fn selects_shell_by_default_and_tool_search_when_named() {
    use pixy_core::extensions::{
        codemode::create_codemode_extension, tool_search::create_tool_search_extension,
    };

    let factories = || {
        vec![
            factory(create_codemode_extension(Default::default())),
            factory(create_tool_search_extension()),
        ]
    };
    let plain = create_harness(HarnessOptions {
        extension_factories: factories(),
        uses_default_tools: true,
        ..Default::default()
    })
    .await;
    let all: Vec<String> = plain
        .session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert!(all.iter().any(|name| name == "codemode"), "{all:?}");
    assert!(all.iter().any(|name| name == "tool_search"), "{all:?}");
    let tools = plain.session.get_active_tool_names();
    assert!(
        matches!(tools.as_slice(), [tool] if tool == "bash" || cfg!(windows) && tool == "powershell"),
        "{tools:?}"
    );

    let allowed = create_harness(HarnessOptions {
        allowed_tool_names: Some(vec!["read".into(), "codemode".into()]),
        extension_factories: factories(),
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    assert_eq!(
        allowed.session.get_active_tool_names(),
        ["read", "codemode"]
    );
    let initial = create_harness(HarnessOptions {
        initial_active_tool_names: Some(vec!["tool_search".into()]),
        extension_factories: factories(),
        uses_default_tools: true,
        ..Default::default()
    })
    .await;
    assert_eq!(initial.session.get_active_tool_names(), ["tool_search"]);
}
