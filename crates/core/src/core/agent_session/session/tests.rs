use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::time::Duration;

use chrono::DateTime;
use parking_lot::Mutex;
use pixy_agent::{Agent, AgentInitialState, AgentOptions, AgentToolResult, ToolExecution};
use pixy_ai::{
    api::openai_completions::convert_messages,
    providers::faux::{faux_assistant_message, faux_provider, faux_tool_call},
    types::{Message, OpenAICompletionsCompat, StopReason, Tool},
};
use serde_json::json;

use super::*;
use crate::core::{
    agent_session::PromptOptions,
    extensions::{BeforeAgentStartEvent, ExtensionAPI},
    model_runtime::{CreateModelRuntimeOptions, ModelsPath},
    resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension, ResourceLoader,
    },
    session_manager::{NewSessionOptions, SessionManager, share_session},
};

async fn loadout_test_session(
    agent: Agent,
    mode: &str,
    selected: &[&str],
    extension_factories: Vec<InlineExtension>,
) -> (tempfile::TempDir, AgentSession) {
    let (dir, config) = loadout_test_config(agent, mode, selected, extension_factories).await;
    (dir, AgentSession::new(config).await.unwrap())
}

async fn loadout_test_config(
    agent: Agent,
    mode: &str,
    selected: &[&str],
    extension_factories: Vec<InlineExtension>,
) -> (tempfile::TempDir, AgentSessionConfig) {
    let dir = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        serde_json::from_value(json!({
            "toolMode": mode,
            "experimental": {"bash": {"commands": true}},
        }))
        .unwrap(),
        Default::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        dir.path(),
        dir.path(),
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories,
            ..Default::default()
        },
    );
    loader.reload(Default::default()).await.unwrap();
    let runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let storage =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap();
    let mut config = AgentSessionConfig::new(
        agent,
        share_session(storage),
        settings,
        environment,
        Arc::new(Mutex::new(runtime)),
        Box::new(loader),
    );
    config.initial_active_tool_names = Some(selected.iter().map(|name| (*name).into()).collect());
    (dir, config)
}

fn loadout_test_declaration(name: &str) -> Tool {
    Tool {
        name: name.into(),
        description: String::new(),
        parameters: json!({"type": "object"}),
        constrained_sampling: None,
    }
}

#[tokio::test]
async fn loadout_does_not_exempt_an_mcp_definition_cloned_into_ordinary_registration() {
    use crate::extensions::mcp::{config::McpExposure, tools::mcp_test_tool_definition};

    let mcp = InlineExtension::anonymous(Arc::new(|api| {
        api.register_mcp_tool(mcp_test_tool_definition(
            "docs",
            "lookup",
            McpExposure::Direct,
            loadout_test_declaration("remote_lookup"),
        ))
    }));
    let (_dir, mut config) =
        loadout_test_config(loadout_test_agent(), "direct", &["read"], vec![mcp]).await;
    config.allowed_tool_names = Some(vec!["read".into()]);
    let session = AgentSession::new(config).await.unwrap();
    let mut cloned = (*session.get_tool_definition("remote_lookup").unwrap()).clone();
    Arc::make_mut(&mut cloned.declaration).name = "cloned_lookup".to_owned();
    let runner = session.extension_runner();
    runner
        .register_extension("ordinary", |api| api.register_tool(cloned))
        .unwrap();
    session
        .inner
        .refresh_tool_registry(super::super::tools::RefreshOptions {
            active_tool_names: None,
            include_all_extension_tools: false,
        });
    assert!(
        runner
            .get_tool_definition("cloned_lookup")
            .unwrap()
            .mcp_identity()
            .is_none()
    );
    assert!(session.get_tool_definition("cloned_lookup").is_none());
}

fn loadout_test_agent() -> Agent {
    Agent::new(AgentOptions {
        stream_fn: Some(Arc::new(|_, _, _| unreachable!())),
        ..Default::default()
    })
    .unwrap()
}

#[tokio::test]
async fn loadout_preserves_existing_agent_declaration_order_on_first_publish() {
    let agent = loadout_test_agent();
    assert!(
        agent.set_tools(
            ["write", "read"]
                .into_iter()
                .map(|name| {
                    Arc::new(AgentTool::new(
                        loadout_test_declaration(name),
                        name,
                        Arc::new(|_| Box::pin(async { Ok(AgentToolResult::default()) })),
                    ))
                })
                .collect(),
        )
    );
    let (_dir, session) = loadout_test_session(agent, "direct", &["read", "write"], vec![]).await;
    let tools = session.agent().state().tools;
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.declaration().name.as_str())
            .collect::<Vec<_>>(),
        ["write", "read"],
    );
}

#[tokio::test]
async fn loadout_restricts_tool_mutations_through_session_owned_agent_handles() {
    let agent = loadout_test_agent();
    let prior_handle = agent.clone();
    let (_dir, session) = loadout_test_session(agent, "direct", &["read", "write"], vec![]).await;
    for handle in [session.agent(), &prior_handle] {
        assert!(!handle.set_tools(Vec::new()));
        let tools = handle.state().tools;
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.declaration().name.as_str())
                .collect::<Vec<_>>(),
            ["read", "write"],
        );
    }
    assert_eq!(session.get_active_tool_names(), ["read", "write"]);
    assert!(session.get_callable_tool_names().contains(&"read".into()));
    session.set_active_tools_by_name(&["write".into()]);
    assert_eq!(session.get_active_tool_names(), ["write"]);
    assert!(!session.get_callable_tool_names().contains(&"read".into()));
    let tools = prior_handle.state().tools;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].declaration().name, "write");
    drop(session);
    assert!(!prior_handle.set_tools(Vec::new()));
    assert_eq!(prior_handle.state().tools.len(), 1);
}

#[tokio::test]
async fn loadout_agent_backs_one_session_for_its_lifetime() {
    let agent = loadout_test_agent();
    let (_first_dir, first) =
        loadout_test_session(agent.clone(), "direct", &["read"], vec![]).await;
    first.dispose();
    drop(first);
    let (_second_dir, config) = loadout_test_config(agent, "direct", &["write"], vec![]).await;

    let Err(error) = AgentSession::new(config).await else {
        panic!("a second session reused an agent after its first session was dropped");
    };
    assert_eq!(error, "Agent already has a tool owner");
}

#[tokio::test]
async fn loadout_agent_cannot_back_a_second_session_while_a_disposed_one_is_retained() {
    let agent = loadout_test_agent();
    let (_first_dir, first) =
        loadout_test_session(agent.clone(), "direct", &["read"], vec![]).await;
    first.dispose();
    let (_second_dir, config) =
        loadout_test_config(agent.clone(), "direct", &["write"], vec![]).await;

    let Err(error) = AgentSession::new(config).await else {
        panic!("a second session reused the agent of a retained session");
    };
    assert_eq!(error, "Agent already has a tool owner");
    first.set_active_tools_by_name(&["write".into()]);
    assert!(!agent.set_tools(Vec::new()));
    let declared = agent.state().tools;
    assert_eq!(declared.len(), 1);
    assert_eq!(declared[0].declaration().name, "read");
}

#[tokio::test]
async fn loadout_agent_tool_ownership_conflict_returns_a_session_creation_error() {
    let agent = loadout_test_agent();
    let (_first_dir, _first) =
        loadout_test_session(agent.clone(), "direct", &["read"], vec![]).await;
    let (_second_dir, config) = loadout_test_config(agent, "direct", &["write"], vec![]).await;

    let Err(error) = AgentSession::new(config).await else {
        panic!("a second session claimed tools from the first session");
    };
    assert_eq!(error, "Agent already has a tool owner");
}

#[tokio::test]
async fn loadout_keeps_concurrent_default_active_registration_during_turn_preparation() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let gate = Mutex::new(Some((entered_tx, release_rx)));
    let api_slot = Arc::new(Mutex::new(None));
    let extension = InlineExtension::anonymous(Arc::new({
        let api_slot = api_slot.clone();
        move |api: ExtensionAPI| {
            *api_slot.lock() = Some(api);
            Ok(())
        }
    }));
    let (_dir, session) =
        loadout_test_session(loadout_test_agent(), "direct", &["read"], vec![extension]).await;
    let mut tool = ToolDefinition::new(
        loadout_test_declaration("registered"),
        "registered",
        Arc::new(|_| Box::pin(async { Ok(AgentToolResult::default()) })),
    );
    tool.options.describe_loadout = Some(Arc::new(move |_| {
        let wait = gate.lock().take();
        if let Some((entered, release)) = wait {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        "registered".into()
    }));
    let api = api_slot.lock().take().unwrap();
    let registering = tokio::task::spawn_blocking(move || api.register_tool(tool));
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();

    let mut options = session
        .inner
        .state
        .lock()
        .base_system_prompt_options
        .clone()
        .unwrap();
    session
        .inner
        .prepare_prompt_and_tool_loadout(&mut options, false, None, None)
        .unwrap();
    release_tx.send(()).unwrap();
    registering.await.unwrap().unwrap();

    assert!(
        session
            .get_all_tools()
            .iter()
            .any(|tool| tool.name == "registered")
    );
    assert!(
        session
            .agent()
            .state()
            .tools
            .iter()
            .any(|tool| tool.declaration().name == "registered")
    );
}

#[tokio::test]
async fn loadout_discards_handles_computed_before_a_concurrent_replacement() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let gate = Arc::new(Mutex::new(
        None::<(tokio::sync::oneshot::Sender<()>, mpsc::Receiver<()>)>,
    ));
    let api_slot = Arc::new(Mutex::new(None));
    let definition = |version| {
        ToolDefinition::new(
            loadout_test_declaration("replaceable"),
            "replaceable",
            Arc::new(move |_| {
                Box::pin(async move {
                    Ok(AgentToolResult {
                        details: Some(json!(version)),
                        ..Default::default()
                    })
                })
            }),
        )
    };
    let extension = InlineExtension::anonymous(Arc::new({
        let api_slot = api_slot.clone();
        let gate = gate.clone();
        move |api: ExtensionAPI| {
            let mut original = definition("old");
            let gate = gate.clone();
            original.options.describe_loadout = Some(Arc::new(move |_| {
                let wait = gate.lock().take();
                if let Some((entered, release)) = wait {
                    let _: Result<(), ()> = entered.send(());
                    release.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                "replaceable".into()
            }));
            api.register_tool(original)?;
            *api_slot.lock() = Some(api);
            Ok(())
        }
    }));
    let agent = loadout_test_agent();
    let (_dir, session) =
        loadout_test_session(agent, "codemode", &["replaceable"], vec![extension]).await;
    *gate.lock() = Some((entered_tx, release_rx));
    let selecting = tokio::task::spawn_blocking({
        let session = session.clone();
        move || session.set_active_tools_by_name(&["replaceable".into()])
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let api = api_slot.lock().take().unwrap();
    api.register_tool(definition("new")).unwrap();
    release_tx.send(()).unwrap();
    selecting.await.unwrap();

    let loadout = session.inner.tool_loadout().unwrap();
    let agent_tools = session.agent().state().tools;
    let replaceable = |tools: &[crate::core::extensions::CallableTool]| {
        tools
            .iter()
            .find(|entry| entry.tool.declaration().name == "replaceable")
            .unwrap()
            .tool
            .clone()
    };
    let results = futures::future::join_all(
        [
            ("agent", agent_tools[0].clone()),
            ("shell", replaceable(loadout.shell_tools())),
            ("codemode", replaceable(loadout.codemode_tools())),
        ]
        .into_iter()
        .map(|(surface, tool)| async move {
            assert_eq!(tool.declaration().name, "replaceable", "{surface}");
            let result = (tool.execute)(ToolExecution {
                tool_call_id: surface.into(),
                args: json!({}),
                signal: None,
                on_update: Arc::new(|_| {}),
            })
            .await
            .unwrap();
            (surface, result.details)
        }),
    )
    .await;
    assert_eq!(
        results,
        ["agent", "shell", "codemode"].map(|surface| (surface, Some(json!("new"))))
    );
}

#[tokio::test]
async fn system_prompt_date_change_appends_only_the_environment_update() {
    assert_environment_change(
        "2026-12-08T23:59:59+09:00",
        "2026-12-09T00:00:00+09:00",
        "2026-12-08 (UTC+09:00)",
        "2026-12-09 (UTC+09:00)",
        false,
    )
    .await;
}

#[tokio::test]
async fn system_prompt_offset_change_appends_only_the_environment_update() {
    assert_environment_change(
        "2026-12-08T02:59:59-04:00",
        "2026-12-08T02:00:00-05:00",
        "2026-12-08 (UTC-04:00)",
        "2026-12-08 (UTC-05:00)",
        false,
    )
    .await;
}

#[tokio::test]
async fn first_request_appends_the_environment_update_after_a_hook_crosses_midnight() {
    assert_environment_change(
        "2026-12-08T23:59:59+09:00",
        "2026-12-09T00:00:00+09:00",
        "2026-12-08 (UTC+09:00)",
        "2026-12-09 (UTC+09:00)",
        true,
    )
    .await;
}

async fn assert_environment_change(
    before: &str,
    after: &str,
    old_date: &str,
    new_date: &str,
    advance_in_hook: bool,
) {
    let before = DateTime::parse_from_rfc3339(before).unwrap();
    let after = DateTime::parse_from_rfc3339(after).unwrap();
    let clock = Arc::new(Mutex::new(before));
    let reads = Arc::new(AtomicUsize::new(0));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "contents").unwrap();
    let environment =
        SessionEnvironment::new(dir.path(), dir.path(), |_| None).with_prompt_clock({
            let clock = clock.clone();
            let reads = reads.clone();
            move || {
                reads.fetch_add(1, Ordering::Relaxed);
                *clock.lock()
            }
        });
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        serde_json::from_value(json!({"toolMode": "direct"})).unwrap(),
        Default::default(),
    )));
    let loader = DefaultResourceLoader::new(
        &environment,
        dir.path(),
        dir.path(),
        settings.clone(),
        DefaultResourceLoaderOptions::default(),
    );
    if advance_in_hook {
        let clock = clock.clone();
        loader
            .get_extensions()
            .runner
            .register_extension(dir.path().join("advance-clock"), move |api| {
                let clock = clock.clone();
                api.on::<BeforeAgentStartEvent>(move |_, _| {
                    let clock = clock.clone();
                    Box::pin(async move {
                        tokio::task::yield_now().await;
                        *clock.lock() = after;
                        Ok(None)
                    })
                })?;
                Ok(())
            })
            .unwrap();
    }
    let faux = faux_provider(Default::default());
    faux.set_responses(vec![
        faux_assistant_message(
            faux_tool_call("read", json!({"path": "file.txt"}), Some("call_1".into())),
            Default::default(),
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    let mut model = (*faux.get_model(None).unwrap()).clone();
    model.reasoning = true;
    model.compat = Some(OpenAICompletionsCompat {
        supports_developer_role: Some(true),
        supports_mid_convo_system_messages: Some(true),
        ..Default::default()
    });
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runtime.set_runtime_api_key(&model.provider, "test-key".into());

    let captures = Arc::new(Mutex::new(Vec::new()));
    let observed = captures.clone();
    let next_clock = clock.clone();
    let agent = Agent::new(AgentOptions {
        initial_state: Some(Arc::new(AgentInitialState {
            model: Some(Arc::new(model)),
            ..Default::default()
        })),
        stream_fn: Some(Arc::new(move |model, context, options| {
            let stream = faux
                .provider
                .stream_simple(model.clone(), context.clone(), options);
            *next_clock.lock() = after;
            observed.lock().push((model, context));
            Box::pin(async move { stream })
        })),
        ..Default::default()
    })
    .unwrap();
    let storage =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap();
    let config = AgentSessionConfig::new(
        agent,
        share_session(storage),
        settings,
        environment,
        Arc::new(Mutex::new(runtime)),
        Box::new(loader),
    );
    let session = AgentSession::new(config).await.unwrap();
    let old_section = format!("<environment>\nDate: {old_date}\n</environment>");
    let updated_section = format!("<environment>\nDate: {new_date}\n</environment>");
    let original_prompt = session.system_prompt();
    assert!(original_prompt.contains(&old_section), "{original_prompt}");
    let before_requests = reads.load(Ordering::Relaxed);

    session
        .prompt("read the file", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::Relaxed) - before_requests, 3);
    assert_eq!(
        session.system_prompt(),
        original_prompt.replacen(&old_section, &updated_section, 1)
    );

    let captures = captures.lock();
    let [(model, first), (_, second)] = captures.as_slice() else {
        panic!("expected two model calls, got {}", captures.len());
    };
    if advance_in_hook {
        let first_wire = convert_messages(model, first).unwrap();
        assert!(
            first_wire[0]["content"]
                .as_str()
                .unwrap()
                .contains(&old_section)
        );
        assert_eq!(
            first_wire.last().unwrap(),
            &json!({
                "role": "developer",
                "content": format!("Updated system prompt section \"environment\":\n\n{updated_section}"),
            })
        );
        assert_eq!(
            first_wire
                .iter()
                .filter(|item| {
                    item["content"].as_str().is_some_and(|content| {
                        content.starts_with("Updated system prompt section \"environment\":")
                    })
                })
                .count(),
            1
        );
        return;
    }
    let Some(Message::System(update)) = second.messages.last() else {
        panic!("expected an appended system update");
    };
    assert_eq!(
        update.sections,
        IndexMap::from([("environment".to_owned(), Some(updated_section.clone()))])
    );
    assert!(update.tools_added.is_empty() && update.tools_removed.is_empty());
    let first_wire = convert_messages(model, first).unwrap();
    let second_wire = convert_messages(model, second).unwrap();
    let first_bytes = serde_json::to_vec(&first_wire).unwrap();
    let second_bytes = serde_json::to_vec(&second_wire).unwrap();
    let first_prompt = first_wire[0]["content"].as_str().unwrap();
    assert!(first_prompt.contains(&old_section));
    assert!(second_bytes.starts_with(&first_bytes[..first_bytes.len() - 1]));
    assert_eq!(
        second_wire.last().unwrap(),
        &json!({
            "role": "developer",
            "content": format!("Updated system prompt section \"environment\":\n\n{updated_section}"),
        })
    );
    assert!(session.messages().iter().any(|message| matches!(message,
        AgentMessage::Llm(Message::Assistant(reply)) if reply.stop_reason == StopReason::Stop
    )));

    let mut folding_model = (**model).clone();
    folding_model
        .compat
        .as_mut()
        .unwrap()
        .supports_mid_convo_system_messages = Some(false);
    let folded = convert_messages(&folding_model, second).unwrap();
    assert_eq!(
        folded[0]["content"].as_str().unwrap(),
        first_prompt.replacen(&old_section, &updated_section, 1)
    );
    assert!(folded.iter().all(|message| {
        !message["content"].as_str().is_some_and(|content| {
            content.contains(old_date) || content.contains("Updated system prompt section")
        })
    }));
}
