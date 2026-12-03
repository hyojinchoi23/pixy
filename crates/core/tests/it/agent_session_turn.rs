use std::sync::Arc;

use parking_lot::Mutex;
use pixy_agent::types::BeforeToolCallResult;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{StopReason, StreamError},
};
use pixy_core::core::{
    agent_session::{
        AgentLoopDriver, AgentSessionEvent, DefaultAgentLoop, LoopRequest, PromptOptions,
    },
    extensions::{
        AgentEndEvent, AgentStartEvent, MessageEndEvent, ToolCallEvent, ToolResultEvent,
        ToolResultEventResult, TurnEndEvent, TurnStartEvent,
    },
    session_manager::SessionStorage,
};
use serde_json::json;

use crate::session_support::{
    HarnessOptions, create_harness, factory, message_text, text_result, text_tool,
};

fn reply(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, FauxAssistantMessageOptions::default()).into()
}

fn tool_use(name: &str) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call(name, json!({}), None)],
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

#[tokio::test]
async fn publishes_events_in_loop_order_and_settles_last() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("hello")]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    let names: Vec<_> = harness
        .event_names()
        .into_iter()
        .filter(|name| *name != "message_update" && *name != "entry_appended")
        .collect();
    assert_eq!(
        names,
        [
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "turn_end",
            "agent_end",
            "agent_settled"
        ]
    );
    assert!(
        harness
            .events
            .lock()
            .iter()
            .any(|event| matches!(event, AgentSessionEvent::AgentSettled { aborted: false }))
    );
}

#[tokio::test]
async fn persists_each_message_in_order_to_the_session() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![reply("hello")]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    let roles: Vec<String> = harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"]["role"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(roles, ["system", "user", "assistant"]);
}

#[tokio::test]
async fn runs_turn_scoped_extension_hooks_in_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let recorded = log.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let l = recorded.clone();
            api.on_sync::<AgentStartEvent>(move |_e, _c| {
                l.lock().push("agent_start".to_owned());
                Ok(None)
            })?;
            let l = recorded.clone();
            api.on_sync::<TurnStartEvent>(move |e, _c| {
                l.lock().push(format!("turn_start:{}", e.turn_index));
                Ok(None)
            })?;
            let l = recorded.clone();
            api.on_sync::<MessageEndEvent>(move |e, _c| {
                l.lock().push(format!(
                    "message_end:{}",
                    e.message["role"].as_str().unwrap()
                ));
                Ok(None)
            })?;
            let l = recorded.clone();
            api.on_sync::<TurnEndEvent>(move |e, _c| {
                l.lock().push(format!("turn_end:{}", e.turn_index));
                Ok(Default::default())
            })?;
            let l = recorded.clone();
            api.on_sync::<AgentEndEvent>(move |_e, _c| {
                l.lock().push("agent_end".to_owned());
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("hello")]);

    harness
        .session
        .prompt("hi", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(
        *log.lock(),
        [
            "agent_start",
            "turn_start:0",
            "message_end:system",
            "message_end:user",
            "message_end:assistant",
            "turn_end:0",
            "agent_end"
        ]
    );
}

#[tokio::test]
async fn tool_call_handlers_can_block_and_tool_result_handlers_can_patch() {
    let runs = Arc::new(Mutex::new(0usize));
    let counter = runs.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![
            text_tool("guarded", move |_args| {
                let counter = counter.clone();
                Box::pin(async move {
                    *counter.lock() += 1;
                    Ok(text_result("ran"))
                })
            }),
            text_tool("patched", |_args| {
                Box::pin(async { Ok(text_result("raw")) })
            }),
        ],
        extension_factories: vec![factory(|api| {
            api.on_sync::<ToolCallEvent>(|event, _ctx| {
                Ok(
                    (event.call.tool_name == "guarded").then(|| BeforeToolCallResult {
                        block: true,
                        reason: Some("not allowed".into()),
                        terminate: None,
                    }),
                )
            })?;
            api.on_sync::<ToolResultEvent>(|event, _ctx| {
                Ok(
                    (event.call.tool_name == "patched").then(|| ToolResultEventResult {
                        content: Some(vec![pixy_ai::types::InputContent::Text("patched".into())]),
                        ..Default::default()
                    }),
                )
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        tool_use("guarded"),
        tool_use("patched"),
        reply("done"),
    ]);

    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*runs.lock(), 0);
    harness.session.refresh_context();
    let texts: Vec<String> = harness
        .session
        .messages()
        .iter()
        .filter(|message| crate::session_support::role_of(message) == "toolResult")
        .map(message_text)
        .collect();
    assert_eq!(texts, ["not allowed", "patched"]);
}

struct CountingLoop {
    runs: Arc<Mutex<Vec<&'static str>>>,
    name: &'static str,
}

impl AgentLoopDriver for CountingLoop {
    fn run(
        &self,
        request: LoopRequest,
    ) -> futures::future::BoxFuture<'static, Result<(), StreamError>> {
        self.runs.lock().push(self.name);
        DefaultAgentLoop.run(request)
    }
}

#[tokio::test]
async fn applies_a_registered_agent_loop_between_turns_not_mid_run() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("noop", |_args| {
            Box::pin(async { Ok(text_result("ok")) })
        })],
        ..Default::default()
    })
    .await;
    harness.session.register_agent_loop(Arc::new(CountingLoop {
        runs: runs.clone(),
        name: "first",
    }));
    harness.set_responses(vec![tool_use("noop"), reply("done"), reply("again")]);
    let session = harness.session.clone();
    let swapped = runs.clone();
    let _unsubscribe = harness.session.subscribe(move |event| {
        if matches!(event, AgentSessionEvent::ToolExecutionStart { .. }) {
            session.register_agent_loop(Arc::new(CountingLoop {
                runs: swapped.clone(),
                name: "second",
            }));
        }
    });

    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(*runs.lock(), ["first"]);

    harness
        .session
        .prompt("next", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(*runs.lock(), ["first", "second"]);
}

#[tokio::test]
async fn runs_an_agent_loop_registered_by_an_extension() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let recorded = runs.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            api.register_agent_loop(Arc::new(CountingLoop {
                runs: recorded.clone(),
                name: "extension",
            }))
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);

    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .prompt("again", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(*runs.lock(), ["extension", "extension"]);
}

#[tokio::test]
async fn applies_an_extension_registered_agent_loop_between_turns_not_mid_run() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let recorded = runs.clone();
    let harness = create_harness(HarnessOptions {
        tools: vec![text_tool("noop", |_args| {
            Box::pin(async { Ok(text_result("ok")) })
        })],
        extension_factories: vec![factory(move |api| {
            let handle = api.clone();
            let recorded = recorded.clone();
            api.on_sync::<ToolCallEvent>(move |_event, _ctx| {
                handle.register_agent_loop(Arc::new(CountingLoop {
                    runs: recorded.clone(),
                    name: "extension",
                }))?;
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_use("noop"), reply("done"), reply("again")]);

    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    assert!(runs.lock().is_empty());

    harness
        .session
        .prompt("next", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(*runs.lock(), ["extension"]);
}

fn loop_registering(
    runs: &Arc<Mutex<Vec<&'static str>>>,
    name: &'static str,
) -> crate::session_support::Factory {
    let runs = runs.clone();
    factory(move |api| {
        api.register_agent_loop(Arc::new(CountingLoop {
            runs: runs.clone(),
            name,
        }))
    })
}

async fn loop_that_runs(
    options: impl FnOnce(&Arc<Mutex<Vec<&'static str>>>) -> HarnessOptions,
    host: Option<&'static str>,
    host_before_first_prompt: bool,
) -> &'static str {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let harness = create_harness(options(&runs)).await;
    harness.set_responses(vec![reply("one")]);
    let host_loop = host.map(|name| {
        Arc::new(CountingLoop {
            runs: runs.clone(),
            name,
        })
    });
    if let (Some(driver), true) = (&host_loop, host_before_first_prompt) {
        harness.session.register_agent_loop(driver.clone());
    }
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    let recorded = runs.lock().clone();
    recorded.first().copied().unwrap_or("default")
}

#[tokio::test]
async fn host_registered_agent_loop_beats_user_and_builtin_plugins() {
    let name = loop_that_runs(
        |runs| HarnessOptions {
            extension_factories: vec![loop_registering(runs, "user")],
            builtin_extension_factories: vec![("b".into(), loop_registering(runs, "builtin"))],
            ..Default::default()
        },
        Some("host"),
        true,
    )
    .await;
    assert_eq!(name, "host");
}

#[tokio::test]
async fn user_plugin_agent_loop_beats_builtin_regardless_of_registration_order() {
    let name = loop_that_runs(
        |runs| HarnessOptions {
            extension_factories: vec![loop_registering(runs, "user")],
            builtin_extension_factories: vec![("b".into(), loop_registering(runs, "builtin"))],
            ..Default::default()
        },
        None,
        false,
    )
    .await;
    assert_eq!(name, "user");
}

#[tokio::test]
async fn first_registered_user_plugin_agent_loop_wins() {
    let name = loop_that_runs(
        |runs| HarnessOptions {
            extension_factories: vec![
                loop_registering(runs, "user-first"),
                loop_registering(runs, "user-second"),
            ],
            ..Default::default()
        },
        None,
        false,
    )
    .await;
    assert_eq!(name, "user-first");
}

#[tokio::test]
async fn builtin_plugin_agent_loop_beats_default_loop() {
    let name = loop_that_runs(
        |runs| HarnessOptions {
            builtin_extension_factories: vec![
                ("b1".into(), loop_registering(runs, "builtin-first")),
                ("b2".into(), loop_registering(runs, "builtin-second")),
            ],
            ..Default::default()
        },
        None,
        false,
    )
    .await;
    assert_eq!(name, "builtin-first");
}

#[tokio::test]
async fn default_loop_runs_when_no_loop_is_registered() {
    let name = loop_that_runs(|_| HarnessOptions::default(), None, false).await;
    assert_eq!(name, "default");
}

#[tokio::test]
async fn host_registered_agent_loop_wins_over_plugin_registered_later() {
    let runs = Arc::new(Mutex::new(Vec::new()));
    let recorded = runs.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let handle = api.clone();
            let recorded = recorded.clone();
            api.on_sync::<TurnStartEvent>(move |_event, _ctx| {
                handle.register_agent_loop(Arc::new(CountingLoop {
                    runs: recorded.clone(),
                    name: "plugin",
                }))?;
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("one"), reply("two")]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    harness.session.register_agent_loop(Arc::new(CountingLoop {
        runs: runs.clone(),
        name: "host",
    }));
    harness
        .session
        .prompt("again", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(*runs.lock(), ["host"]);
}

#[tokio::test]
async fn keeps_two_sessions_in_one_process_isolated() {
    let first = create_harness(HarnessOptions::default()).await;
    let second = create_harness(HarnessOptions::default()).await;
    first.set_responses(vec![reply("from first")]);
    second.set_responses(vec![reply("from second")]);

    first
        .session
        .prompt("one", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(first.session.messages().len(), 3);
    assert!(second.session.messages().is_empty());
    assert_eq!(second.pending_responses(), 1);
    assert_ne!(first.session.session_id(), second.session.session_id());

    second
        .session
        .prompt("two", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(
        message_text(first.session.messages().last().unwrap()),
        "from first"
    );
    assert_eq!(
        message_text(second.session.messages().last().unwrap()),
        "from second"
    );
}
