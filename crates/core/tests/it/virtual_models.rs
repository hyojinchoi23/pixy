use std::{fs, sync::Arc};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    models::get_supported_thinking_levels,
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, FauxProviderHandle, FauxRequest,
        FauxResponseStep, RegisterFauxProviderOptions, faux_assistant_message, faux_provider,
        faux_text,
    },
    types::{
        InputModality, Message, Model, SimpleStreamOptions, ThinkingLevel, TranscriptContext,
        UserMessage,
    },
};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::{AgentSession, PromptOptions},
        extensions::{
            ModelRoute, ModelRouteReason, ModelRouteRequest, ModelSelection, VirtualModelDefinition,
        },
        messages::AgentMessage as CoreMessage,
        model_runtime::{
            CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ResolveModelOptions, VirtualRoute,
        },
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{
            NewSessionOptions, SessionEntry, SessionManager, SessionStorage, share_session,
        },
        virtual_models::get_branch_selection,
    },
};
use pixy_identity::{EXTENSION_VIRTUAL_MODEL_API, SESSION_VIRTUAL_MODEL_STATE};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::session_support::provider_config_for;

type Requests = Arc<Mutex<Vec<ModelRouteRequest>>>;
type Seen = Arc<Mutex<Vec<(Option<String>, bool)>>>;

fn environment(temp: &std::path::Path) -> SessionEnvironment {
    SessionEnvironment::new(temp.join("project"), temp, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

fn faux_models() -> Vec<FauxModelDefinition> {
    vec![
        FauxModelDefinition {
            id: "small".into(),
            context_window: Some(1000),
            max_tokens: Some(100),
            input: Some(vec![InputModality::Text]),
            ..Default::default()
        },
        FauxModelDefinition {
            id: "large".into(),
            context_window: Some(50_000),
            max_tokens: Some(5000),
            input: Some(vec![InputModality::Text, InputModality::Image]),
            reasoning: Some(true),
            ..Default::default()
        },
    ]
}

struct Fixture {
    _dir: TempDir,
    environment: SessionEnvironment,
    runtime: ModelRuntime,
    faux: FauxProviderHandle,
    requests: Requests,
    definition: VirtualModelDefinition,
    small: Arc<Model>,
    large: Arc<Model>,
}

fn unused_route() -> pixy_agent::types::AsyncCallback<
    (
        ModelRouteRequest,
        pixy_core::core::extensions::ExtensionContext,
    ),
    Result<ModelRoute, String>,
> {
    Arc::new(|_| Box::pin(async { Err("unused".to_owned()) }))
}

fn definition(provider: &str, id: &str, name: &str) -> VirtualModelDefinition {
    VirtualModelDefinition {
        provider: provider.into(),
        id: id.into(),
        name: name.into(),
        input: None,
        thinking_levels: Some(vec![ThinkingLevel::Low, ThinkingLevel::High]),
        context_window: None,
        max_tokens: None,
        route: unused_route(),
    }
}

fn selection(model: &Arc<Model>, level: ThinkingLevel) -> ModelRoute {
    ModelRoute {
        selection: ModelSelection {
            model: model.clone(),
            thinking_level: Some(level),
        },
        state: None,
    }
}

fn recording_route(requests: &Requests, small: &Arc<Model>, large: &Arc<Model>) -> VirtualRoute {
    let requests = requests.clone();
    let small = small.clone();
    let large = large.clone();
    Arc::new(move |request: ModelRouteRequest| {
        let target = if request.thinking_level == ThinkingLevel::High {
            large.clone()
        } else {
            small.clone()
        };
        requests.lock().push(request);
        Box::pin(async move { Ok(selection(&target, ThinkingLevel::High)) })
    })
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let environment = environment(dir.path());
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(crate::support::storage([])),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let faux = faux_provider(RegisterFauxProviderOptions {
        models: faux_models(),
        ..Default::default()
    });
    faux.set_responses(Vec::new());
    runtime
        .register_provider("faux", provider_config_for(&faux))
        .unwrap();
    runtime.set_runtime_api_key("faux", "faux-key".into());
    let small = runtime.get_model("faux", "small").unwrap().model.clone();
    let large = runtime.get_model("faux", "large").unwrap().model.clone();
    let requests = Requests::default();
    let definition = definition("router", "auto", "Auto");
    runtime
        .register_virtual_model(&definition, recording_route(&requests, &small, &large))
        .unwrap();
    Fixture {
        _dir: dir,
        environment,
        runtime,
        faux,
        requests,
        definition,
        small,
        large,
    }
}

fn assistant_from(model: &Model, text: &str) -> CoreMessage {
    let mut message = faux_assistant_message(text, FauxAssistantMessageOptions::default());
    message.api = model.api.clone();
    message.provider = model.provider.clone();
    message.model = model.id.clone();
    CoreMessage::from_ai(&Message::Assistant(Arc::new(message))).unwrap()
}

fn with_fields(message: CoreMessage, fields: Value) -> CoreMessage {
    let mut value = message.into_value();
    value
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    CoreMessage::new(value)
}

fn user(text: &str, timestamp: i64) -> CoreMessage {
    CoreMessage::new(json!({"role": "user", "content": text, "timestamp": timestamp}))
}

fn options(reason: ModelRouteReason, level: ThinkingLevel) -> ResolveModelOptions {
    ResolveModelOptions {
        reason,
        thinking_level: level,
        failed: None,
        state: None,
        signal: None,
    }
}

fn select(
    fixture: &Fixture,
    build: impl FnOnce(&mut SessionManager),
) -> (Option<(String, String)>, Vec<String>) {
    let mut manager = SessionManager::in_memory(
        &fixture.environment,
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    build(&mut manager);
    let lookups = Mutex::new(Vec::new());
    let selection = get_branch_selection(&manager.get_branch(None), &|provider, model_id| {
        lookups.lock().push(format!("{provider}/{model_id}"));
        fixture
            .runtime
            .get_model(provider, model_id)
            .map(|configured| configured.model.clone())
    });
    (selection, lookups.into_inner())
}

#[tokio::test]
async fn looks_up_only_the_last_model_change() {
    let fixture = fixture().await;
    let (physical, lookups) = select(&fixture, |manager| {
        manager
            .append_model_change(&fixture.small.provider, &fixture.small.id)
            .unwrap();
        for _ in 0..100 {
            manager
                .append_message(assistant_from(&fixture.large, "ok"))
                .unwrap();
        }
    });
    assert_eq!(physical, Some(("faux".into(), "large".into())));
    assert_eq!(lookups, ["faux/small"]);

    let (routed, lookups) = select(&fixture, |manager| {
        manager
            .append_model_change(&fixture.small.provider, &fixture.small.id)
            .unwrap();
        manager
            .append_message(assistant_from(&fixture.small, "ok"))
            .unwrap();
        manager.append_model_change("router", "auto").unwrap();
        for _ in 0..100 {
            manager
                .append_message(assistant_from(&fixture.large, "ok"))
                .unwrap();
        }
    });
    assert_eq!(routed, Some(("router".into(), "auto".into())));
    assert_eq!(lookups, ["router/auto"]);
}

#[tokio::test]
async fn uses_the_last_model_change_without_responses_after_it() {
    let fixture = fixture().await;
    let (selection, lookups) = select(&fixture, |manager| {
        manager.append_model_change("router", "auto").unwrap();
        manager
            .append_message(assistant_from(&fixture.small, "ok"))
            .unwrap();
        manager.append_model_change("faux", "small").unwrap();
    });
    assert_eq!(selection, Some(("faux".into(), "small".into())));
    assert!(lookups.is_empty());
}

#[tokio::test]
async fn keeps_an_unknown_recorded_model_when_the_api_is_also_unknown() {
    let fixture = fixture().await;
    for api in ["unknown", "openai-completions"] {
        let expected = Some(("unknown".into(), "unknown".into()));
        let (selection, _) = select(&fixture, |manager| {
            manager
                .append_message(with_fields(
                    assistant_from(&fixture.small, ""),
                    json!({"provider": "unknown", "model": "unknown", "api": api}),
                ))
                .unwrap();
            let projected = manager.build_session_context().model;
            assert_eq!(
                projected.map(|model| (model.provider, model.model_id)),
                expected
            );
        });
        assert_eq!(selection, expected);
    }
}

#[tokio::test]
async fn uses_the_latest_physical_response_without_a_model_change() {
    let fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let (selection, lookups) = select(&fixture, |manager| {
        manager
            .append_message(assistant_from(&fixture.small, "ok"))
            .unwrap();
        manager
            .append_message(assistant_from(&fixture.large, "ok"))
            .unwrap();
        manager
            .append_message(with_fields(
                assistant_from(&virtual_model, ""),
                json!({"stopReason": "error"}),
            ))
            .unwrap();
    });
    assert_eq!(selection, Some(("faux".into(), "large".into())));
    assert!(lookups.is_empty());
}

#[tokio::test]
async fn lists_a_virtual_model_and_routes_it_to_a_physical_model_with_a_clamped_thinking_level() {
    let fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    assert_eq!(virtual_model.provider, "router");
    assert_eq!(virtual_model.id, "auto");
    assert_eq!(virtual_model.context_window, 0);
    assert_eq!(virtual_model.max_tokens, 0);
    assert_eq!(
        virtual_model.input,
        [InputModality::Text, InputModality::Image]
    );
    assert_eq!(
        get_supported_thinking_levels(&virtual_model),
        [ThinkingLevel::Low, ThinkingLevel::High]
    );
    let messages = vec![
        user("first", 1),
        with_fields(
            assistant_from(&fixture.large, "answer"),
            json!({"thinkingLevel": "medium"}),
        ),
        user("second", 2),
    ];

    let low = fixture
        .runtime
        .resolve_model(
            &virtual_model,
            messages.clone(),
            options(ModelRouteReason::User, ThinkingLevel::Low),
        )
        .await
        .unwrap();
    assert_eq!(low.model.id, "small");
    assert_eq!(low.thinking_level, ThinkingLevel::Off);
    {
        let requests = fixture.requests.lock();
        let previous = requests[0].previous.as_ref().unwrap();
        assert!(Arc::ptr_eq(&previous.model, &fixture.large));
        assert_eq!(previous.thinking_level, Some(ThinkingLevel::Medium));
    }

    let high = fixture
        .runtime
        .resolve_model(
            &virtual_model,
            messages,
            options(ModelRouteReason::User, ThinkingLevel::High),
        )
        .await
        .unwrap();
    assert_eq!(high.model.id, "large");
    assert_eq!(high.thinking_level, ThinkingLevel::High);
}

#[tokio::test]
async fn reports_the_failed_request_of_a_retry_separately_from_the_latest_successful_response() {
    let fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let failed: pixy_ai::types::AssistantMessage = serde_json::from_value(
        with_fields(
            assistant_from(&fixture.large, ""),
            json!({"thinkingLevel": "high", "stopReason": "error", "errorMessage": "overloaded_error"}),
        )
        .into_value(),
    )
    .unwrap();
    let messages = vec![
        user("first", 1),
        assistant_from(&fixture.small, "answer"),
        user("second", 2),
    ];

    fixture
        .runtime
        .resolve_model(
            &virtual_model,
            messages.clone(),
            ResolveModelOptions {
                failed: Some(Arc::new(failed.clone())),
                ..options(ModelRouteReason::Retry, ThinkingLevel::Low)
            },
        )
        .await
        .unwrap();
    let failed_route: pixy_ai::types::AssistantMessage = serde_json::from_value(
        with_fields(
            assistant_from(&virtual_model, ""),
            json!({"stopReason": "error"}),
        )
        .into_value(),
    )
    .unwrap();
    fixture
        .runtime
        .resolve_model(
            &virtual_model,
            messages,
            ResolveModelOptions {
                failed: Some(Arc::new(failed_route)),
                ..options(ModelRouteReason::Retry, ThinkingLevel::Low)
            },
        )
        .await
        .unwrap();

    let requests = fixture.requests.lock();
    assert!(Arc::ptr_eq(
        &requests[0].previous.as_ref().unwrap().model,
        &fixture.small
    ));
    let (selection, message) = requests[0].failed.as_ref().unwrap();
    assert!(Arc::ptr_eq(&selection.model, &fixture.large));
    assert_eq!(selection.thinking_level, Some(ThinkingLevel::High));
    assert_eq!(message.error_message.as_deref(), Some("overloaded_error"));
    assert!(requests[1].failed.is_none());
}

fn ids(runtime: &ModelRuntime, provider: &str) -> Vec<String> {
    runtime
        .get_models(Some(provider))
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

#[tokio::test]
async fn lists_several_virtual_models_under_a_provider_with_physical_models() {
    let mut fixture = fixture().await;
    let small = fixture.small.clone();
    let route: VirtualRoute = Arc::new(move |_| {
        let small = small.clone();
        Box::pin(async move { Ok(selection(&small, ThinkingLevel::Off)) })
    });
    let faux_auto = definition("faux", "auto", "Auto");
    let faux_fast = definition("faux", "fast", "Fast");
    let second = definition("router", "second", "Second");
    fixture
        .runtime
        .register_virtual_model(&faux_auto, route.clone())
        .unwrap();
    fixture
        .runtime
        .register_virtual_model(&faux_fast, route.clone())
        .unwrap();
    fixture
        .runtime
        .register_virtual_model(
            &second,
            recording_route(&fixture.requests, &fixture.small, &fixture.large),
        )
        .unwrap();

    assert_eq!(
        ids(&fixture.runtime, "faux"),
        ["small", "large", "auto", "fast"]
    );
    assert_eq!(ids(&fixture.runtime, "router"), ["auto", "second"]);
    let available = fixture
        .runtime
        .get_available(None, Default::default())
        .await
        .unwrap();
    let faux_ids: Vec<_> = available
        .iter()
        .filter(|model| model.provider == "faux")
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(faux_ids, ["small", "large", "auto", "fast"]);
    let fast = fixture.runtime.get_model("faux", "fast").unwrap();
    let routed = fixture
        .runtime
        .resolve_model(
            &fast,
            Vec::new(),
            options(ModelRouteReason::User, ThinkingLevel::Off),
        )
        .await
        .unwrap();
    assert_eq!(
        (routed.model.provider.as_str(), routed.model.id.as_str()),
        ("faux", "small")
    );

    let conflict = fixture
        .runtime
        .register_virtual_model(&definition("faux", "large", "Auto"), route)
        .unwrap_err();
    assert!(
        conflict.contains("conflicts with a physical model"),
        "{conflict}"
    );
    fixture.runtime.unregister_virtual_model("faux", "fast");
    fixture.runtime.unregister_virtual_model("router", "auto");
    assert_eq!(ids(&fixture.runtime, "faux"), ["small", "large", "auto"]);
    assert_eq!(ids(&fixture.runtime, "router"), ["second"]);
}

#[tokio::test]
async fn rejects_routes_to_virtual_or_unknown_models() {
    let mut fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let mut unknown = (*virtual_model.model).clone();
    unknown.provider = "faux".into();
    unknown.id = "missing".into();
    for target in [virtual_model.model.clone(), Arc::new(unknown)] {
        let route: VirtualRoute = Arc::new(move |_| {
            let target = target.clone();
            Box::pin(async move { Ok(selection(&target, ThinkingLevel::Off)) })
        });
        fixture
            .runtime
            .register_virtual_model(&fixture.definition, route)
            .unwrap();
        let error = fixture
            .runtime
            .resolve_model(
                &virtual_model,
                Vec::new(),
                options(ModelRouteReason::User, ThinkingLevel::Low),
            )
            .await
            .unwrap_err();
        assert!(error.contains("which is not a physical model"), "{error}");
    }
}

fn user_context(text: &str) -> TranscriptContext {
    TranscriptContext {
        messages: vec![Message::User(Arc::new(UserMessage {
            content: pixy_ai::types::Content::Text(text.into()),
            timestamp: 1,
            host_context: false,
        }))],
    }
}

#[tokio::test]
async fn routes_direct_stream_simple_calls_within_the_routed_models_limits() {
    let fixture = fixture().await;
    let seen = Arc::new(Mutex::new(None));
    let sink = seen.clone();
    fixture
        .faux
        .set_responses(vec![FauxResponseStep::Factory(Arc::new(
            move |request: FauxRequest| {
                *sink.lock() = Some(request.options.stream.max_tokens);
                Box::pin(async {
                    Ok(faux_assistant_message(
                        faux_text("hello"),
                        FauxAssistantMessageOptions::default(),
                    ))
                }) as BoxFuture<'static, _>
            },
        ))]);
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let mut simple = SimpleStreamOptions {
        reasoning: Some(ThinkingLevel::High),
        ..Default::default()
    };
    simple.stream.max_tokens = Some(20_000);

    let stream = fixture
        .runtime
        .stream_simple(virtual_model, user_context("hi"), simple, None, None)
        .await;
    let message = stream.result().await.unwrap();

    let reasons: Vec<_> = fixture
        .requests
        .lock()
        .iter()
        .map(|request| request.reason)
        .collect();
    assert_eq!(reasons, [ModelRouteReason::Direct]);
    assert_eq!(
        message.read(|message| (message.provider.clone(), message.model.clone())),
        ("faux".to_owned(), "large".to_owned())
    );
    assert_eq!(*seen.lock(), Some(Some(5000)));
}

#[tokio::test]
async fn does_not_forward_caller_credentials_to_a_routed_model_of_another_provider() {
    let mut fixture = fixture().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let respond = |sink: Seen| {
        FauxResponseStep::Factory(Arc::new(move |request: FauxRequest| {
            sink.lock().push((
                request.options.stream.api_key.clone(),
                request.options.stream.headers.contains_key("x-caller"),
            ));
            Box::pin(async {
                Ok(faux_assistant_message(
                    faux_text("hello"),
                    FauxAssistantMessageOptions::default(),
                ))
            }) as BoxFuture<'static, _>
        }))
    };
    fixture
        .faux
        .set_responses(vec![respond(seen.clone()), respond(seen.clone())]);
    let faux_auto = definition("faux", "auto", "Auto");
    fixture
        .runtime
        .register_virtual_model(
            &faux_auto,
            recording_route(&fixture.requests, &fixture.small, &fixture.large),
        )
        .unwrap();
    let call = |model: Arc<pixy_core::core::model_config::ConfiguredModel>| {
        let mut options = SimpleStreamOptions::default();
        options.stream.api_key = Some("caller-key".into());
        options
            .stream
            .headers
            .insert("x-caller".into(), Some("1".into()));
        (model, options)
    };
    let (router, options_a) = call(fixture.runtime.get_model("router", "auto").unwrap());
    let (own, options_b) = call(fixture.runtime.get_model("faux", "auto").unwrap());

    fixture
        .runtime
        .stream_simple(router, user_context("hi"), options_a, None, None)
        .await
        .result()
        .await
        .unwrap();
    fixture
        .runtime
        .stream_simple(own, user_context("hi"), options_b, None, None)
        .await
        .result()
        .await
        .unwrap();

    let seen = seen.lock();
    assert_ne!(seen[0].0.as_deref(), Some("caller-key"));
    assert!(!seen[0].1);
    assert_eq!(seen[1], (Some("caller-key".into()), true));
}

#[tokio::test]
async fn fails_unrouted_stream_calls_on_virtual_models() {
    let fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let access = fixture.runtime.one_shot_access("router");

    let error = match access
        .prepare_request(virtual_model, SimpleStreamOptions::default(), None)
        .await
    {
        Ok(_) => panic!("an unrouted virtual model must not stream"),
        Err(error) => error,
    };

    assert!(
        error
            .to_string()
            .contains("must be routed before streaming"),
        "{error}"
    );
}

struct Opened {
    session: AgentSession,
    model_fallback_message: Option<String>,
    _dir: TempDir,
}

async fn open(
    fixture: Fixture,
    sessions: pixy_core::core::session_manager::SharedSession,
    model: Option<Arc<Model>>,
) -> (Opened, FauxProviderHandle, Requests) {
    let cwd = fixture._dir.path().join("project");
    fs::create_dir_all(&cwd).unwrap();
    let created = create_agent_session(
        &fixture.environment,
        CreateAgentSessionOptions {
            cwd: Some(cwd),
            agent_dir: Some(fixture._dir.path().join("agent")),
            model_runtime: Some(fixture.runtime),
            session_manager: Some(sessions.clone()),
            model,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (
        Opened {
            session: created.session,
            model_fallback_message: created.model_fallback_message,
            _dir: fixture._dir,
        },
        fixture.faux,
        fixture.requests,
    )
}

fn resumable(fixture: &Fixture) -> pixy_core::core::session_manager::SharedSession {
    let mut manager = SessionManager::in_memory(
        &fixture.environment,
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    manager.append_model_change("router", "auto").unwrap();
    manager.append_message(user("hi", 1)).unwrap();
    manager
        .append_message(assistant_from(&fixture.large, "hello"))
        .unwrap();
    share_session(manager)
}

fn model_of(session: &AgentSession) -> (String, String) {
    let model = session.model().unwrap();
    (model.provider.clone(), model.id.clone())
}

fn model_changes(sessions: &pixy_core::core::session_manager::SharedSession) -> Vec<SessionEntry> {
    sessions
        .lock()
        .get_branch(None)
        .into_iter()
        .filter(|entry| entry["type"] == "model_change")
        .collect()
}

#[tokio::test]
async fn restores_saved_router_state_and_preserves_historical_user_text() {
    let mut initial = fixture().await;
    let state = json!({"turns": 1});
    let route: VirtualRoute = Arc::new({
        let target = initial.large.clone();
        let state = state.clone();
        move |_| {
            let mut result = selection(&target, ThinkingLevel::High);
            result.state = Some(state.clone());
            Box::pin(async move { Ok(result) })
        }
    });
    initial
        .runtime
        .register_virtual_model(&initial.definition, route)
        .unwrap();
    let model = initial
        .runtime
        .get_model("router", "auto")
        .unwrap()
        .model
        .clone();
    let manager = SessionManager::create(&initial.environment, None, Default::default()).unwrap();
    initial.faux.set_responses(ok_responses(1));
    let (initial, _, _) = open(initial, share_session(manager), Some(model)).await;
    let historical_text = "You are pi.";
    initial
        .session
        .prompt(historical_text, PromptOptions::default())
        .await
        .unwrap();
    let path = initial.session.session_file().unwrap();
    initial.session.dispose();

    let next = fixture().await;
    let reopened = SessionManager::open(&next.environment, &path, None, None).unwrap();
    let entries = reopened.get_entries();
    assert!(entries.iter().any(|entry| {
        entry["customType"] == SESSION_VIRTUAL_MODEL_STATE
            && entry["data"] == json!({"provider": "router", "modelId": "auto", "state": state})
    }));
    next.faux.set_responses(ok_responses(1));
    let (resumed, _, requests) = open(next, share_session(reopened), None).await;
    assert_eq!(model_of(&resumed.session), ("router".into(), "auto".into()));
    assert_eq!(
        resumed.session.model().unwrap().api,
        EXTENSION_VIRTUAL_MODEL_API
    );
    let user = resumed
        .session
        .messages()
        .into_iter()
        .find_map(|message| match message {
            AgentMessage::Llm(Message::User(user)) => Some(user),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        serde_json::to_value(&user.content).unwrap(),
        json!([{"type": "text", "text": historical_text}])
    );

    resumed
        .session
        .prompt("continue", PromptOptions::default())
        .await
        .unwrap();
    assert!(requests.lock().iter().any(|request| {
        request.reason == ModelRouteReason::User && request.state.as_ref() == Some(&state)
    }));
    resumed.session.dispose();
}

#[tokio::test]
async fn restores_the_virtual_selection_instead_of_the_physical_model_that_answered() {
    let fixture = fixture().await;
    let sessions = resumable(&fixture);
    let (opened, _, _) = open(fixture, sessions, None).await;

    assert_eq!(model_of(&opened.session), ("router".into(), "auto".into()));
    let (routed, _) = opened.session.routed_model().unwrap();
    assert_eq!(
        (routed.provider.as_str(), routed.id.as_str()),
        ("faux", "large")
    );
    opened.session.dispose();
}

#[tokio::test]
async fn restores_a_virtual_selection_registered_right_before_the_session_opens() {
    let mut fixture = fixture().await;
    fixture
        .runtime
        .register_virtual_model(
            &definition("late", "auto", "Auto"),
            recording_route(&fixture.requests, &fixture.small, &fixture.large),
        )
        .unwrap();
    let mut manager = SessionManager::in_memory(
        &fixture.environment,
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    manager.append_model_change("late", "auto").unwrap();
    manager.append_message(user("hi", 1)).unwrap();
    manager
        .append_message(assistant_from(&fixture.large, "hello"))
        .unwrap();
    let (opened, _, _) = open(fixture, share_session(manager), None).await;

    assert_eq!(opened.model_fallback_message, None);
    assert_eq!(model_of(&opened.session), ("late".into(), "auto".into()));
    opened.session.dispose();
}

#[tokio::test]
async fn falls_back_to_the_physical_model_when_the_virtual_model_is_not_registered() {
    let mut fixture = fixture().await;
    fixture.runtime.unregister_virtual_model("router", "auto");
    let sessions = resumable(&fixture);
    let (opened, _, _) = open(fixture, sessions, None).await;

    assert_eq!(model_of(&opened.session), ("faux".into(), "large".into()));
    assert!(opened.session.routed_model().is_none());
    opened.session.dispose();
}

#[tokio::test]
async fn falls_back_to_the_last_physical_response_when_the_transcript_ends_with_a_routing_failure()
{
    let mut fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let mut manager = SessionManager::in_memory(
        &fixture.environment,
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    manager.append_model_change("router", "auto").unwrap();
    manager.append_message(user("hi", 1)).unwrap();
    manager
        .append_message(assistant_from(&fixture.large, "hello"))
        .unwrap();
    manager.append_message(user("again", 2)).unwrap();
    manager
        .append_message(with_fields(
            assistant_from(&virtual_model, ""),
            json!({"stopReason": "error", "errorMessage": "router failed"}),
        ))
        .unwrap();
    fixture.runtime.unregister_virtual_model("router", "auto");
    let (opened, _, _) = open(fixture, share_session(manager), None).await;

    assert_eq!(model_of(&opened.session), ("faux".into(), "large".into()));
    assert_eq!(opened.model_fallback_message, None);
    opened.session.dispose();
}

fn ok_responses(count: usize) -> Vec<FauxResponseStep> {
    (0..count)
        .map(|_| faux_assistant_message("ok", FauxAssistantMessageOptions::default()).into())
        .collect()
}

#[tokio::test]
async fn resumes_the_selection_made_before_tree_navigation_left_its_model_change_on_another_branch()
{
    for virtual_first in [true, false] {
        let fixture = fixture().await;
        let sessions = share_session(
            SessionManager::in_memory(
                &fixture.environment,
                NewSessionOptions::default(),
                Vec::new(),
            )
            .unwrap(),
        );
        let virtual_model = fixture
            .runtime
            .get_model("router", "auto")
            .unwrap()
            .model
            .clone();
        let large = fixture.large.clone();
        let (before, after) = if virtual_first {
            (virtual_model, large)
        } else {
            (large, virtual_model)
        };
        fixture.faux.set_responses(ok_responses(6));
        let (opened, _, _) = open(fixture, sessions.clone(), Some(before)).await;
        opened
            .session
            .prompt("one", PromptOptions::default())
            .await
            .unwrap();
        let first_answer = sessions.lock().get_leaf_id().unwrap().to_owned();
        opened.session.set_model(after.clone()).await.unwrap();
        opened
            .session
            .prompt("two", PromptOptions::default())
            .await
            .unwrap();
        opened
            .session
            .navigate_tree(&first_answer, Default::default())
            .await
            .unwrap();
        opened
            .session
            .prompt("three", PromptOptions::default())
            .await
            .unwrap();
        opened.session.dispose();

        let (resumed, _, _) = open(self::fixture().await, sessions, None).await;
        assert_eq!(
            model_of(&resumed.session),
            (after.provider.clone(), after.id.clone())
        );
        resumed.session.dispose();
    }
}

#[tokio::test]
async fn does_not_record_a_physical_selection_on_every_prompt_while_requests_are_redirected() {
    let fixture = fixture().await;
    fixture.faux.set_responses(ok_responses(2));
    let large = fixture.large.clone();
    let sessions = share_session(
        SessionManager::in_memory(
            &fixture.environment,
            NewSessionOptions::default(),
            Vec::new(),
        )
        .unwrap(),
    );
    let (opened, _, _) = open(fixture, sessions.clone(), Some(large)).await;
    let initial = model_changes(&sessions).len();

    opened
        .session
        .prompt("one", PromptOptions::default())
        .await
        .unwrap();
    opened
        .session
        .prompt("two", PromptOptions::default())
        .await
        .unwrap();

    assert_eq!(model_changes(&sessions).len(), initial);
    opened.session.dispose();
}

#[tokio::test]
async fn records_an_explicit_model_override_on_resume_with_the_next_prompt() {
    let fixture = fixture().await;
    fixture.faux.set_responses(ok_responses(1));
    let small = fixture.small.clone();
    let sessions = resumable(&fixture);
    let (opened, _, _) = open(fixture, sessions.clone(), Some(small)).await;

    let last = model_changes(&sessions).last().cloned().unwrap();
    assert_eq!(last["provider"], "router");
    assert_eq!(last["modelId"], "auto");

    opened
        .session
        .prompt("again", PromptOptions::default())
        .await
        .unwrap();

    let last = model_changes(&sessions).last().cloned().unwrap();
    assert_eq!(last["provider"], "faux");
    assert_eq!(last["modelId"], "small");
    opened.session.dispose();
}

#[tokio::test]
async fn a_routed_model_of_another_provider_does_not_receive_the_callers_session_environment() {
    let fixture = fixture().await;
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let route = pixy_core::core::model_runtime::ResolvedRoute {
        model: fixture.runtime.get_model("faux", "large").unwrap(),
        thinking_level: ThinkingLevel::High,
        state: None,
    };
    let mut options = SimpleStreamOptions::default();
    options
        .stream
        .session_env
        .insert("AWS_REGION".into(), "eu-west-1".into());
    options.stream.env.insert("KEY".into(), "value".into());

    let routed =
        pixy_core::core::model_runtime::direct_stream_options(&virtual_model, &route, options);

    assert!(routed.stream.session_env.is_empty());
    assert!(routed.stream.env.is_empty());
}

#[tokio::test]
async fn aborting_waits_for_a_router_that_never_answers() {
    let mut fixture = fixture().await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let route: VirtualRoute = Arc::new(move |request: ModelRouteRequest| {
        sink.lock().push(request.signal.is_some());
        Box::pin(futures::future::pending())
    });
    fixture
        .runtime
        .register_virtual_model(&fixture.definition, route)
        .unwrap();
    let virtual_model = fixture.runtime.get_model("router", "auto").unwrap();
    let signal = tokio_util::sync::CancellationToken::new();
    let cancel = signal.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fixture.runtime.resolve_model(
            &virtual_model,
            Vec::new(),
            ResolveModelOptions {
                signal: Some(signal),
                ..options(ModelRouteReason::User, ThinkingLevel::Low)
            },
        ),
    )
    .await
    .expect("routing must stop when aborted");

    assert!(result.unwrap_err().contains("aborted"));
    assert_eq!(*seen.lock(), [true]);
}

#[tokio::test]
async fn resuming_through_the_extension_loader_restores_a_virtual_model_the_extension_registers() {
    use pixy_core::core::resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
        ResourceLoaderReloadOptions,
    };
    use pixy_core::core::settings_manager::SettingsManager;

    let mut fixture = fixture().await;
    fixture.runtime.unregister_virtual_model("router", "auto");
    let sessions = resumable(&fixture);
    let cwd = fixture._dir.path().join("project");
    let agent_dir = fixture._dir.path().join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &fixture.environment,
        Default::default(),
        Default::default(),
    )));
    let small = fixture.small.clone();
    let mut loader = DefaultResourceLoader::new(
        &fixture.environment,
        &cwd,
        &agent_dir,
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories: vec![InlineExtension::anonymous(Arc::new(move |api| {
                let small = small.clone();
                api.register_virtual_model(VirtualModelDefinition {
                    route: Arc::new(move |_| {
                        let small = small.clone();
                        Box::pin(async move { Ok(selection(&small, ThinkingLevel::Off)) })
                    }),
                    ..definition("router", "auto", "Auto")
                })
            }))],
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            no_context_files: true,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();

    let created = create_agent_session(
        &fixture.environment,
        CreateAgentSessionOptions {
            cwd: Some(cwd),
            agent_dir: Some(agent_dir),
            model_runtime: Some(fixture.runtime),
            session_manager: Some(sessions),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(created.model_fallback_message, None);
    assert_eq!(model_of(&created.session), ("router".into(), "auto".into()));
    created.session.dispose();
}
