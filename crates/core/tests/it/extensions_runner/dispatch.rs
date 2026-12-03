use super::*;
use pixy_agent::types::AgentToolResult;
use pixy_ai::types::{InputContent, ProviderHeaders};
use pixy_core::core::{messages::AgentMessage, session_manager::ProjectedSessionEntry};
use serde_json::{Value, json};

#[tokio::test]
async fn continues_past_undecided_project_trust_handlers() {
    let runner = runner();
    for (path, trusted) in [
        ("undecided.ts", ProjectTrustDecision::Undecided),
        ("decided.ts", ProjectTrustDecision::No),
        ("later.ts", ProjectTrustDecision::Yes),
    ] {
        runner
            .register_extension(path, |api| {
                api.on_sync::<ProjectTrustEvent>(move |_, ctx| {
                    assert_eq!(ctx.mode, ExtensionMode::Tui);
                    assert!(!ctx.has_ui());
                    Ok(Some(ProjectTrustEventResult {
                        trusted,
                        remember: Some(true),
                    }))
                })?;
                Ok(())
            })
            .unwrap();
    }
    let context = ProjectTrustContext {
        cwd: "/work".into(),
        mode: ExtensionMode::Tui,
        ui: None,
    };
    let (result, errors) = emit_project_trust_event(
        &runner,
        ProjectTrustEvent {
            cwd: "/work".into(),
        },
        &context,
    )
    .await;
    assert_eq!(
        result,
        Some(ProjectTrustEventResult {
            trusted: ProjectTrustDecision::No,
            remember: Some(true)
        })
    );
    assert!(errors.is_empty());
}

#[tokio::test]
async fn calls_error_listeners_when_handler_throws() {
    let runner = runner();
    runner
        .register_extension("throws.ts", |api| {
            api.on::<ContextEvent>(|_, _| Box::pin(async { Err("Handler error!".into()) }))?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    runner.emit_context(Vec::new()).await;
    assert_eq!(
        *errors.lock(),
        [ExtensionError {
            extension_path: "throws.ts".into(),
            event: "context".into(),
            error: "Handler error!".into(),
        }]
    );
}

fn bash(command: &str) -> UserBashEvent {
    UserBashEvent {
        command: command.into(),
        exclude_from_context: false,
        cwd: "/work".into(),
    }
}

#[tokio::test]
async fn fails_closed_when_a_user_bash_handler_throws() {
    let runner = runner();
    runner
        .register_extension("throws.ts", |api| {
            api.on::<UserBashEvent>(|_, _| Box::pin(async { Err("Routing failed".into()) }))?;
            api.on_sync::<UserBashEvent>(|_, _| panic!("A failed handler must stop dispatch"))?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    assert!(
        matches!(runner.emit_user_bash(bash("pwd")).await, Err(error) if error == "Routing failed")
    );
    assert_eq!(
        *errors.lock(),
        [ExtensionError {
            extension_path: "throws.ts".into(),
            event: "user_bash".into(),
            error: "Routing failed".into(),
        }]
    );
}

fn bash_operations() -> BashOperations {
    BashOperations {
        exec: Arc::new(|_| Box::pin(async { Ok(Some(0)) })),
    }
}

async fn assert_invalid_bash_result(value: Value, operations: Option<BashOperations>) {
    let runner = runner();
    runner
        .register_extension("invalid-result.ts", |api| {
            api.on_sync::<UserBashEvent>(move |_, _| {
                UserBashEventResult::from_value(&value, operations.clone()).map(Some)
            })?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    assert!(
        matches!(runner.emit_user_bash(bash("pwd")).await, Err(error) if error.contains("Invalid user_bash handler result"))
    );
    let errors = errors.lock();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].event, "user_bash");
    assert!(errors[0].error.contains("Invalid user_bash handler result"));
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_an_empty_object() {
    assert_invalid_bash_result(json!({}), None).await;
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_null_operations() {
    assert_invalid_bash_result(json!({"operations":null}), None).await;
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_operations_without_exec() {
    assert_invalid_bash_result(json!({"operations":{}}), None).await;
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_a_null_result() {
    assert_invalid_bash_result(json!({"result":null}), None).await;
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_an_incomplete_result() {
    assert_invalid_bash_result(json!({"result":{"output":"handled"}}), None).await;
}

#[tokio::test]
async fn fails_closed_when_user_bash_returns_operations_and_a_result() {
    assert_invalid_bash_result(json!({
        "operations": {}, "result":{"output":"handled","exitCode":0,"cancelled":false,"truncated":false}
    }), Some(bash_operations())).await;
}

#[tokio::test]
async fn accepts_valid_user_bash_operations_and_result_overrides() {
    let runner = runner();
    runner
        .register_extension("valid-results.ts", |api| {
            api.on_sync::<UserBashEvent>(|event, _| {
                if event.command == "operations" {
                    UserBashEventResult::from_value(
                        &json!({"operations":{}}),
                        Some(bash_operations()),
                    )
                    .map(Some)
                } else {
                    UserBashEventResult::from_value(&json!({
                    "result":{"output":"handled","exitCode":0,"cancelled":false,"truncated":false}
                }), None).map(Some)
                }
            })?;
            Ok(())
        })
        .unwrap();
    let Some(UserBashEventResult::Operations(operations)) =
        runner.emit_user_bash(bash("operations")).await.unwrap()
    else {
        panic!("Expected operations override");
    };
    assert_eq!(
        (operations.exec)(BashRequest {
            command: "operations".into(),
            cwd: "/work".into(),
            signal: None,
            on_data: Arc::new(|_| {}),
        })
        .await
        .unwrap(),
        Some(0)
    );
    let Some(UserBashEventResult::Result(result)) =
        runner.emit_user_bash(bash("result")).await.unwrap()
    else {
        panic!("Expected result override");
    };
    assert_eq!(
        result,
        BashResult {
            output: "handled".into(),
            exit_code: Some(0.0),
            cancelled: false,
            truncated: false,
            full_output_path: None,
            full_output_error: None,
        }
    );
}

#[tokio::test]
async fn keeps_context_system_prompt_in_sync_with_chained_updates() {
    let runner = runner();
    for suffix in ["first", "second"] {
        runner
            .register_extension(suffix, |api| {
                api.on_sync::<BeforeAgentStartEvent>(move |event, ctx| {
                    let prompt = ctx.get_system_prompt()?;
                    assert_eq!(event.prompt.render(), prompt);
                    Ok(Some(BeforeAgentStartEventResult {
                        system_prompt: Some(format!("{prompt}\n{suffix}")),
                        message: None,
                    }))
                })?;
                Ok(())
            })
            .unwrap();
    }
    let errors = errors(&runner);
    runner.bind_core(CoreBindings::default()).await.unwrap();
    let render: SystemPromptRenderer = Arc::new(|options| {
        format!(
            "{}\nCurrent working directory: {}",
            options.custom_prompt.as_deref().unwrap_or_default(),
            options.cwd.display()
        )
    });
    let chained = runner
        .emit_before_agent_start(
            BeforeAgentStartTrigger::User {
                prompt: "hello".into(),
                images: None,
            },
            SystemPromptOptions {
                custom_prompt: Some("base".into()),
                ..SystemPromptOptions::for_cwd("/work")
            },
            render,
        )
        .await;
    assert!(errors.lock().is_empty());
    assert!(chained.messages.is_empty());
    let prompt = chained.system_prompt_options.force_system_prompt.unwrap();
    assert!(prompt.starts_with("base"));
    assert!(prompt.ends_with("\nfirst\nsecond"));
}

fn boundary() -> AgentBeforeSettleEvent {
    AgentBeforeSettleEvent {
        proposal: BoundaryProposal::default(),
        outcome: AgentActivityOutcome::Completed,
    }
}

fn draft(custom_type: &str, data: Option<Value>) -> SessionBoundaryDraft {
    SessionBoundaryDraft::Custom {
        custom_type: custom_type.into(),
        data,
    }
}

#[tokio::test]
async fn chains_shared_draft_proposals_and_preserves_omitted_result_fields() {
    let runner = runner();
    let observations = Arc::new(Mutex::new(Vec::new()));
    for name in ["first", "second"] {
        runner
            .register_extension(name, |api| {
                let observations = observations.clone();
                api.on_sync::<AgentBeforeSettleEvent>(move |event, _| {
                    observations.lock().push((
                        event.proposal.entries.len(),
                        event.proposal.should_continue,
                        event.proposal.context.context_entries.len(),
                    ));
                    if name == "first" {
                        event.proposal.entries.push(draft("first", Some(json!(1))));
                        Ok(Some(BoundaryResult {
                            entries: None,
                            should_continue: Some(true),
                        }))
                    } else {
                        Ok(Some(BoundaryResult {
                            entries: Some(Vec::new()),
                            should_continue: None,
                        }))
                    }
                })?;
                Ok(())
            })
            .unwrap();
    }
    let result = runner.emit_boundary(boundary(), |entries| Box::pin(async move {
        Ok(BoundaryContextPreview {
            context_entries: entries.iter().enumerate().map(|(index, _)| ProjectedSessionEntry {
                source_entry: Arc::new(json!({
                    "type":"custom", "id":format!("draft-{index}"), "parentId":null, "timestamp":"", "customType":"custom"
                })),
                messages: Vec::new(),
            }).collect(),
            ..Default::default()
        })
    })).await.unwrap();
    assert_eq!(*observations.lock(), [(0, false, 0), (1, true, 1)]);
    assert!(result.proposal.entries.is_empty());
    assert!(result.proposal.should_continue);
}

#[tokio::test]
async fn reports_invalid_boundary_previews_and_lets_later_handlers_repair_the_proposal() {
    let runner = runner();
    runner
        .register_extension("<inline:invalid>", |api| {
            api.on_sync::<AgentBeforeSettleEvent>(|_, _| {
                Ok(Some(BoundaryResult {
                    entries: Some(vec![SessionBoundaryDraft::ContextEdit {
                        target_id: "missing".into(),
                        replacement: Value::Null,
                    }]),
                    should_continue: None,
                }))
            })?;
            Ok(())
        })
        .unwrap();
    let second_ran = Arc::new(Mutex::new(false));
    runner
        .register_extension("<inline:repair>", |api| {
            let second_ran = second_ran.clone();
            api.on_sync::<AgentBeforeSettleEvent>(move |event, _| {
                *second_ran.lock() = true;
                assert_eq!(event.proposal.entries.len(), 1);
                Ok(Some(BoundaryResult {
                    entries: Some(Vec::new()),
                    should_continue: None,
                }))
            })?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    let result = runner
        .emit_boundary(boundary(), |entries| {
            Box::pin(async move {
                if entries
                    .iter()
                    .any(|entry| matches!(entry, SessionBoundaryDraft::ContextEdit { .. }))
                {
                    return Err("Entry missing not found".into());
                }
                Ok(BoundaryContextPreview::default())
            })
        })
        .await
        .unwrap();
    assert!(*second_ran.lock());
    assert_eq!(
        errors.lock()[0].error,
        "Invalid boundary entries: Entry missing not found"
    );
    assert!(result.proposal.entries.is_empty());
    assert!(result.valid);
}

#[tokio::test]
async fn keeps_shared_mutations_made_before_a_handler_throws() {
    let runner = runner();
    runner
        .register_extension("plugin", |api| {
            api.on_sync::<AgentBeforeSettleEvent>(|event, _| {
                event.proposal.entries.push(draft("kept", None));
                Err("boundary failed".into())
            })?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    let result = runner
        .emit_boundary(boundary(), |_| {
            Box::pin(async { Ok(BoundaryContextPreview::default()) })
        })
        .await
        .unwrap();
    assert!(
        matches!(result.proposal.entries.as_slice(), [SessionBoundaryDraft::Custom { custom_type, .. }] if custom_type == "kept")
    );
    assert_eq!(
        errors
            .lock()
            .iter()
            .map(|error| error.error.as_str())
            .collect::<Vec<_>>(),
        ["boundary failed"]
    );
}

fn tool_result(call_id: &str) -> ToolResultEvent {
    ToolResultEvent {
        call: ToolInvocation {
            tool_call_id: call_id.into(),
            tool_name: "my_tool".into(),
            parent_tool_call_id: None,
        },
        input: Default::default(),
        result: AgentToolResult {
            content: Some(vec![InputContent::Text("base".into())]),
            details: Some(json!({"initial":true})),
            is_error: Some(false),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn chains_content_modifications_across_tool_result_handlers() {
    let runner = runner();
    for suffix in ["ext1", "ext2"] {
        runner
            .register_extension(suffix, |api| {
                api.on_sync::<ToolResultEvent>(move |event, _| {
                    let mut content = event.result.content.clone().unwrap();
                    content.push(InputContent::Text(suffix.into()));
                    Ok(Some(ToolResultEventResult {
                        content: Some(content),
                        ..Default::default()
                    }))
                })?;
                Ok(())
            })
            .unwrap();
    }
    let result = runner
        .emit_tool_result(tool_result("call-1"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result.content.unwrap()).unwrap(),
        json!([
            {"type":"text","text":"base"}, {"type":"text","text":"ext1"}, {"type":"text","text":"ext2"}
        ])
    );
}

#[tokio::test]
async fn preserves_previous_tool_result_modifications_across_partial_patches() {
    let runner = runner();
    runner
        .register_extension("first", |api| {
            api.on_sync::<ToolResultEvent>(|_, _| {
                Ok(Some(ToolResultEventResult {
                    content: Some(vec![InputContent::Text("first".into())]),
                    details: Some(json!({"source":"ext1"})),
                    ..Default::default()
                }))
            })?;
            Ok(())
        })
        .unwrap();
    runner
        .register_extension("second", |api| {
            api.on_sync::<ToolResultEvent>(|_, _| {
                Ok(Some(ToolResultEventResult {
                    is_error: Some(true),
                    ..Default::default()
                }))
            })?;
            Ok(())
        })
        .unwrap();
    let mut event = tool_result("call-2");
    event.result.structured_content = Some(json!({"stale":true}));
    let result = runner.emit_tool_result(event).await.unwrap();
    assert_eq!(
        serde_json::to_value(result.content.unwrap()).unwrap(),
        json!([{"type":"text","text":"first"}])
    );
    assert_eq!(result.details, Some(json!({"source":"ext1"})));
    assert_eq!(result.is_error, Some(true));
    assert!(result.structured_content.is_none());
    assert!(result.usage.is_none());
}

fn agent_end() -> AgentEndEvent {
    AgentEndEvent {
        messages: Vec::<AgentMessage>::new(),
    }
}

fn record(
    calls: &Arc<Mutex<Vec<&'static str>>>,
    name: &'static str,
) -> impl Fn(&mut AgentEndEvent, &ExtensionContext) -> ExtensionResult<Option<()>>
+ use<>
+ Send
+ Sync
+ 'static {
    let calls = calls.clone();
    move |_, _| {
        calls.lock().push(name);
        Ok(None)
    }
}

#[tokio::test]
async fn allows_self_removal_without_skipping_neighboring_handlers() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    runner
        .register_extension("plugin", |api| {
            let own = Arc::new(Mutex::new(None::<Subscription>));
            let remove = own.clone();
            let record_a = record(&calls, "A");
            *own.lock() = Some(api.on_sync::<AgentEndEvent>(move |event, ctx| {
                record_a(event, ctx)?;
                remove.lock().as_ref().unwrap().unsubscribe();
                Ok(None)
            })?);
            api.on_sync::<AgentEndEvent>(record(&calls, "B"))?;
            Ok(())
        })
        .unwrap();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B"]);
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B", "B"]);
}

#[tokio::test]
async fn removes_duplicate_registrations_independently_and_cleans_up_the_last_handler() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut subscriptions = Vec::new();
    runner
        .register_extension("plugin", |api| {
            let shared = Arc::new(record(&calls, "shared"));
            let first = shared.clone();
            subscriptions.push(api.on_sync::<AgentEndEvent>(move |event, ctx| first(event, ctx))?);
            subscriptions.push(api.on_sync::<AgentEndEvent>(record(&calls, "B"))?);
            subscriptions.push(api.on_sync::<AgentEndEvent>(move |event, ctx| shared(event, ctx))?);
            Ok(())
        })
        .unwrap();

    subscriptions[2].unsubscribe();
    subscriptions[2].unsubscribe();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["shared", "B"]);
    subscriptions[0].unsubscribe();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["shared", "B", "B"]);
    subscriptions[1].unsubscribe();
    assert!(!runner.has_handlers::<AgentEndEvent>());
}

#[tokio::test]
async fn keeps_removed_pending_handlers_in_the_current_dispatch() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    runner
        .register_extension("plugin", |api| {
            let pending = Arc::new(Mutex::new(None::<Subscription>));
            let stop_b = pending.clone();
            let record_a = record(&calls, "A");
            api.on_sync::<AgentEndEvent>(move |event, ctx| {
                record_a(event, ctx)?;
                stop_b.lock().as_ref().unwrap().unsubscribe();
                Ok(None)
            })?;
            *pending.lock() = Some(api.on_sync::<AgentEndEvent>(record(&calls, "B"))?);
            api.on_sync::<AgentEndEvent>(record(&calls, "C"))?;
            Ok(())
        })
        .unwrap();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B", "C"]);
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B", "C", "A", "C"]);
}

#[tokio::test]
async fn defers_registrations_made_during_dispatch_until_the_next_dispatch() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    runner
        .register_extension("plugin", |api| {
            let active = api.clone();
            let captured = calls.clone();
            api.on_sync::<AgentEndEvent>(move |_, _| {
                captured.lock().push("A");
                active.on_sync::<AgentEndEvent>(record(&captured, "C"))?;
                Ok(None)
            })?;
            api.on_sync::<AgentEndEvent>(record(&calls, "B"))?;
            Ok(())
        })
        .unwrap();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B"]);
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "B", "A", "B", "C"]);
}

#[tokio::test]
async fn uses_a_fresh_handler_list_for_nested_dispatches() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    runner
        .register_extension("plugin", |api| {
            let subscriptions = Arc::new(Mutex::new(Vec::<Subscription>::new()));
            let captured = calls.clone();
            let active = api.clone();
            let stop = subscriptions.clone();
            let a = api.on::<AgentEndEvent>(move |_, ctx| {
                captured.lock().push("A");
                for subscription in stop.lock().iter() {
                    subscription.unsubscribe();
                }
                let result = active.on_sync::<AgentEndEvent>(record(&captured, "C"));
                Box::pin(async move {
                    result?;
                    ctx.emit(agent_end()).await?;
                    Ok(None)
                })
            })?;
            let b = api.on_sync::<AgentEndEvent>(record(&calls, "B"))?;
            subscriptions.lock().extend([a, b]);
            Ok(())
        })
        .unwrap();
    runner.emit(agent_end()).await;
    assert_eq!(*calls.lock(), ["A", "C", "B"]);
}

#[test]
fn returns_true_when_handlers_exist_for_event_type() {
    let runner = runner();
    runner
        .register_extension("handler.ts", |api| {
            api.on_sync::<ToolCallEvent>(|_, _| Ok(None))?;
            Ok(())
        })
        .unwrap();
    assert!(runner.has_handlers::<ToolCallEvent>());
    assert!(!runner.has_handlers::<AgentEndEvent>());
}

#[tokio::test]
async fn lets_a_handler_mutate_headers_in_place_and_preserves_existing_headers() {
    let runner = runner();
    runner
        .register_extension("headers.ts", |api| {
            api.on_sync::<BeforeProviderHeadersEvent>(|event, _| {
                event
                    .headers
                    .insert("X-Turn-Index".into(), Some("3".into()));
                Ok(None)
            })?;
            Ok(())
        })
        .unwrap();

    assert!(runner.has_handlers::<BeforeProviderHeadersEvent>());
    let headers = runner
        .emit_before_provider_headers(ProviderHeaders::from([(
            "User-Agent".into(),
            Some("kimchi/1.0".into()),
        )]))
        .await;
    assert_eq!(headers["X-Turn-Index"].as_deref(), Some("3"));
    assert_eq!(headers["User-Agent"].as_deref(), Some("kimchi/1.0"));
}

#[tokio::test]
async fn isolates_a_throwing_header_handler_and_still_applies_the_others() {
    let runner = runner();
    runner
        .register_extension("a-throwing.ts", |api| {
            api.on_sync::<BeforeProviderHeadersEvent>(|event, _| {
                event.headers.insert("X-Touched".into(), None);
                Err("header handler boom".into())
            })?;
            Ok(())
        })
        .unwrap();
    runner
        .register_extension("b-good.ts", |api| {
            api.on_sync::<BeforeProviderHeadersEvent>(|event, _| {
                event.headers.insert("X-Good".into(), Some("yes".into()));
                Ok(None)
            })?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    let headers = runner
        .emit_before_provider_headers(ProviderHeaders::from([(
            "User-Agent".into(),
            Some("x".into()),
        )]))
        .await;
    assert_eq!(headers["X-Good"].as_deref(), Some("yes"));
    assert_eq!(headers["User-Agent"].as_deref(), Some("x"));
    assert!(headers["X-Touched"].is_none());
    assert_eq!(
        *errors.lock(),
        [ExtensionError {
            extension_path: "a-throwing.ts".into(),
            event: "before_provider_headers".into(),
            error: "header handler boom".into(),
        }]
    );
}

#[tokio::test]
async fn context_edits_replay_system_patches_before_context_with_system() {
    let runner = runner();
    runner
        .register_extension("conversation", |api| {
            api.on_sync::<ContextEvent>(|event, _| {
                assert_eq!(event.messages.len(), 2);
                assert!(
                    event
                        .messages
                        .iter()
                        .all(|message| message["role"] == "user")
                );
                event.messages.remove(0);
                Ok(None)
            })?;
            api.on_sync::<ContextWithSystemEvent>(|event, _| {
                assert_eq!(
                    *event.messages[0],
                    json!({
                        "role": "system", "content": "base\n\nextra", "timestamp": 1,
                        "sections": {"keep": "updated"},
                        "toolsAdded": [{"name":"new"}]
                    })
                );
                event.messages.remove(0);
                Ok(None)
            })?;
            Ok(())
        })
        .unwrap();
    let errors = errors(&runner);
    let messages = [
        json!({"role":"system","content":"base","timestamp":1,"sections":{"keep":"old","drop":"old"},"toolsAdded":[{"name":"old"}]}),
        json!({"role":"user","content":"earlier","timestamp":2}),
        json!({"role":"system","content":"extra","timestamp":3,"sections":{"keep":"updated","drop":null},"toolsRemoved":[{"name":"old"}],"toolsAdded":[{"name":"new"}]}),
        json!({"role":"user","content":"later","timestamp":4}),
    ].map(AgentMessage::new).to_vec();
    let result = runner.emit_context(messages).await;
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["content"], "later");
    assert_eq!(errors.lock()[0].event, "context_with_system");
    assert!(
        errors.lock()[0]
            .error
            .starts_with("Handler removed the leading system message")
    );
}
