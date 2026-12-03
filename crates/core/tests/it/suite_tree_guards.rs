use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_ai::providers::faux::FauxResponseStep;
use pixy_core::core::{
    agent_session::{
        AgentSessionEvent, ExtensionBindings, NavigateTreeOptions, PromptDisposition,
        PromptOptions, ReloadOptions,
    },
    extensions::{
        BeforeAgentStartEvent, CommandOptions, CompactionResult as ExtensionCompaction,
        ExtensionCommandContextActions, ExtensionMode, InputEvent, InputEventResult, InputSource,
        SessionBeforeCompactEvent, SessionBeforeCompactResult, SessionBeforeTreeEvent,
        SessionBeforeTreeResult, SessionShutdownEvent, SessionStartEvent, SessionTreeEvent,
        ToolDefinition, TreeSummary,
    },
};
use serde_json::json;
use tokio::sync::Notify;

use crate::agent_session_compaction::settings;
use crate::session_support::{
    BoxedToolFuture, Harness, HarnessOptions, create_harness, factory, message_text, role_of,
    text_result, text_tool,
};
use crate::suite_support::{
    assistant_entry, count_events, entries, leaf_id, reply, tool_calls, user_entry,
};

fn user_texts(harness: &Harness) -> Vec<String> {
    harness
        .session
        .messages()
        .iter()
        .filter(|message| role_of(message) == "user")
        .map(message_text)
        .collect()
}

fn seed_history(harness: &Harness) -> String {
    user_entry(harness, "first prompt");
    let target = assistant_entry(harness, "first response");
    user_entry(harness, "second prompt");
    assistant_entry(harness, "second response");
    harness.session.refresh_context();
    target
}

fn gate() -> (Arc<Notify>, Arc<Notify>) {
    (Arc::new(Notify::new()), Arc::new(Notify::new()))
}

const NAVIGATING: &str = "Wait for the current compaction or tree navigation to finish before navigating the session tree.";
const RESPONDING: &str =
    "Wait for the current response to finish before navigating the session tree.";

fn pausing_tree_hook(
    started: Arc<Notify>,
    released: Arc<Notify>,
) -> crate::session_support::Factory {
    factory(move |api| {
        let (started, released) = (started.clone(), released.clone());
        api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
            let (started, released) = (started.clone(), released.clone());
            Box::pin(async move {
                started.notify_one();
                released.notified().await;
                Ok(Some(SessionBeforeTreeResult {
                    summary: Some(TreeSummary {
                        summary: "abandoned branch summary".into(),
                        details: None,
                        usage: None,
                    }),
                    ..Default::default()
                }))
            })
        })?;
        Ok(())
    })
}

#[tokio::test]
async fn rejects_a_prompt_while_branch_summarization_is_in_progress() {
    let (started, released) = gate();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![pausing_tree_hook(started.clone(), released.clone())],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);
    harness.set_responses(vec![reply("unexpected response")]);

    let session = harness.session.clone();
    let navigation = tokio::spawn(async move {
        session
            .navigate_tree(
                &target,
                NavigateTreeOptions {
                    summarize: true,
                    ..Default::default()
                },
            )
            .await
    });
    started.notified().await;
    let preflight: Arc<Mutex<Option<PromptDisposition>>> = Arc::default();
    let sink = preflight.clone();
    let result = harness
        .session
        .prompt(
            "prompt during summary",
            PromptOptions {
                source: Some(InputSource::Rpc),
                preflight_result: Some(Arc::new(move |result| *sink.lock() = Some(result))),
                ..Default::default()
            },
        )
        .await;
    released.notify_one();
    navigation.await.unwrap().unwrap();

    assert!(preflight.lock().is_none());
    assert!(result.unwrap_err().contains("compaction is in progress"));
    assert!(!user_texts(&harness).contains(&"prompt during summary".to_owned()));
    assert!(!entries(&harness).iter().any(|entry| {
        entry["type"] == "message"
            && entry["message"]
                .to_string()
                .contains("prompt during summary")
    }));
    assert_eq!(count_events(&harness, "agent_start"), 0);
    assert_eq!(count_events(&harness, "agent_settled"), 0);
}

async fn rejects_navigation_during(hook: &'static str) {
    let (prompt_started, prompt_released) = gate();
    let (tree_started, tree_released) = gate();
    let (ps, pr, ts, tr) = (
        prompt_started.clone(),
        prompt_released.clone(),
        tree_started.clone(),
        tree_released.clone(),
    );
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (ps, pr) = (ps.clone(), pr.clone());
            if hook == "input" {
                api.on::<InputEvent>(move |_event, _ctx| {
                    let (ps, pr) = (ps.clone(), pr.clone());
                    Box::pin(async move {
                        ps.notify_one();
                        pr.notified().await;
                        Ok(None)
                    })
                })?;
            } else {
                api.on::<BeforeAgentStartEvent>(move |_event, _ctx| {
                    let (ps, pr) = (ps.clone(), pr.clone());
                    Box::pin(async move {
                        ps.notify_one();
                        pr.notified().await;
                        Ok(None)
                    })
                })?;
            }
            let (ts, tr) = (ts.clone(), tr.clone());
            api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                let (ts, tr) = (ts.clone(), tr.clone());
                Box::pin(async move {
                    ts.notify_one();
                    tr.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);
    harness.set_responses(vec![reply("response to racing prompt")]);

    let session = harness.session.clone();
    let prompt = tokio::spawn(async move {
        session
            .prompt(
                "racing prompt",
                PromptOptions {
                    source: Some(InputSource::Rpc),
                    ..Default::default()
                },
            )
            .await
    });
    prompt_started.notified().await;
    let navigation = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await;
    prompt_released.notify_one();
    prompt.await.unwrap().unwrap();
    tree_released.notify_one();
    drop(tree_started);

    assert_eq!(navigation.unwrap_err(), RESPONDING);
    assert!(user_texts(&harness).contains(&"racing prompt".to_owned()));
    assert!(
        harness
            .session
            .messages()
            .iter()
            .any(|message| message_text(message) == "response to racing prompt")
    );
    let again = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert!(!again.cancelled);
}

#[tokio::test]
async fn rejects_navigation_during_an_awaited_input_hook() {
    rejects_navigation_during("input").await;
}

#[tokio::test]
async fn rejects_navigation_during_an_awaited_before_agent_start_hook() {
    rejects_navigation_during("before_agent_start").await;
}

#[tokio::test]
async fn allows_navigation_after_a_prompt_is_handled_during_preflight() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            api.on_sync::<InputEvent>(move |_event, _ctx| Ok(Some(InputEventResult::Handled)))?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);

    harness
        .session
        .prompt("not sent to the model", PromptOptions::default())
        .await
        .unwrap();

    let result = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert!(!result.cancelled);
}

#[tokio::test]
async fn allows_navigation_after_a_prompt_is_rejected_during_preflight() {
    let harness = create_harness(HarnessOptions {
        without_configured_auth: true,
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);

    let error = harness
        .session
        .prompt("not sent to the model", PromptOptions::default())
        .await
        .unwrap_err();

    assert!(error.contains("No API key"), "{error}");
    let result = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert!(!result.cancelled);
}

#[tokio::test]
async fn keeps_navigation_blocked_when_another_prompt_finishes_preflight_first() {
    let (started, released) = gate();
    let (hook_started, hook_released) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (started, released) = (hook_started.clone(), hook_released.clone());
            api.on::<InputEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let waiting = event.text == "waiting prompt";
                Box::pin(async move {
                    if waiting {
                        started.notify_one();
                        released.notified().await;
                    }
                    Ok(Some(InputEventResult::Handled))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);

    let session = harness.session.clone();
    let waiting = tokio::spawn(async move {
        session
            .prompt("waiting prompt", PromptOptions::default())
            .await
    });
    started.notified().await;
    harness
        .session
        .prompt("handled immediately", PromptOptions::default())
        .await
        .unwrap();
    let blocked = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await;
    released.notify_one();
    waiting.await.unwrap().unwrap();

    assert_eq!(blocked.unwrap_err(), RESPONDING);
    let result = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert!(!result.cancelled);
}

#[tokio::test]
async fn allows_a_prompt_from_session_tree_after_the_selected_context_is_installed() {
    let session_slot: Arc<Mutex<Option<pixy_core::core::agent_session::AgentSession>>> =
        Arc::default();
    let slot = session_slot.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let slot = slot.clone();
            api.on::<SessionTreeEvent>(move |_event, _ctx| {
                let session = slot.lock().clone();
                Box::pin(async move {
                    if let Some(session) = session {
                        session
                            .send_user_message(
                                pixy_core::core::extensions::MessageContent::Text(
                                    "continue on the selected branch".into(),
                                ),
                                Default::default(),
                            )
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *session_slot.lock() = Some(harness.session.clone());
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = errors.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            on_error: Some(Arc::new(move |error| sink.lock().push(error.error.clone()))),
            ..Default::default()
        })
        .await;
    let target = seed_history(&harness);
    harness.set_responses(vec![reply("continued")]);

    harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    harness.session.wait_for_idle().await;

    assert!(errors.lock().is_empty(), "{:?}", errors.lock());
    assert_eq!(
        user_texts(&harness),
        ["first prompt", "continue on the selected branch"]
    );
    assert_eq!(
        harness.session.get_last_assistant_text().as_deref(),
        Some("continued")
    );
}

#[tokio::test]
async fn does_not_clear_a_new_navigation_started_from_session_tree() {
    let (started, released) = gate();
    let next_target: Arc<Mutex<String>> = Arc::default();
    let continuation: Arc<Mutex<Option<tokio::task::JoinHandle<Option<String>>>>> = Arc::default();
    let session_slot: Arc<Mutex<Option<pixy_core::core::agent_session::AgentSession>>> =
        Arc::default();
    let (hook_started, hook_released, target_slot, task_slot, session) = (
        started.clone(),
        released.clone(),
        next_target.clone(),
        continuation.clone(),
        session_slot.clone(),
    );
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (started, released, target) = (
                hook_started.clone(),
                hook_released.clone(),
                target_slot.clone(),
            );
            api.on::<SessionBeforeTreeEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let matches = event.preparation.target_id == *target.lock();
                Box::pin(async move {
                    if matches {
                        started.notify_one();
                        released.notified().await;
                    }
                    Ok(None)
                })
            })?;
            let (target, task, session) = (target_slot.clone(), task_slot.clone(), session.clone());
            api.on_sync::<SessionTreeEvent>(move |_event, _ctx| {
                let mut task = task.lock();
                if task.is_none() {
                    let session = session.lock().clone().unwrap();
                    let target = target.lock().clone();
                    *task = Some(tokio::spawn(async move {
                        session
                            .navigate_tree(&target, NavigateTreeOptions::default())
                            .await
                            .err()
                    }));
                }
                Ok(None)
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *session_slot.lock() = Some(harness.session.clone());
    let target = seed_history(&harness);
    let next = leaf_id(&harness).unwrap();
    *next_target.lock() = next.clone();

    harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap();
    assert!(continuation.lock().is_some());
    started.notified().await;
    assert!(harness.session.is_compacting());
    let error = harness
        .session
        .prompt(
            "must wait for the second navigation",
            PromptOptions::default(),
        )
        .await
        .unwrap_err();
    assert!(error.contains("compaction is in progress"), "{error}");
    released.notify_one();
    let handle = continuation.lock().take().unwrap();
    assert_eq!(handle.await.unwrap(), None);

    assert_eq!(leaf_id(&harness), Some(next));
    assert!(!harness.session.is_compacting());
}

#[tokio::test]
async fn allows_navigation_from_an_extension_command() {
    let slot: Arc<Mutex<Option<(pixy_core::core::agent_session::AgentSession, String)>>> =
        Arc::default();
    let navigated = Arc::new(Mutex::new(false));
    let (handle, done) = (slot.clone(), navigated.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (handle, done) = (handle.clone(), done.clone());
            api.register_command(
                "rewind",
                CommandOptions {
                    description: None,
                    get_argument_completions: None,
                    handler: Arc::new(move |_| {
                        let (handle, done) = (handle.clone(), done.clone());
                        Box::pin(async move {
                            let (session, target) = handle.lock().clone().unwrap();
                            session
                                .navigate_tree(&target, NavigateTreeOptions::default())
                                .await?;
                            *done.lock() = true;
                            Ok(())
                        })
                    }),
                },
            )
        })],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);
    *slot.lock() = Some((harness.session.clone(), target.clone()));
    harness.set_responses(vec![reply("done")]);

    harness
        .session
        .prompt("/rewind", PromptOptions::default())
        .await
        .unwrap();

    assert!(*navigated.lock());
    assert_eq!(leaf_id(&harness), Some(target));
}

#[tokio::test]
async fn allows_navigation_from_an_extension_agent_settled_handler() {
    let slot: Arc<Mutex<Option<(pixy_core::core::agent_session::AgentSession, String)>>> =
        Arc::default();
    let navigated = Arc::new(Mutex::new(false));
    let (handle, done) = (slot.clone(), navigated.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (handle, done) = (handle.clone(), done.clone());
            api.on::<pixy_core::core::extensions::AgentSettledEvent>(move |_event, _ctx| {
                let (handle, done) = (handle.clone(), done.clone());
                Box::pin(async move {
                    let (session, target) = handle.lock().clone().unwrap();
                    session
                        .navigate_tree(&target, NavigateTreeOptions::default())
                        .await?;
                    *done.lock() = true;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let target = seed_history(&harness);
    *slot.lock() = Some((harness.session.clone(), target.clone()));
    harness.set_responses(vec![reply("done")]);

    harness
        .session
        .prompt("finish then rewind", PromptOptions::default())
        .await
        .unwrap();
    harness.session.wait_for_idle().await;

    assert!(*navigated.lock());
    assert_eq!(leaf_id(&harness), Some(target));
}

#[tokio::test]
async fn rejects_navigation_before_the_active_leaf_can_change_during_manual_compaction() {
    let (started, released) = gate();
    let (hook_started, hook_released) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let (started, released) = (hook_started.clone(), hook_released.clone());
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let first_kept = event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned);
                let tokens_before = event.preparation["tokensBefore"].as_u64().unwrap_or(0);
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: None,
                        compaction: Some(ExtensionCompaction {
                            summary: "summary".into(),
                            first_kept_entry_id: first_kept,
                            tokens_before,
                            details: Some(json!({})),
                            usage: None,
                        }),
                    }))
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    user_entry(&harness, "first user");
    let target = assistant_entry(&harness, "first assistant");
    user_entry(&harness, "second user");
    let original_leaf = assistant_entry(&harness, "second assistant");
    harness.session.refresh_context();

    let session = harness.session.clone();
    let compaction = tokio::spawn(async move { session.compact(None).await });
    started.notified().await;
    assert!(harness.session.is_compacting());
    let error = harness
        .session
        .navigate_tree(&target, NavigateTreeOptions::default())
        .await
        .unwrap_err();
    let leaf_during = leaf_id(&harness);
    released.notify_one();
    compaction.await.unwrap().unwrap();

    assert_eq!(error, NAVIGATING);
    assert_eq!(leaf_during, Some(original_leaf.clone()));
    let last = entries(&harness).pop().unwrap();
    assert_eq!(last["type"], "compaction");
    assert_eq!(last["parentId"], original_leaf.as_str());
    assert!(
        harness
            .session
            .messages()
            .iter()
            .any(|message| message_text(message) == "second assistant")
    );
}

#[tokio::test]
async fn rejects_a_second_navigation_while_the_first_is_waiting() {
    let (started, released) = gate();
    let (hook_started, hook_released) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let (started, released) = (hook_started.clone(), hook_released.clone());
            api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    let second_target = user_entry(&harness, "first user");
    let first_target = assistant_entry(&harness, "first assistant");
    user_entry(&harness, "second user");
    let original_leaf = assistant_entry(&harness, "second assistant");
    harness.session.refresh_context();

    let session = harness.session.clone();
    let first = tokio::spawn(async move {
        session
            .navigate_tree(&first_target, NavigateTreeOptions::default())
            .await
    });
    started.notified().await;
    let second = harness
        .session
        .navigate_tree(&second_target, NavigateTreeOptions::default())
        .await;
    assert_eq!(leaf_id(&harness), Some(original_leaf));
    released.notify_one();

    assert_eq!(second.unwrap_err(), NAVIGATING);
    first.await.unwrap().unwrap();
    assert_eq!(
        leaf_id(&harness).as_deref(),
        Some(
            harness
                .session
                .session_manager()
                .lock()
                .get_leaf_id()
                .unwrap()
        )
    );
}

#[tokio::test]
async fn rejects_navigation_without_changing_the_active_leaf_during_an_active_response() {
    let harness = create_harness(HarnessOptions::default()).await;
    let target = user_entry(&harness, "first");
    let outcome: Arc<Mutex<Option<(String, bool)>>> = Arc::default();
    let (sink, session, manager) = (
        outcome.clone(),
        harness.session.clone(),
        harness.session_manager.clone(),
    );
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |_request| {
        let (sink, session, manager, target) = (
            sink.clone(),
            session.clone(),
            manager.clone(),
            target.clone(),
        );
        Box::pin(async move {
            let active_leaf = manager.lock().get_leaf_id().map(str::to_owned);
            let error = session
                .navigate_tree(&target, NavigateTreeOptions::default())
                .await
                .unwrap_err();
            let unchanged = active_leaf.as_deref() != Some(target.as_str())
                && manager.lock().get_leaf_id().map(str::to_owned) == active_leaf;
            *sink.lock() = Some((error, unchanged));
            Ok(pixy_ai::providers::faux::faux_assistant_message(
                "response",
                Default::default(),
            ))
        })
    }))]);

    harness
        .session
        .prompt("second", PromptOptions::default())
        .await
        .unwrap();

    let (error, unchanged) = outcome.lock().clone().unwrap();
    assert_eq!(error, RESPONDING);
    assert!(unchanged);
}

enum Source {
    Command,
    Direct,
}

async fn rejects_reload_without_invalidating_active_tool(source: Source) {
    let (started, released) = gate();
    let shutdowns = Arc::new(Mutex::new(0usize));
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let counter = shutdowns.clone();
    let tool_started = started.clone();
    let tool_release = released.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let counter = counter.clone();
            api.on_sync::<SessionShutdownEvent>(move |_event, _ctx| {
                *counter.lock() += 1;
                Ok(None)
            })?;
            api.register_command(
                "reload-runtime",
                CommandOptions {
                    description: Some("Reload extensions".into()),
                    get_argument_completions: None,
                    handler: Arc::new(|(_args, ctx)| Box::pin(async move { ctx.reload().await })),
                },
            )?;
            let (started, released) = (tool_started.clone(), tool_release.clone());
            let mut tool: ToolDefinition =
                text_tool("wait_then_succeed", move |_args| -> BoxedToolFuture {
                    let (started, released) = (started.clone(), released.clone());
                    Box::pin(async move {
                        started.notify_one();
                        released.notified().await;
                        Ok(text_result("tool succeeded"))
                    })
                });
            tool.options.prompt_snippet = None;
            api.register_tool(tool)
        })],
        ..Default::default()
    })
    .await;
    let reloading = harness.session.clone();
    let sink = errors.clone();
    harness
        .session
        .bind_extensions(ExtensionBindings {
            mode: Some(ExtensionMode::Rpc),
            on_error: Some(Arc::new(move |error| sink.lock().push(error.error.clone()))),
            command_context_actions: Some(ExtensionCommandContextActions {
                reload: Some(Arc::new(move |()| {
                    let session = reloading.clone();
                    Box::pin(async move { session.reload(ReloadOptions::default()).await })
                })),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    let runner = harness.session.extension_runner();
    let provider_results: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let sink = provider_results.clone();
    harness.set_responses(vec![
        tool_calls(vec![("wait_then_succeed", json!({}))]),
        FauxResponseStep::Factory(Arc::new(move |request| {
            *sink.lock() = request
                .context
                .messages
                .iter()
                .map(|message| serde_json::to_value(message).unwrap())
                .filter(|message| message["role"] == "toolResult")
                .collect();
            Box::pin(async {
                Ok(pixy_ai::providers::faux::faux_assistant_message(
                    "done",
                    Default::default(),
                ))
            })
        })),
    ]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt("run the tool", PromptOptions::default())
            .await
    });
    started.notified().await;
    let direct = match source {
        Source::Command => {
            harness
                .session
                .prompt(
                    "/reload-runtime",
                    PromptOptions {
                        source: Some(InputSource::Rpc),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            None
        }
        Source::Direct => Some(harness.session.reload(ReloadOptions::default()).await),
    };
    released.notify_one();
    run.await.unwrap().unwrap();

    let persisted: Vec<serde_json::Value> = entries(&harness)
        .into_iter()
        .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "toolResult")
        .map(|entry| entry["message"].clone())
        .collect();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0]["isError"], false);
    assert_eq!(persisted[0]["content"][0]["text"], "tool succeeded");
    assert_eq!(*provider_results.lock(), persisted);
    match direct {
        Some(result) => {
            assert_eq!(
                result.unwrap_err(),
                "Wait for the current response to finish before reloading."
            );
            assert!(errors.lock().is_empty());
        }
        None => assert_eq!(
            *errors.lock(),
            ["Wait for the current response to finish before reloading."]
        ),
    }
    assert_eq!(*shutdowns.lock(), 0);
    assert!(Arc::ptr_eq(&harness.session.extension_runner(), &runner));
    assert!(
        runner
            .get_active_tools()
            .unwrap()
            .contains(&"wait_then_succeed".to_owned())
    );
}

#[tokio::test]
async fn rejects_command_reload_without_invalidating_an_active_tools_context() {
    rejects_reload_without_invalidating_active_tool(Source::Command).await;
}

#[tokio::test]
async fn rejects_direct_reload_without_invalidating_an_active_tools_context() {
    rejects_reload_without_invalidating_active_tool(Source::Direct).await;
}

async fn rejects_reload_during(operation: &'static str) {
    let (started, released) = gate();
    let shutdowns = Arc::new(Mutex::new(0usize));
    let counter = shutdowns.clone();
    let (hook_started, hook_released) = (started.clone(), released.clone());
    let harness = create_harness(HarnessOptions {
        settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
        extension_factories: vec![factory(move |api| {
            let counter = counter.clone();
            api.on_sync::<SessionShutdownEvent>(move |_event, _ctx| {
                *counter.lock() += 1;
                Ok(None)
            })?;
            let (started, released) = (hook_started.clone(), hook_released.clone());
            api.on::<SessionBeforeCompactEvent>(move |event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                let first_kept = event.preparation["firstKeptEntryId"]
                    .as_str()
                    .map(str::to_owned);
                let tokens_before = event.preparation["tokensBefore"].as_u64().unwrap_or(0);
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(Some(SessionBeforeCompactResult {
                        cancel: None,
                        compaction: Some(ExtensionCompaction {
                            summary: "summary".into(),
                            first_kept_entry_id: first_kept,
                            tokens_before,
                            details: None,
                            usage: None,
                        }),
                    }))
                })
            })?;
            let (started, released) = (hook_started.clone(), hook_released.clone());
            api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                let (started, released) = (started.clone(), released.clone());
                Box::pin(async move {
                    started.notify_one();
                    released.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    user_entry(&harness, "first user");
    let target = assistant_entry(&harness, "first assistant");
    user_entry(&harness, "second user");
    assistant_entry(&harness, "second assistant");
    harness.session.refresh_context();
    let runner = harness.session.extension_runner();

    let session = harness.session.clone();
    let pending = tokio::spawn(async move {
        if operation == "compaction" {
            session.compact(None).await.map(|_| ())
        } else {
            session
                .navigate_tree(&target, NavigateTreeOptions::default())
                .await
                .map(|_| ())
        }
    });
    started.notified().await;
    assert!(!harness.session.is_streaming());
    let error = harness
        .session
        .reload(ReloadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error, "Wait for compaction to finish before reloading.");
    assert_eq!(*shutdowns.lock(), 0);
    assert!(Arc::ptr_eq(&harness.session.extension_runner(), &runner));
    released.notify_one();
    pending.await.unwrap().unwrap();

    assert!(harness.session.is_idle());
}

#[tokio::test]
async fn rejects_reload_during_compaction() {
    rejects_reload_during("compaction").await;
}

#[tokio::test]
async fn rejects_reload_during_tree_navigation() {
    rejects_reload_during("tree navigation").await;
}

#[tokio::test]
async fn still_reloads_and_replaces_the_runner_when_idle() {
    let shutdowns = Arc::new(Mutex::new(0usize));
    let starts: Arc<Mutex<Vec<pixy_core::core::extensions::SessionStartReason>>> = Arc::default();
    let (counter, reasons) = (shutdowns.clone(), starts.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let counter = counter.clone();
            api.on_sync::<SessionShutdownEvent>(move |_event, _ctx| {
                *counter.lock() += 1;
                Ok(None)
            })?;
            let reasons = reasons.clone();
            api.on_sync::<SessionStartEvent>(move |event, _ctx| {
                reasons.lock().push(event.reason);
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
            on_error: Some(Arc::new(|_| {})),
            ..Default::default()
        })
        .await;
    starts.lock().clear();
    let runner = harness.session.extension_runner();

    harness
        .session
        .reload(ReloadOptions::default())
        .await
        .unwrap();

    assert_eq!(*shutdowns.lock(), 1);
    assert_eq!(
        *starts.lock(),
        [pixy_core::core::extensions::SessionStartReason::Reload]
    );
    assert!(!Arc::ptr_eq(&harness.session.extension_runner(), &runner));
    let error = runner.get_active_tools().unwrap_err();
    assert!(error.contains("stale"), "{error}");
    let _ = (AgentSessionEvent::AgentStart, Duration::ZERO);
}
