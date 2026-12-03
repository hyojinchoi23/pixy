use std::sync::{Arc, atomic::Ordering};

use parking_lot::Mutex;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxRequest, FauxResponseStep,
        faux_assistant_message, faux_text,
    },
    types::{Model, StopReason, ThinkingLevel},
};
use pixy_core::core::{
    agent_session::{AgentSessionEvent, CompactionEventReason, PromptOptions},
    extensions::{
        AgentBeforeSettleEvent, BeforeAgentStartEvent, BeforeAgentStartEventResult, BoundaryResult,
        CompactionResult as ExtensionCompaction, CustomMessage, ExtensionContext, MessageContent,
        ModelRoute, ModelRouteReason, ModelRouteRequest, ModelSelection, SessionBeforeCompactEvent,
        SessionBeforeCompactResult, SessionBoundaryDraft, VirtualModelDefinition,
    },
    virtual_models::{VIRTUAL_MODEL_STATE_ENTRY, VirtualModelStateData},
};
use serde_json::{Value, json};

use crate::agent_session_compaction::{error_reply, reply, settings};
use crate::session_support::{
    Factory, Harness, HarnessOptions, create_harness, factory, role_of, text_result, text_tool,
};

type Requests = Arc<Mutex<Vec<ModelRouteRequest>>>;
type Route =
    Arc<dyn Fn(&ModelRouteRequest, &ExtensionContext) -> Result<ModelRoute, String> + Send + Sync>;

fn find(ctx: &ExtensionContext, id: &str) -> Arc<Model> {
    ctx.with_model_registry(|registry| registry.find("faux", id))
        .unwrap()
        .unwrap()
        .model
        .clone()
}

fn pick(model: Arc<Model>, level: ThinkingLevel) -> ModelRoute {
    ModelRoute {
        selection: ModelSelection {
            model,
            thinking_level: Some(level),
        },
        state: None,
    }
}

fn default_route() -> Route {
    Arc::new(|request, ctx| {
        if request.reason == ModelRouteReason::Direct {
            return Ok(pick(find(ctx, "large"), ThinkingLevel::Low));
        }
        let sticky = request
            .failed
            .as_ref()
            .map(|(selection, _)| selection)
            .or(request.previous.as_ref());
        if request.reason != ModelRouteReason::User
            && let Some(sticky) = sticky
        {
            return Ok(pick(
                sticky.model.clone(),
                sticky.thinking_level.unwrap_or(ThinkingLevel::High),
            ));
        }
        Ok(if request.thinking_level == ThinkingLevel::High {
            pick(find(ctx, "large"), ThinkingLevel::High)
        } else {
            pick(find(ctx, "small"), ThinkingLevel::Off)
        })
    })
}

struct Routed {
    harness: Harness,
    requests: Requests,
}

impl Routed {
    fn reasons(&self) -> Vec<ModelRouteReason> {
        self.requests
            .lock()
            .iter()
            .map(|request| request.reason)
            .collect()
    }

    fn dispatched(&self) -> Vec<String> {
        self.harness
            .session
            .messages()
            .iter()
            .filter(|message| role_of(message) == "assistant")
            .map(|message| {
                let value = serde_json::to_value(message).unwrap();
                format!(
                    "{}/{}:{}",
                    value["provider"].as_str().unwrap(),
                    value["model"].as_str().unwrap(),
                    value["thinkingLevel"].as_str().unwrap_or("none")
                )
            })
            .collect()
    }

    fn compactions(&self) -> Vec<CompactionEventReason> {
        self.harness
            .events
            .lock()
            .iter()
            .filter_map(|event| match event {
                AgentSessionEvent::CompactionStart { reason } => Some(*reason),
                _ => None,
            })
            .collect()
    }
}

async fn routed(route: Route, mut options: HarnessOptions) -> Routed {
    let requests = Requests::default();
    let sink = requests.clone();
    options.models = vec![
        FauxModelDefinition {
            id: "small".into(),
            context_window: Some(1000),
            ..Default::default()
        },
        FauxModelDefinition {
            id: "large".into(),
            context_window: Some(50_000),
            max_tokens: Some(4000),
            reasoning: Some(true),
            ..Default::default()
        },
    ];
    options.tools = vec![text_tool("echo", |_args| {
        Box::pin(async { Ok(text_result("echoed")) })
    })];
    options.initial_active_tool_names = Some(vec!["echo".into()]);
    options.extension_factories.push(factory(move |api| {
        let sink = sink.clone();
        let route = route.clone();
        api.register_virtual_model(VirtualModelDefinition {
            provider: "router".into(),
            id: "auto".into(),
            name: "Auto".into(),
            input: None,
            thinking_levels: Some(vec![ThinkingLevel::Low, ThinkingLevel::High]),
            context_window: Some(1000),
            max_tokens: None,
            route: Arc::new(move |(request, ctx)| {
                sink.lock().push(request.clone());
                let result = route(&request, &ctx);
                Box::pin(async move { result })
            }),
        })
    }));
    let harness = create_harness(options).await;
    let virtual_model = harness
        .session
        .model_runtime()
        .lock()
        .get_model("router", "auto")
        .unwrap();
    harness
        .session
        .set_model(virtual_model.model.clone())
        .await
        .unwrap();
    harness.session.set_thinking_level(ThinkingLevel::High);
    Routed { harness, requests }
}

fn tool_call(text: &str) -> FauxResponseStep {
    faux_assistant_message(
        pixy_ai::providers::faux::faux_tool_call("echo", json!({"text": text}), None),
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

async fn prompt(routed: &Routed, text: &str) {
    routed
        .harness
        .session
        .prompt(text, PromptOptions::default())
        .await
        .unwrap();
}

fn retry_settings() -> pixy_core::core::settings_manager::Settings {
    settings(json!({"retry": {"enabled": true, "maxRetries": 3, "baseDelayMs": 1}}))
}

fn compaction_override(summary: &'static str) -> Factory {
    factory(move |api| {
        api.on_sync::<SessionBeforeCompactEvent>(move |event, _| {
            Ok(Some(SessionBeforeCompactResult {
                cancel: None,
                compaction: Some(ExtensionCompaction {
                    summary: summary.to_owned(),
                    first_kept_entry_id: event.preparation["firstKeptEntryId"]
                        .as_str()
                        .map(str::to_owned),
                    tokens_before: event.preparation["tokensBefore"].as_u64().unwrap_or(0),
                    details: None,
                    usage: None,
                }),
            }))
        })?;
        Ok(())
    })
}

fn hidden_message(custom_type: &str, text: &str) -> CustomMessage {
    CustomMessage {
        custom_type: custom_type.into(),
        content: MessageContent::Text(text.into()),
        display: false,
        details: None,
    }
}

#[tokio::test]
async fn routes_each_request_including_retries_while_the_selection_stays_virtual() {
    let routed = routed(
        default_route(),
        HarnessOptions {
            settings: Some(retry_settings()),
            ..Default::default()
        },
    )
    .await;
    routed.harness.set_responses(vec![
        error_reply("overloaded_error"),
        tool_call("hi"),
        reply("done"),
    ]);

    prompt(&routed, "hello").await;

    assert_eq!(
        routed.reasons(),
        [
            ModelRouteReason::User,
            ModelRouteReason::Retry,
            ModelRouteReason::Continuation
        ]
    );
    let requests = routed.requests.lock();
    assert_eq!(
        requests[1]
            .failed
            .as_ref()
            .unwrap()
            .1
            .error_message
            .as_deref(),
        Some("overloaded_error")
    );
    assert_eq!(requests[2].previous.as_ref().unwrap().model.id, "large");
    drop(requests);
    assert_eq!(routed.dispatched(), ["faux/large:high", "faux/large:high"]);
    let model = routed.harness.session.model().unwrap();
    assert_eq!(
        (model.provider.as_str(), model.id.as_str()),
        ("router", "auto")
    );
    assert_eq!(routed.harness.session.thinking_level(), ThinkingLevel::High);
    assert_eq!(
        routed
            .harness
            .session
            .get_context_usage()
            .unwrap()
            .context_window,
        50_000
    );
}

#[tokio::test]
async fn retries_the_first_request_of_a_turn_on_the_model_routed_for_that_turn() {
    let routed = routed(
        default_route(),
        HarnessOptions {
            settings: Some(retry_settings()),
            ..Default::default()
        },
    )
    .await;
    routed
        .harness
        .session
        .set_thinking_level(ThinkingLevel::Low);
    routed.harness.set_responses(vec![
        reply("easy answer"),
        error_reply("overloaded_error"),
        reply("hard answer"),
    ]);
    prompt(&routed, "easy").await;
    routed
        .harness
        .session
        .set_thinking_level(ThinkingLevel::High);

    prompt(&routed, "hard").await;

    assert_eq!(
        routed.reasons(),
        [
            ModelRouteReason::User,
            ModelRouteReason::User,
            ModelRouteReason::Retry
        ]
    );
    let requests = routed.requests.lock();
    assert_eq!(requests[2].failed.as_ref().unwrap().0.model.id, "large");
    assert_eq!(requests[2].previous.as_ref().unwrap().model.id, "small");
    drop(requests);
    assert_eq!(routed.dispatched(), ["faux/small:off", "faux/large:high"]);
}

#[tokio::test]
async fn routes_the_compact_and_retry_after_a_truncated_response_as_a_retry() {
    let routed = routed(
        default_route(),
        HarnessOptions {
            settings: Some(settings(
                json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}),
            )),
            extension_factories: vec![compaction_override("overflow compacted")],
            ..Default::default()
        },
    )
    .await;
    let later = pixy_ai::utils::event_stream::now_ms() + 10_000;
    routed.harness.set_responses(vec![
        faux_assistant_message(
            "x".repeat(64),
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::Length),
                timestamp: Some(later),
                ..Default::default()
            },
        )
        .into(),
        reply("done"),
    ]);

    prompt(&routed, &"x".repeat(5000)).await;

    assert_eq!(routed.compactions(), [CompactionEventReason::Overflow]);
    assert_eq!(
        routed.reasons(),
        [ModelRouteReason::User, ModelRouteReason::Retry]
    );
    let requests = routed.requests.lock();
    let (failed, message) = requests[1].failed.as_ref().unwrap();
    assert_eq!(failed.model.id, "large");
    assert_eq!(message.stop_reason, StopReason::Length);
}

#[tokio::test]
async fn routes_requests_after_extension_messages_as_continuations() {
    let continued = Arc::new(Mutex::new(false));
    let routed = routed(
        default_route(),
        HarnessOptions {
            extension_factories: vec![factory(move |api| {
                let continued = continued.clone();
                api.on_sync::<AgentBeforeSettleEvent>(move |_, _| {
                    let mut done = continued.lock();
                    if *done {
                        return Ok(None);
                    }
                    *done = true;
                    Ok(Some(BoundaryResult {
                        entries: Some(vec![SessionBoundaryDraft::CustomMessage(hidden_message(
                            "nudge",
                            "Keep going.",
                        ))]),
                        should_continue: Some(true),
                    }))
                })?;
                Ok(())
            })],
            ..Default::default()
        },
    )
    .await;
    routed
        .harness
        .set_responses(vec![reply("first"), reply("second")]);

    prompt(&routed, "hello").await;

    assert_eq!(
        routed.reasons(),
        [ModelRouteReason::User, ModelRouteReason::Continuation]
    );
}

#[tokio::test]
async fn routes_the_first_request_of_a_prompt_as_a_user_turn_when_extension_messages_follow_the_prompt()
 {
    let routed = routed(
        default_route(),
        HarnessOptions {
            extension_factories: vec![factory(|api| {
                api.on_sync::<BeforeAgentStartEvent>(|_, _| {
                    Ok(Some(BeforeAgentStartEventResult {
                        message: Some(hidden_message("context", "Extra context.")),
                        system_prompt: None,
                    }))
                })?;
                Ok(())
            })],
            ..Default::default()
        },
    )
    .await;
    routed
        .harness
        .set_responses(vec![reply("first"), reply("second")]);

    prompt(&routed, "hello").await;
    prompt(&routed, "again").await;

    let messages = routed.harness.session.messages();
    assert_eq!(role_of(&messages[messages.len() - 2]), "custom");
    assert_eq!(
        routed.reasons(),
        [ModelRouteReason::User, ModelRouteReason::User]
    );
}

#[tokio::test]
async fn ends_the_run_with_an_error_response_when_routing_fails_and_keeps_the_last_physical_limits()
{
    let fail = Arc::new(Mutex::new(false));
    let toggle = fail.clone();
    let inner = default_route();
    let routed = routed(
        Arc::new(move |request, ctx| {
            if *toggle.lock() {
                return Err("router unavailable".to_owned());
            }
            inner(request, ctx)
        }),
        HarnessOptions::default(),
    )
    .await;
    routed.harness.set_responses(vec![reply("answer")]);
    prompt(&routed, "hello").await;

    *fail.lock() = true;
    prompt(&routed, "again").await;

    let messages = routed.harness.session.messages();
    let last = serde_json::to_value(messages.last().unwrap()).unwrap();
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["provider"], "router");
    assert_eq!(last["model"], "auto");
    assert_eq!(last["stopReason"], "error");
    assert!(
        last["errorMessage"]
            .as_str()
            .unwrap()
            .contains("router unavailable")
    );
    assert_eq!(routed.harness.faux.state().call_count, 1);
    assert_eq!(
        routed
            .harness
            .session
            .get_context_usage()
            .unwrap()
            .context_window,
        50_000
    );
}

#[tokio::test]
async fn checks_compaction_against_the_physical_model_that_produced_the_response() {
    let routed = routed(default_route(), HarnessOptions::default()).await;
    routed
        .harness
        .set_responses(vec![reply("short answer"), reply("long answer")]);
    prompt(&routed, "hello").await;

    prompt(&routed, &"x".repeat(80_000)).await;

    assert!(routed.compactions().is_empty());
}

fn observing_reply(
    events: Arc<Mutex<Vec<AgentSessionEvent>>>,
    flag: Arc<Mutex<bool>>,
    text: &'static str,
) -> FauxResponseStep {
    FauxResponseStep::Factory(Arc::new(move |_request: FauxRequest| {
        let compacted = events
            .lock()
            .iter()
            .filter(|event| matches!(event, AgentSessionEvent::CompactionEnd { .. }))
            .count()
            == 1;
        *flag.lock() = compacted;
        Box::pin(async move {
            Ok(faux_assistant_message(
                faux_text(text),
                FauxAssistantMessageOptions::default(),
            ))
        })
    }))
}

#[tokio::test]
async fn compacts_before_a_request_routed_to_a_model_with_a_smaller_window() {
    let routed = routed(
        default_route(),
        HarnessOptions {
            settings: Some(settings(
                json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}),
            )),
            extension_factories: vec![compaction_override("compacted")],
            ..Default::default()
        },
    )
    .await;
    let compacted = Arc::new(Mutex::new(false));
    routed.harness.set_responses(vec![
        reply(&"y".repeat(8000)),
        observing_reply(
            routed.harness.events.clone(),
            compacted.clone(),
            "small answer",
        ),
    ]);
    prompt(&routed, "hello").await;
    assert!(routed.compactions().is_empty());

    routed
        .harness
        .session
        .set_thinking_level(ThinkingLevel::Low);
    prompt(&routed, "next").await;

    assert_eq!(routed.compactions(), [CompactionEventReason::Threshold]);
    assert!(*compacted.lock());
    assert_eq!(routed.dispatched().last().unwrap(), "faux/small:off");
}

#[tokio::test]
async fn compacts_between_turns_of_a_run_when_the_next_request_is_routed_to_a_smaller_window() {
    let inner = default_route();
    let routed = routed(
        Arc::new(move |request, ctx| {
            if request.reason == ModelRouteReason::Continuation {
                return Ok(pick(find(ctx, "small"), ThinkingLevel::Off));
            }
            inner(request, ctx)
        }),
        HarnessOptions {
            settings: Some(settings(
                json!({"compaction": {"keepRecentTokens": 1, "reserveTokens": 0}}),
            )),
            extension_factories: vec![compaction_override("compacted")],
            ..Default::default()
        },
    )
    .await;
    let compacted = Arc::new(Mutex::new(false));
    routed.harness.set_responses(vec![
        tool_call("hi"),
        observing_reply(
            routed.harness.events.clone(),
            compacted.clone(),
            "small answer",
        ),
    ]);

    prompt(&routed, &"x".repeat(8000)).await;

    assert_eq!(routed.compactions(), [CompactionEventReason::Threshold]);
    assert!(*compacted.lock());
    assert_eq!(routed.dispatched(), ["faux/large:high", "faux/small:off"]);
}

#[tokio::test]
async fn projects_the_session_once_per_request_under_a_virtual_selection() {
    let dir = tempfile::tempdir().unwrap();
    let environment = crate::session_support::environment(dir.path());
    let projections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner = pixy_core::core::session_manager::SessionManager::in_memory(
        &environment,
        Default::default(),
        Vec::new(),
    )
    .unwrap();
    let storage = crate::session_storage::RecordingStorage {
        inner: Box::new(inner),
        appended: Arc::default(),
        projections: projections.clone(),
        fail_kind: None,
    };
    let routed = routed(
        default_route(),
        HarnessOptions {
            session_manager: Some(pixy_core::core::session_manager::share_session(storage)),
            ..Default::default()
        },
    )
    .await;
    routed
        .harness
        .set_responses(vec![tool_call("hi"), reply("done")]);
    projections.store(0, Ordering::SeqCst);

    prompt(&routed, "hello").await;

    assert_eq!(projections.load(Ordering::SeqCst), 4);
}

fn stored_states(routed: &Routed) -> Vec<Value> {
    routed
        .harness
        .session
        .session_manager()
        .lock()
        .get_branch(None)
        .iter()
        .filter(|entry| {
            entry["type"] == "custom" && entry["customType"] == VIRTUAL_MODEL_STATE_ENTRY
        })
        .map(|entry| entry["data"].clone())
        .collect()
}

#[tokio::test]
async fn stores_router_state_on_the_branch_and_passes_it_to_later_requests() {
    let inner = default_route();
    let routed = routed(
        Arc::new(move |request, ctx| {
            let turns = request
                .state
                .as_ref()
                .and_then(|state| state["turns"].as_i64())
                .unwrap_or(0);
            let mut route = inner(request, ctx)?;
            if request.reason == ModelRouteReason::Continuation {
                route.state.clone_from(&request.state);
            } else {
                route.state = Some(json!({"turns": turns + 1}));
            }
            Ok(route)
        }),
        HarnessOptions {
            settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
            ..Default::default()
        },
    )
    .await;
    routed.harness.set_responses(vec![
        tool_call("hi"),
        reply("first"),
        reply("second"),
        reply("summary"),
        reply("summary"),
    ]);

    prompt(&routed, "one").await;
    prompt(&routed, "two").await;
    let expected = |turns: i64| {
        serde_json::to_value(VirtualModelStateData {
            provider: "router".into(),
            model_id: "auto".into(),
            state: json!({"turns": turns}),
        })
        .unwrap()
    };
    assert_eq!(stored_states(&routed), [expected(1), expected(2)]);

    routed.harness.session.compact(None).await.unwrap();

    assert_eq!(
        routed.reasons(),
        [
            ModelRouteReason::User,
            ModelRouteReason::Continuation,
            ModelRouteReason::User,
            ModelRouteReason::Direct
        ]
    );
    let states: Vec<_> = routed
        .requests
        .lock()
        .iter()
        .map(|request| request.state.clone())
        .collect();
    assert_eq!(
        states,
        [
            None,
            Some(json!({"turns": 1})),
            Some(json!({"turns": 1})),
            None
        ]
    );
    assert_eq!(stored_states(&routed).len(), 2);
}

#[tokio::test]
async fn does_not_route_compactions_that_an_extension_supplies() {
    let inner = default_route();
    let routed = routed(
        Arc::new(move |request, ctx| {
            if request.reason == ModelRouteReason::Direct {
                return Err("router unavailable".to_owned());
            }
            inner(request, ctx)
        }),
        HarnessOptions {
            settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
            extension_factories: vec![compaction_override("extension summary")],
            ..Default::default()
        },
    )
    .await;
    routed
        .harness
        .set_responses(vec![reply("first answer"), reply("second answer")]);
    prompt(&routed, "first").await;
    prompt(&routed, "second").await;

    let result = routed.harness.session.compact(None).await.unwrap();

    assert_eq!(result.summary, "extension summary");
    assert_eq!(
        routed.reasons(),
        [ModelRouteReason::User, ModelRouteReason::User]
    );
}

#[tokio::test]
async fn routes_compaction_summaries_to_the_resolved_model() {
    let routed = routed(
        default_route(),
        HarnessOptions {
            settings: Some(settings(json!({"compaction": {"keepRecentTokens": 1}}))),
            ..Default::default()
        },
    )
    .await;
    let summaries = Arc::new(Mutex::new(Vec::new()));
    let summary = |sink: Arc<Mutex<Vec<String>>>| {
        FauxResponseStep::Factory(Arc::new(move |request: FauxRequest| {
            let reasoning = request.options.reasoning.map_or("off", |level| {
                pixy_core::core::virtual_models::thinking_level_name(level)
            });
            sink.lock()
                .push(format!("{}:{reasoning}", request.model.id));
            Box::pin(async {
                Ok(faux_assistant_message(
                    faux_text("summary"),
                    FauxAssistantMessageOptions::default(),
                ))
            })
        }))
    };
    routed.harness.set_responses(vec![
        reply("first answer"),
        reply("second answer"),
        summary(summaries.clone()),
        summary(summaries.clone()),
    ]);
    prompt(&routed, "first").await;
    prompt(&routed, "second").await;

    let result = routed.harness.session.compact(None).await.unwrap();

    assert!(result.summary.contains("summary"));
    assert_eq!(
        routed.reasons(),
        [
            ModelRouteReason::User,
            ModelRouteReason::User,
            ModelRouteReason::Direct
        ]
    );
    assert_eq!(*summaries.lock(), ["large:low", "large:low"]);
}

#[tokio::test]
async fn stops_before_the_physical_model_when_the_router_state_cannot_be_stored() {
    let dir = tempfile::tempdir().unwrap();
    let environment = crate::session_support::environment(dir.path());
    let inner = pixy_core::core::session_manager::SessionManager::in_memory(
        &environment,
        Default::default(),
        Vec::new(),
    )
    .unwrap();
    let storage = crate::session_storage::RecordingStorage {
        inner: Box::new(inner),
        appended: Arc::default(),
        projections: Arc::default(),
        fail_kind: Some("custom".into()),
    };
    let inner_route = default_route();
    let routed = routed(
        Arc::new(move |request, ctx| {
            let mut route = inner_route(request, ctx)?;
            route.state = Some(json!({"turns": 1}));
            Ok(route)
        }),
        HarnessOptions {
            session_manager: Some(pixy_core::core::session_manager::share_session(storage)),
            ..Default::default()
        },
    )
    .await;
    routed.harness.set_responses(vec![reply("never sent")]);

    prompt(&routed, "hello").await;

    assert_eq!(routed.harness.faux.state().call_count, 0);
    let messages = routed.harness.session.messages();
    let last = serde_json::to_value(messages.last().unwrap()).unwrap();
    assert_eq!(last["stopReason"], "error");
}
