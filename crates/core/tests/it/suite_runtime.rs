use std::{path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_core::core::{
    agent_session::{AgentSession, AgentSessionEvent, PromptOptions},
    agent_session_runtime::{
        AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
    },
    extensions::{
        CommandOptions, CustomMessage, ExtensionAPI, ExtensionCommandContext, ForkOptions,
        ForkPosition, MessageContent, NewSessionOptions, SendMessageOptions,
        SendUserMessageOptions, SessionShutdownEvent, SessionStartEvent, SwitchSessionOptions,
        ToolCallEvent, ToolResultEvent,
    },
    messages::{AgentMessage as CoreMessage, convert_to_llm},
    session_manager::{SessionManager, SessionStorage, SummaryMetadata},
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::runtime_support::{RuntimeSetup, create_runtime_fixture};
use crate::session_support::{
    BoxedToolFuture, Harness, HarnessOptions, create_harness, factory, message_text, role_of,
    text_result, text_tool,
};
use crate::suite_support::{bind_commands, call_count, entries, prompt, reply, tool_calls};

fn runtime_around(harness: &Harness) -> AgentSessionRuntime {
    let environment = crate::session_support::environment(&harness.root);
    let unused: CreateAgentSessionRuntimeFactory = Arc::new(|_options| {
        Box::pin(async { Err("runtime replacement is not used in this test".into()) })
    });
    AgentSessionRuntime::new(
        environment,
        harness.session.clone(),
        AgentSessionRuntimeServices {
            cwd: harness.root.join("project"),
            agent_dir: harness.root.join("agent"),
        },
        unused,
        Vec::new(),
        None,
    )
}

fn blocking_tool(
    started: Arc<Notify>,
    reject_after_abort: bool,
) -> pixy_core::core::extensions::ToolDefinition {
    let name = if reject_after_abort { "wait" } else { "block" };
    crate::suite_support::abortable_tool(name, started, reject_after_abort)
}

fn message_values(session: &AgentSession) -> Vec<Value> {
    session
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .collect()
}

fn text_of(value: &Value) -> String {
    match &value["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .map(|block| block["text"].as_str().unwrap_or_default())
            .collect(),
        _ => String::new(),
    }
}

fn custom_notifier(
    slot: Arc<Mutex<Option<AgentSession>>>,
) -> pixy_core::core::extensions::ToolDefinition {
    text_tool("wait", move |_args| -> BoxedToolFuture {
        let session = slot.lock().clone();
        Box::pin(async move {
            if let Some(session) = session {
                session
                    .send_custom_message(
                        CustomMessage {
                            custom_type: "subagent-reply".into(),
                            content: MessageContent::Text("subagent replied".into()),
                            display: true,
                            details: None,
                        },
                        SendMessageOptions {
                            trigger_turn: Some(false),
                            deliver_as: None,
                        },
                    )
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(text_result("tool done"))
        })
    })
}

async fn custom_message_harness() -> Harness {
    let slot: Arc<Mutex<Option<AgentSession>>> = Arc::default();
    let harness = create_harness(HarnessOptions {
        tools: vec![custom_notifier(slot.clone())],
        ..Default::default()
    })
    .await;
    *slot.lock() = Some(harness.session.clone());
    harness
}

#[tokio::test]
async fn appends_the_message_after_the_turns_tool_results_instead_of_between_call_and_result() {
    let harness = custom_message_harness().await;
    harness.set_responses(vec![tool_calls(vec![("wait", json!({}))]), reply("done")]);

    prompt(&harness, "hi").await;

    assert_eq!(
        harness.roles(),
        [
            "system",
            "user",
            "assistant",
            "toolResult",
            "custom",
            "assistant"
        ]
    );
}

#[tokio::test]
async fn keeps_session_entries_and_message_events_in_the_same_order_as_agent_state() {
    let harness = custom_message_harness().await;
    harness.set_responses(vec![tool_calls(vec![("wait", json!({}))]), reply("done")]);

    prompt(&harness, "hi").await;

    let kinds: Vec<String> = harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .filter_map(|entry| match entry["type"].as_str() {
            Some("message") => Some(entry["message"]["role"].as_str().unwrap().to_owned()),
            Some("custom_message") => Some("custom".to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "system",
            "user",
            "assistant",
            "toolResult",
            "custom",
            "assistant"
        ]
    );
    let starts: Vec<String> = harness
        .events
        .lock()
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::MessageStart { message } => Some(role_of(message)),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts,
        [
            "system",
            "user",
            "assistant",
            "toolResult",
            "custom",
            "assistant"
        ]
    );
}

#[tokio::test]
async fn produces_an_llm_history_where_every_tool_result_follows_its_tool_call() {
    let harness = custom_message_harness().await;
    harness.set_responses(vec![
        tool_calls(vec![("wait", json!({}))]),
        reply("done"),
        reply("second turn"),
    ]);

    prompt(&harness, "hi").await;
    prompt(&harness, "and now?").await;

    let messages: Vec<CoreMessage> = message_values(&harness.session)
        .into_iter()
        .map(CoreMessage::new)
        .collect();
    let mut open: Vec<String> = Vec::new();
    for message in convert_to_llm(&messages) {
        match message["role"].as_str().unwrap() {
            "assistant" => {
                open = message["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|block| block["type"] == "toolCall")
                    .map(|block| block["id"].as_str().unwrap().to_owned())
                    .collect();
            }
            "toolResult" => {
                let id = message["toolCallId"].as_str().unwrap().to_owned();
                assert!(open.contains(&id), "{id} not open in {open:?}");
                open.retain(|candidate| *candidate != id);
            }
            _ => open.clear(),
        }
    }
}

#[tokio::test]
async fn does_not_start_prepared_tools_after_a_later_preflight_aborts() {
    let executions: Arc<Mutex<Vec<String>>> = Arc::default();
    let preflights: Arc<Mutex<Vec<String>>> = Arc::default();
    let result_hooks: Arc<Mutex<Vec<String>>> = Arc::default();
    let ran = executions.clone();
    let write = text_tool("external_write", move |args| -> BoxedToolFuture {
        let value = args["value"].as_str().unwrap_or_default().to_owned();
        ran.lock().push(value.clone());
        Box::pin(async move { Ok(text_result(value)) })
    });
    let (seen, hooks) = (preflights.clone(), result_hooks.clone());
    let harness = create_harness(HarnessOptions {
        tools: vec![write],
        extension_factories: vec![factory(move |api| {
            let seen = seen.clone();
            api.on_sync::<ToolCallEvent>(move |event, ctx| {
                let value = event.input["value"].as_str().unwrap_or_default().to_owned();
                seen.lock().push(value.clone());
                if value == "second" {
                    ctx.abort()?;
                }
                Ok(None)
            })?;
            let hooks = hooks.clone();
            api.on_sync::<ToolResultEvent>(move |event, _ctx| {
                hooks.lock().push(event.call.tool_call_id.clone());
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_calls(vec![
        ("external_write", json!({"value": "first"})),
        ("external_write", json!({"value": "second"})),
    ])]);

    prompt(&harness, "run both writes").await;

    assert_eq!(*preflights.lock(), ["first", "second"]);
    assert!(executions.lock().is_empty());
    assert!(result_hooks.lock().is_empty());
    let (mut starts, mut ends) = (Vec::new(), Vec::new());
    for event in harness.events.lock().iter() {
        match event {
            AgentSessionEvent::ToolExecutionStart { tool_call_id, .. } => {
                starts.push(tool_call_id.clone());
            }
            AgentSessionEvent::ToolExecutionEnd {
                tool_call_id,
                is_error,
                ..
            } => ends.push((tool_call_id.clone(), *is_error)),
            _ => {}
        }
    }
    assert_eq!(starts.len(), 2);
    assert_eq!(ends.len(), 2);
    assert!(
        ends.iter()
            .all(|(id, is_error)| *is_error && starts.contains(id))
    );
    let results: Vec<Value> = message_values(&harness.session)
        .into_iter()
        .filter(|message| message["role"] == "toolResult")
        .collect();
    let result_ids: Vec<String> = results
        .iter()
        .map(|message| message["toolCallId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(result_ids, starts);
    assert_eq!(
        results.iter().map(text_of).collect::<Vec<_>>(),
        ["Operation aborted", "Operation aborted"]
    );
}

#[tokio::test]
async fn preserves_compaction_context_when_a_fork_removes_the_boundary_label() {
    let environment = crate::session_support::environment(std::path::Path::new("/tmp"));
    let mut session = SessionManager::in_memory(
        &environment,
        pixy_core::core::session_manager::NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    let user =
        |text: &str| CoreMessage::new(json!({"role": "user", "content": text, "timestamp": 1}));
    let old_id = session.append_message(user("old")).unwrap();
    let label_id = session
        .append_label_change(&old_id, Some("checkpoint"))
        .unwrap();
    let kept_id = session.append_message(user("kept")).unwrap();
    let compaction_id = session
        .append_compaction("summary", Some(&label_id), 100, SummaryMetadata::default())
        .unwrap();
    let leaf_id = session.append_message(user("after")).unwrap();

    session.create_branched_session(&leaf_id).unwrap();

    assert_eq!(
        session.get_entry(&compaction_id).unwrap()["firstKeptEntryId"],
        kept_id.as_str()
    );
    let messages: Vec<Value> = session
        .build_session_context()
        .messages
        .iter()
        .map(|message| (**message).clone())
        .collect();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "compactionSummary");
    assert_eq!(messages[0]["summary"], "summary");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "kept");
    assert_eq!(messages[2]["content"], "after");
}

fn tool_extension(started: Arc<Notify>, name_wait: bool) -> crate::session_support::Factory {
    factory(move |api| api.register_tool(blocking_tool(started.clone(), name_wait)))
}

#[tokio::test]
async fn does_not_append_the_aborted_turn_to_the_replacement_session() {
    let started = Arc::new(Notify::new());
    let fixture = create_runtime_fixture(RuntimeSetup {
        extension_factories: vec![tool_extension(started.clone(), false)],
        replacement_extension_factories: Some(Vec::new()),
        in_memory: true,
        ..Default::default()
    })
    .await;
    let runtime = fixture.runtime.clone();
    fixture.faux.set_responses(vec![
        reply("first response"),
        tool_calls(vec![("block", json!({}))]),
        reply("unused after abort"),
    ]);
    runtime
        .session()
        .prompt("first prompt", PromptOptions::default())
        .await
        .unwrap();
    let first_user = runtime.session().get_user_messages_for_forking()[0]
        .0
        .clone();

    let outgoing = runtime.session();
    let run = tokio::spawn(async move {
        outgoing
            .prompt("start blocking tool", PromptOptions::default())
            .await
    });
    started.notified().await;
    let fork = runtime.fork(&first_user, None).await.unwrap();
    let _ = run.await.unwrap();
    runtime.session().bind_extensions(Default::default()).await;

    assert!(!fork.cancelled);
    assert_eq!(fork.selected_text.as_deref(), Some("first prompt"));
    let session = runtime.session();
    let roles: Vec<String> = session.messages().iter().map(role_of).collect();
    assert_eq!(roles, ["system"]);
    let persisted: Vec<String> = session
        .session_manager()
        .lock()
        .get_entries()
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"]["role"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(persisted, ["system"]);

    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = captured.clone();
    fixture
        .faux
        .set_responses(vec![pixy_ai::providers::faux::FauxResponseStep::Factory(
            Arc::new(move |request| {
                *sink.lock() = request
                    .context
                    .messages
                    .iter()
                    .map(|message| {
                        serde_json::to_value(message).unwrap()["role"]
                            .as_str()
                            .unwrap()
                            .to_owned()
                    })
                    .collect();
                Box::pin(async {
                    Ok(pixy_ai::providers::faux::faux_assistant_message(
                        "next response",
                        Default::default(),
                    ))
                })
            }),
        )]);
    session
        .prompt("next prompt", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*captured.lock(), ["system", "system", "user"]);
    runtime.dispose().await;
}

#[tokio::test]
async fn persists_the_aborted_tool_turn_before_disconnecting_the_session() {
    let started = Arc::new(Notify::new());
    let harness = create_harness(HarnessOptions {
        tools: vec![crate::suite_support::abortable_tool(
            "wait",
            started.clone(),
            true,
        )],
        ..Default::default()
    })
    .await;
    let runtime = runtime_around(&harness);
    harness.set_responses(vec![tool_calls(vec![("wait", json!({}))])]);

    let session = runtime.session();
    let run =
        tokio::spawn(async move { session.prompt("run tool", PromptOptions::default()).await });
    started.notified().await;
    runtime.dispose().await;

    let messages: Vec<Value> = entries(&harness)
        .into_iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"].clone())
        .filter(|message| message["role"] != "system")
        .collect();
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    assert_eq!(messages[2]["content"][0]["text"], "Operation aborted");
    assert_eq!(messages[2]["isError"], true);
    let _ = run.await;
    assert_eq!(call_count(&harness), 1);
}

#[derive(Default)]
struct Probe {
    events: Vec<String>,
    stale_ctx_throws: bool,
    stale_pi_throws: bool,
    replacement_file: Option<PathBuf>,
    old_file: Option<PathBuf>,
}

fn replaced_session_extension(
    instance: Arc<Mutex<usize>>,
    probe: Arc<Mutex<Probe>>,
    commands: Vec<&'static str>,
    switch_target: Arc<Mutex<PathBuf>>,
) -> crate::session_support::Factory {
    factory(move |api| {
        let current = Arc::new(Mutex::new(0usize));
        let (log, id, instance) = (probe.clone(), current.clone(), instance.clone());
        api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
            let number = {
                let mut counter = instance.lock();
                *counter += 1;
                *counter
            };
            *id.lock() = number;
            log.lock().events.push(format!("start:{number}"));
            Ok(None)
        })?;
        let (log, id) = (probe.clone(), current.clone());
        api.on_sync::<SessionShutdownEvent>(move |_event, _ctx| {
            log.lock().events.push(format!("shutdown:{}", *id.lock()));
            Ok(None)
        })?;
        for name in &commands {
            let (probe, handle, target) = (probe.clone(), api.clone(), switch_target.clone());
            let current = current.clone();
            let name = *name;
            api.register_command(
                name,
                CommandOptions {
                    description: Some(name.into()),
                    get_argument_completions: None,
                    handler: Arc::new(move |(_args, ctx): (String, ExtensionCommandContext)| {
                        let (probe, handle, target, current) = (
                            probe.clone(),
                            handle.clone(),
                            target.clone(),
                            current.clone(),
                        );
                        Box::pin(async move {
                            match name {
                                "repro" => {
                                    let number = *current.lock();
                                    repro(ctx, probe, handle, number).await
                                }
                                "fork-it" => {
                                    let leaf = ctx
                                        .session
                                        .with_session_manager(|m| {
                                            m.get_leaf_id().map(str::to_owned)
                                        })?
                                        .ok_or("Missing leaf id")?;
                                    ctx.fork(
                                        leaf,
                                        Some(ForkOptions {
                                            position: Some(ForkPosition::At),
                                            with_session: Some(send_in("fork callback message")),
                                        }),
                                    )
                                    .await
                                    .map(|_| ())
                                }
                                _ => {
                                    let path = target.lock().clone();
                                    ctx.switch_session(
                                        path,
                                        Some(SwitchSessionOptions {
                                            with_session: Some(send_in("switch callback message")),
                                        }),
                                    )
                                    .await
                                    .map(|_| ())
                                }
                            }
                        })
                    }),
                },
            )?;
        }
        Ok(())
    })
}

fn send_in(text: &'static str) -> pixy_core::core::extensions::WithSession {
    Arc::new(move |replaced: ExtensionCommandContext| {
        Box::pin(async move {
            replaced.send_user_message(
                MessageContent::Text(text.into()),
                SendUserMessageOptions::default(),
            )
        })
    })
}

async fn repro(
    ctx: ExtensionCommandContext,
    probe: Arc<Mutex<Probe>>,
    handle: ExtensionAPI,
    current: usize,
) -> Result<(), String> {
    let old_file = ctx
        .session
        .with_session_manager(|m| m.get_session_file().map(PathBuf::from))?;
    probe.lock().old_file = old_file.clone();
    let old_ctx = ctx.clone();
    let callback_probe = probe.clone();
    ctx.new_session(Some(NewSessionOptions {
        parent_session: old_file,
        setup: None,
        with_session: Some(Arc::new(move |replaced: ExtensionCommandContext| {
            let (probe, old_ctx, handle) =
                (callback_probe.clone(), old_ctx.clone(), handle.clone());
            Box::pin(async move {
                probe.lock().events.push(format!("with:{current}"));
                probe.lock().replacement_file = replaced
                    .session
                    .with_session_manager(|m| m.get_session_file().map(PathBuf::from))?;
                let stale_ctx = old_ctx
                    .session
                    .with_session_manager(|m| m.get_session_file().map(PathBuf::from))
                    .is_err();
                let stale_pi = handle
                    .send_user_message(
                        MessageContent::Text("stale message".into()),
                        SendUserMessageOptions::default(),
                    )
                    .is_err();
                {
                    let mut probe = probe.lock();
                    probe.stale_ctx_throws = stale_ctx;
                    probe.stale_pi_throws = stale_pi;
                }
                replaced.send_user_message(
                    MessageContent::Text("Hello from the new session!".into()),
                    SendUserMessageOptions::default(),
                )
            })
        })),
    }))
    .await
    .map(|_| ())
}

fn transcript(runtime: &AgentSessionRuntime) -> Vec<String> {
    message_values(&runtime.session())
        .iter()
        .filter(|message| message["role"] != "system")
        .map(|message| format!("{}:{}", message["role"].as_str().unwrap(), text_of(message)))
        .collect()
}

async fn replaced_runtime(
    commands: Vec<&'static str>,
    probe: Arc<Mutex<Probe>>,
    switch_target: Arc<Mutex<PathBuf>>,
    responses: Vec<&str>,
) -> crate::runtime_support::RuntimeFixture {
    let fixture = create_runtime_fixture(RuntimeSetup {
        extension_factories: vec![replaced_session_extension(
            Arc::default(),
            probe,
            commands,
            switch_target,
        )],
        ..Default::default()
    })
    .await;
    fixture
        .faux
        .set_responses(responses.into_iter().map(reply).collect());
    bind_commands(&fixture.runtime).await;
    fixture
}

#[tokio::test]
async fn rebinds_before_with_session_targets_the_replacement_session_and_invalidates_stale_pi_and_ctx()
 {
    let probe: Arc<Mutex<Probe>> = Arc::default();
    let fixture = replaced_runtime(
        vec!["repro"],
        probe.clone(),
        Arc::default(),
        vec!["hello reply"],
    )
    .await;
    assert_eq!(probe.lock().events, ["start:1"]);

    fixture
        .runtime
        .session()
        .prompt("/repro", PromptOptions::default())
        .await
        .unwrap();
    fixture.runtime.session().wait_for_idle().await;

    let replayed = transcript(&fixture.runtime);
    {
        let probe = probe.lock();
        assert_eq!(probe.events, ["start:1", "shutdown:1", "start:2", "with:1"]);
        assert!(probe.replacement_file.is_some());
        assert_ne!(probe.replacement_file, probe.old_file);
        assert!(probe.stale_ctx_throws);
        assert!(probe.stale_pi_throws);
    }
    assert_eq!(
        replayed,
        ["user:Hello from the new session!", "assistant:hello reply"]
    );
    fixture.runtime.dispose().await;
}

#[tokio::test]
async fn supports_with_session_for_fork() {
    let fixture = replaced_runtime(
        vec!["fork-it"],
        Arc::default(),
        Arc::default(),
        vec!["seed reply", "fork reply"],
    )
    .await;

    fixture
        .runtime
        .session()
        .prompt("seed", PromptOptions::default())
        .await
        .unwrap();
    fixture
        .runtime
        .session()
        .prompt("/fork-it", PromptOptions::default())
        .await
        .unwrap();
    fixture.runtime.session().wait_for_idle().await;

    assert_eq!(
        transcript(&fixture.runtime),
        [
            "user:seed",
            "assistant:seed reply",
            "user:fork callback message",
            "assistant:fork reply"
        ]
    );
    fixture.runtime.dispose().await;
}

#[tokio::test]
async fn supports_with_session_for_switch_session() {
    let target: Arc<Mutex<PathBuf>> = Arc::default();
    let fixture = replaced_runtime(
        vec!["switch-it"],
        Arc::default(),
        target.clone(),
        vec!["root reply", "target reply", "switch reply"],
    )
    .await;
    let runtime = fixture.runtime.clone();

    runtime
        .session()
        .prompt("root", PromptOptions::default())
        .await
        .unwrap();
    let original = runtime.session().session_file().unwrap();
    let created = runtime.new_session(None).await.unwrap();
    assert!(!created.cancelled);
    runtime
        .session()
        .prompt("target", PromptOptions::default())
        .await
        .unwrap();
    let target_path = runtime.session().session_file().unwrap();
    *target.lock() = target_path.clone();
    runtime
        .switch_session(&original, Default::default())
        .await
        .unwrap();

    runtime
        .session()
        .prompt("/switch-it", PromptOptions::default())
        .await
        .unwrap();
    runtime.session().wait_for_idle().await;

    assert_eq!(runtime.session().session_file(), Some(target_path));
    assert_eq!(
        transcript(&runtime),
        [
            "user:target",
            "assistant:target reply",
            "user:switch callback message",
            "assistant:switch reply"
        ]
    );
    runtime.dispose().await;
}

#[tokio::test]
async fn applies_updated_top_level_prompt_settings_on_reload_after_startup() {
    let fixture = create_runtime_fixture(RuntimeSetup {
        prompt_templates: true,
        ..Default::default()
    })
    .await;
    let agent_dir = fixture.root.join("agent");
    std::fs::create_dir_all(agent_dir.join("prompts")).unwrap();
    std::fs::write(agent_dir.join("prompts/test.md"), "Echo test prompt\n").unwrap();
    fixture
        .runtime
        .session()
        .reload(Default::default())
        .await
        .unwrap();
    let names = |runtime: &AgentSessionRuntime| -> Vec<String> {
        runtime.session().with_resource_loader(|loader| {
            loader
                .get_prompts()
                .prompts
                .iter()
                .map(|prompt| prompt.name.clone())
                .collect()
        })
    };
    assert!(names(&fixture.runtime).contains(&"test".to_owned()));

    std::fs::write(
        agent_dir.join("settings.json"),
        "{\n  \"prompts\": [\"-prompts/test.md\"]\n}\n",
    )
    .unwrap();
    fixture
        .runtime
        .session()
        .reload(Default::default())
        .await
        .unwrap();

    let globals = fixture
        .runtime
        .session()
        .settings_manager()
        .lock()
        .get_global_settings();
    assert_eq!(globals["prompts"], json!(["-prompts/test.md"]));
    assert!(!names(&fixture.runtime).contains(&"test".to_owned()));
    fixture.runtime.dispose().await;
}

fn _keep(_: Vec<String>) {
    let _ = message_text;
}
