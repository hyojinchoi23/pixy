use std::sync::Arc;

use parking_lot::Mutex;
use pixy_ai::{
    types::{
        AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Model,
        SharedAssistantMessage, SimpleStreamOptions, StopReason, StreamError, TranscriptContext,
    },
    utils::identity::{ClientIdentity, UserAgentMode, UserAgentName},
};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::PromptOptions,
        client_identity::get_client_identity,
        extensions::{BeforeProviderHeadersEvent, ProviderStreamEvent},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        provider_composer::ProviderConfigInput,
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
            ResourceLoaderReloadOptions,
        },
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager},
        settings_manager::SettingsManager,
    },
};
use pixy_identity::{
    PROVIDER_ATTRIBUTION_CATEGORY, PROVIDER_ATTRIBUTION_NAME, PROVIDER_ATTRIBUTION_URL,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::session_support::Factory;

struct Capture<'a> {
    api: &'a str,
    provider: &'a str,
    base_url: &'a str,
    model_id: &'a str,
    provider_headers: Value,
    settings: Value,
    request: Value,
    extension: Option<Factory>,
    provider_event: Option<Value>,
    session_id: Option<&'a str>,
}

impl<'a> Capture<'a> {
    fn new(api: &'a str) -> Self {
        Self {
            api,
            provider: "capture-provider",
            base_url: "https://capture.invalid/v1",
            model_id: "capture-model",
            provider_headers: json!({"x-provider": "provider"}),
            settings: json!({}),
            request: json!({}),
            extension: None,
            provider_event: None,
            session_id: None,
        }
    }
}

struct Captured {
    options: SimpleStreamOptions,
    version: String,
}

fn done_message(model: &Model) -> SharedAssistantMessage {
    SharedAssistantMessage::new(
        serde_json::from_value::<AssistantMessage>(json!({
            "role": "assistant", "content": [{"type": "text", "text": "ok"}],
            "api": model.api, "provider": model.provider, "model": model.id,
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop", "timestamp": 0,
        }))
        .expect("message"),
    )
}

fn finish(sender: pixy_ai::utils::event_stream::EventSender, model: &Model) {
    let message = done_message(model);
    sender.push(AssistantMessageEvent::Start {
        partial: message.clone(),
    });
    sender.finish(
        AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: message.clone(),
        },
        message,
    );
}

async fn capture(setup: Capture<'_>) -> Captured {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cwd = root.join("project");
    let agent_dir = root.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let environment = SessionEnvironment::new(&cwd, &root, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    let version = environment.app_config().version().to_owned();

    let captured: Arc<Mutex<Option<SimpleStreamOptions>>> = Arc::default();
    let sink = captured.clone();
    let event = setup.provider_event.clone();
    let stream_simple: Arc<pixy_core::core::provider_composer::ProviderStream> = Arc::new(
        move |model: Arc<Model>, _context: TranscriptContext, options: SimpleStreamOptions| {
            *sink.lock() = Some(options.clone());
            let (sender, stream) = AssistantMessageEventStream::channel();
            let event = event.clone();
            tokio::spawn(async move {
                if let (Some(event), Some(hooks)) = (&event, &options.stream.hooks) {
                    let _ = hooks.on_provider_stream_event(event, &model).await;
                }
                finish(sender, &model);
            });
            Ok::<_, StreamError>(stream)
        },
    );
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
    let model_json = json!({
        "id": setup.model_id, "name": "Capture Model", "api": setup.api, "reasoning": false,
        "input": ["text"], "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 4096, "headers": {"x-model": "model"},
    });
    runtime
        .register_provider(
            setup.provider,
            ProviderConfigInput {
                base_url: Some(setup.base_url.to_owned()),
                api_key: Some("test-api-key".into()),
                api: Some(setup.api.to_owned()),
                headers: serde_json::from_value(setup.provider_headers.clone()).ok(),
                models: Some(vec![serde_json::from_value(model_json).unwrap()]),
                stream_simple: Some(stream_simple),
                ..Default::default()
            },
        )
        .unwrap();
    let model = runtime
        .get_model(setup.provider, setup.model_id)
        .unwrap()
        .model
        .clone();

    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        setup.settings.as_object().cloned().unwrap_or_default(),
        Default::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &cwd,
        &agent_dir,
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories: setup
                .extension
                .clone()
                .into_iter()
                .map(InlineExtension::anonymous)
                .collect(),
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
    let session_manager = pixy_core::core::session_manager::share_session(
        SessionManager::in_memory(
            &environment,
            NewSessionOptions {
                id: setup.session_id.map(str::to_owned),
                ..Default::default()
            },
            Vec::new(),
        )
        .unwrap(),
    );
    let session = create_agent_session(
        &environment,
        CreateAgentSessionOptions {
            cwd: Some(cwd),
            agent_dir: Some(agent_dir),
            model_runtime: Some(runtime),
            model: Some(model.clone()),
            settings_manager: Some(settings),
            session_manager: Some(session_manager),
            resource_loader: Some(Box::new(loader)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .session;

    if setup.provider_event.is_some() {
        session
            .prompt("test", PromptOptions::default())
            .await
            .unwrap();
    } else {
        let mut request: SimpleStreamOptions =
            serde_json::from_value(setup.request.clone()).unwrap();
        if setup.session_id.is_some() {
            request.stream.session_id = Some(session.session_id());
        }
        let stream = (session.agent().stream_fn())(model, TranscriptContext::default(), request)
            .await
            .unwrap();
        stream.result().await.unwrap();
    }
    session.dispose();
    let options = captured
        .lock()
        .clone()
        .expect("provider received a request");
    Captured { options, version }
}

fn identity_debug(identity: &ClientIdentity) -> String {
    format!("{identity:?}")
}

#[tokio::test]
async fn identifies_pixy_with_a_detailed_user_agent_and_attribution_as_a_cli_agent() {
    let mut setup = Capture::new("openai-completions");
    setup.provider = "openrouter";
    setup.base_url = "https://openrouter.ai/api/v1";
    setup.model_id = "openrouter-test-model";

    let captured = capture(setup).await;

    let identity = &captured.options.stream.identity;
    assert!(matches!(
        identity.user_agent,
        Some(UserAgentMode::Named(UserAgentName::Detailed))
    ));
    assert_eq!(identity.version.as_deref(), Some(captured.version.as_str()));
    let attribution = identity.attribution.as_ref().expect("attribution");
    assert_eq!(
        (
            attribution.name.as_str(),
            attribution.url.as_str(),
            attribution.categories.clone()
        ),
        (
            PROVIDER_ATTRIBUTION_NAME,
            PROVIDER_ATTRIBUTION_URL,
            vec![PROVIDER_ATTRIBUTION_CATEGORY.to_owned()]
        )
    );
    assert_eq!(
        identity_debug(identity),
        identity_debug(&get_client_identity(&captured.version))
    );
}

#[tokio::test]
async fn always_sends_provider_attribution_headers() {
    for (provider, base_url) in [
        ("nvidia", "https://integrate.api.nvidia.com/v1"),
        ("opencode", "https://opencode.ai/zen/v1"),
    ] {
        let mut setup = Capture::new("openai-completions");
        setup.provider = provider;
        setup.base_url = base_url;
        setup.model_id = "attribution-model";

        let captured = capture(setup).await;

        let identity = &captured.options.stream.identity;
        assert_eq!(
            identity_debug(identity),
            identity_debug(&get_client_identity(&captured.version)),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn adds_open_code_session_headers_for_custom_open_code_providers() {
    let mut setup = Capture::new("openai-completions");
    setup.provider = "custom-opencode";
    setup.base_url = "https://opencode.ai/zen/v1";
    setup.session_id = Some("opencode-session");
    setup.provider_headers = json!({});

    let captured = capture(setup).await;

    assert_eq!(
        captured
            .options
            .stream
            .headers
            .get("x-opencode-session")
            .cloned()
            .flatten()
            .as_deref(),
        Some("opencode-session")
    );
}

#[tokio::test]
async fn lets_configured_open_code_headers_override_the_session_header() {
    let mut setup = Capture::new("openai-completions");
    setup.provider = "opencode";
    setup.base_url = "https://opencode.ai/zen/v1";
    setup.session_id = Some("opencode-session");
    setup.provider_headers = json!({"x-opencode-session": "configured-session"});

    let captured = capture(setup).await;

    assert_eq!(
        captured
            .options
            .stream
            .headers
            .get("x-opencode-session")
            .cloned()
            .flatten()
            .as_deref(),
        Some("configured-session")
    );
}

#[tokio::test]
async fn forwards_http_idle_timeout_ms_as_timeout_ms_for_open_ai_codex() {
    let mut setup = Capture::new("openai-codex-responses");
    setup.settings = json!({"httpIdleTimeoutMs": 1234});

    assert_eq!(capture(setup).await.options.stream.timeout_ms, Some(1234));
}

#[tokio::test]
async fn defaults_timeout_ms_from_http_idle_timeout_ms_for_all_providers() {
    let mut setup = Capture::new("openai-completions");
    setup.settings = json!({"httpIdleTimeoutMs": 1234});

    assert_eq!(capture(setup).await.options.stream.timeout_ms, Some(1234));
}

#[tokio::test]
async fn lets_request_timeout_ms_override_http_idle_timeout_ms_for_open_ai_codex() {
    let mut setup = Capture::new("openai-codex-responses");
    setup.settings = json!({"httpIdleTimeoutMs": 1234});
    setup.request = json!({"timeoutMs": 0});

    assert_eq!(capture(setup).await.options.stream.timeout_ms, Some(0));
}

#[tokio::test]
async fn forwards_websocket_connect_timeout_ms_from_settings() {
    let mut setup = Capture::new("openai-codex-responses");
    setup.settings = json!({"websocketConnectTimeoutMs": 1234});

    assert_eq!(
        capture(setup)
            .await
            .options
            .stream
            .websocket_connect_timeout_ms,
        Some(1234.0)
    );
}

#[tokio::test]
async fn lets_request_websocket_connect_timeout_ms_override_settings() {
    let mut setup = Capture::new("openai-codex-responses");
    setup.settings = json!({"websocketConnectTimeoutMs": 1234});
    setup.request = json!({"websocketConnectTimeoutMs": 0});

    assert_eq!(
        capture(setup)
            .await
            .options
            .stream
            .websocket_connect_timeout_ms,
        Some(0.0)
    );
}

#[tokio::test]
async fn forwards_provider_retry_settings() {
    let mut setup = Capture::new("openai-completions");
    setup.settings = json!({"retry": {"provider": {"maxRetries": 2, "maxRetryDelayMs": 3000}}});

    let captured = capture(setup).await;

    assert_eq!(captured.options.stream.max_retries, 2);
    assert_eq!(captured.options.stream.max_retry_delay_ms, Some(3000));
}

type StreamEventRecord = (String, String, String, Value);

#[tokio::test]
async fn forwards_provider_stream_events_to_extensions() {
    let provider_event = json!({"openrouter_metadata": {"strategy": "direct"}});
    let seen: Arc<Mutex<Vec<StreamEventRecord>>> = Arc::default();
    let sink = seen.clone();
    let mut setup = Capture::new("openai-completions");
    setup.provider_event = Some(provider_event.clone());
    setup.extension = Some(crate::session_support::factory(move |api| {
        let sink = sink.clone();
        api.on_sync::<ProviderStreamEvent>(move |event, _ctx| {
            sink.lock().push((
                event.provider.clone(),
                event.api.clone(),
                event.model.clone(),
                event.data.clone(),
            ));
            Ok(None)
        })?;
        Ok(())
    }));

    let captured = capture(setup).await;

    assert!(captured.options.stream.hooks.is_some());
    assert_eq!(
        *seen.lock(),
        vec![(
            "capture-provider".to_owned(),
            "openai-completions".to_owned(),
            "capture-model".to_owned(),
            provider_event
        )]
    );
}

#[tokio::test]
async fn runs_before_provider_headers_on_assembled_headers_without_forwarding_the_transform() {
    let mut setup = Capture::new("openai-completions");
    setup.request = json!({"headers": {"x-explicit": "explicit"}});
    setup.extension = Some(crate::session_support::factory(|api| {
        api.on_sync::<BeforeProviderHeadersEvent>(|event, _ctx| {
            let value = ["x-provider", "x-model", "x-explicit"]
                .iter()
                .map(|name| {
                    event
                        .headers
                        .get(*name)
                        .cloned()
                        .flatten()
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(":");
            event.headers.insert("x-hook".into(), Some(value));
            Ok(None)
        })?;
        Ok(())
    }));

    let captured = capture(setup).await;

    let headers = &captured.options.stream.headers;
    let header = |name: &str| headers.get(name).cloned().flatten();
    assert_eq!(header("x-provider").as_deref(), Some("provider"));
    assert_eq!(header("x-model").as_deref(), Some("model"));
    assert_eq!(header("x-explicit").as_deref(), Some("explicit"));
    assert_eq!(header("x-hook").as_deref(), Some("provider:model:explicit"));
}

struct WarmingSession {
    session: pixy_core::core::agent_session::AgentSession,
    calls: Arc<Mutex<u32>>,
    seen: Arc<Mutex<Vec<SimpleStreamOptions>>>,
    _dir: TempDir,
}

async fn cache_warming_session(populate: bool) -> WarmingSession {
    let dir = TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cwd = root.join("project");
    let agent_dir = root.join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let environment = SessionEnvironment::new(&cwd, &root, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    let calls: Arc<Mutex<u32>> = Arc::default();
    let counter = calls.clone();
    let seen: Arc<Mutex<Vec<SimpleStreamOptions>>> = Arc::default();
    let recorder = seen.clone();
    let stream_simple: Arc<pixy_core::core::provider_composer::ProviderStream> = Arc::new(
        move |model: Arc<Model>, _context: TranscriptContext, options: SimpleStreamOptions| {
            *counter.lock() += 1;
            recorder.lock().push(options);
            let (sender, stream) = AssistantMessageEventStream::channel();
            tokio::spawn(async move {
                let message = SharedAssistantMessage::new(
                    serde_json::from_value::<AssistantMessage>(json!({
                        "role": "assistant", "content": [{"type": "text", "text": "ok"}],
                        "api": model.api, "provider": model.provider, "model": model.id,
                        "usage": {"input": 100000, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 100000,
                            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                        "stopReason": "stop", "timestamp": 0,
                    }))
                    .expect("message"),
                );
                sender.push(AssistantMessageEvent::Start {
                    partial: message.clone(),
                });
                sender.finish(
                    AssistantMessageEvent::Done {
                        reason: StopReason::Stop,
                        message: message.clone(),
                    },
                    message,
                );
            });
            Ok::<_, StreamError>(stream)
        },
    );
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
    let model_json = json!({
        "id": "capture-model", "name": "Capture Model", "api": "anthropic-messages",
        "reasoning": false, "input": ["text"],
        "cost": {"input": 10, "output": 50, "cacheRead": 0.25, "cacheWrite": 12.5},
        "contextWindow": 128000, "maxTokens": 4096, "promptCache": {"short": 300},
    });
    runtime
        .register_provider(
            "capture-provider",
            ProviderConfigInput {
                base_url: Some("https://capture.invalid/v1".to_owned()),
                api_key: Some("test-api-key".into()),
                api: Some("anthropic-messages".to_owned()),
                models: Some(vec![serde_json::from_value(model_json).unwrap()]),
                stream_simple: Some(stream_simple),
                ..Default::default()
            },
        )
        .unwrap();
    let model = runtime
        .get_model("capture-provider", "capture-model")
        .unwrap()
        .model
        .clone();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        json!({"cacheWarming": "idle", "retry": {"provider": {"maxRetries": 3}}})
            .as_object()
            .cloned()
            .unwrap(),
        Default::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &cwd,
        &agent_dir,
        settings.clone(),
        DefaultResourceLoaderOptions {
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
    let mut manager =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap();
    if populate {
        use pixy_core::core::{messages::AgentMessage, session_manager::SessionStorage};
        let now = pixy_ai::utils::event_stream::now_ms();
        manager
            .append_model_change(&model.provider, &model.id)
            .unwrap();
        manager.append_thinking_level_change("off").unwrap();
        manager
            .append_message(AgentMessage::new(
                json!({"role": "user", "content": "test", "timestamp": now - 60_000}),
            ))
            .unwrap();
        let usage = json!({"input": 0, "output": 0, "cacheRead": 100000, "cacheWrite": 0, "totalTokens": 100000,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}});
        manager
            .append_message(AgentMessage::new(json!({
                "role": "assistant", "content": [{"type": "text", "text": "ok"}],
                "api": model.api, "provider": model.provider, "model": model.id,
                "usage": usage, "stopReason": "stop", "timestamp": now - 59_000,
            })))
            .unwrap();
        let parsed: pixy_ai::types::Usage = serde_json::from_value(usage).unwrap();
        manager
            .append_usage("cache_warm", &model.provider, &model.id, &parsed, None)
            .unwrap();
    }
    let session = create_agent_session(
        &environment,
        CreateAgentSessionOptions {
            cwd: Some(cwd),
            agent_dir: Some(agent_dir),
            model_runtime: Some(runtime),
            model: Some(model),
            settings_manager: Some(settings),
            session_manager: Some(pixy_core::core::session_manager::share_session(manager)),
            resource_loader: Some(Box::new(loader)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .session;
    WarmingSession {
        session,
        calls,
        seen,
        _dir: dir,
    }
}

#[tokio::test(start_paused = true)]
async fn schedules_cache_warming_after_a_completed_session_request() {
    let fixture = cache_warming_session(false).await;
    fixture
        .session
        .prompt("test", PromptOptions::default())
        .await
        .unwrap();
    let now = || pixy_ai::utils::event_stream::now_ms() as f64;
    let status = fixture.session.cache_warming_status().expect("status");
    assert!(
        status
            .next_warm_at
            .unwrap_or_else(|| panic!("scheduled: {status:?}"))
            > now()
    );

    let agent = fixture.session.agent();
    agent.set_messages(agent.state().messages.clone());
    agent.set_model(Arc::new((*agent.state().model).clone()));
    let status = fixture.session.cache_warming_status().expect("status");
    assert!(status.next_warm_at.expect("still current") > now());

    agent.set_messages(agent.state().messages[1..].to_vec());
    let status = fixture.session.cache_warming_status().expect("status");
    assert_eq!(
        status.reason.as_deref(),
        Some("conversation context changed")
    );
    fixture.session.dispose();
}

#[tokio::test(start_paused = true)]
async fn waits_for_the_next_request_instead_of_restoring_cache_warming() {
    let fixture = cache_warming_session(true).await;
    assert_eq!(*fixture.calls.lock(), 0);
    let status = fixture.session.cache_warming_status().expect("status");
    assert_eq!(
        status.state,
        pixy_core::core::cache_warmer::CacheWarmingState::Inactive
    );
    assert_eq!(status.reason.as_deref(), Some("waiting for first request"));
    fixture.session.dispose();
}

#[tokio::test(start_paused = true)]
async fn sends_a_cache_warming_request_once_even_when_provider_retries_are_configured() {
    let fixture = cache_warming_session(false).await;
    fixture
        .session
        .prompt("test", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(fixture.seen.lock()[0].stream.max_retries, 3);

    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(std::time::Duration::from_millis(270_000)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }

    let seen = fixture.seen.lock().clone();
    assert_eq!(seen.len(), 2, "the warming request reached the provider");
    assert_eq!(seen[1].stream.max_tokens, Some(1));
    assert_eq!(seen[1].stream.max_retries, 0);
    fixture.session.dispose();
}

#[tokio::test]
async fn releases_the_agent_of_a_default_sdk_session_after_it_is_disposed_and_dropped() {
    let fixture = cache_warming_session(false).await;
    let weak = fixture.session.agent().downgrade();
    fixture
        .session
        .prompt("test", PromptOptions::default())
        .await
        .unwrap();
    fixture.session.dispose();
    drop(fixture);

    assert!(weak.upgrade().is_none());
}
