use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use pixy_ai::{
    auth::{
        resolve::AuthResolutionOverrides,
        types::{
            ApiKeyCredential, AuthError, AuthErrorKind, AuthFuture, AuthInteraction,
            AuthOperationOptions, Credential, CredentialInfo, CredentialStore, CredentialUpdate,
            LoginOptions, ModelAuth, OAuthAuth, OAuthCredential,
        },
    },
    types::{AssistantMessage, SharedAssistantMessage},
};
use pixy_core::core::{
    agent_session::NavigateTreeOptions,
    agent_session_runtime::{
        AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
    },
    auth_storage::{AuthStorage, AuthStorageContext},
    messages::AgentMessage as CoreMessage,
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    provider_composer::{AuthSource, AuthStatus, ProviderConfigInput},
    resource_loader::{DefaultResourceLoader, DefaultResourceLoaderOptions},
    sdk::{CreateAgentSessionOptions, create_agent_session},
    session_manager::{NewSessionOptions, SessionManager},
    settings_manager::{SettingsManager, SettingsManagerCreateOptions},
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::session_support::{HarnessOptions, create_harness};
use crate::suite_support::{failed, prompt, reply, tool_calls};
use crate::summary_support::{Requests, scripted_stream_fn};
use pixy_ai::providers::faux::{FauxAssistantMessageOptions, faux_assistant_message};

fn blocking_tool(started: Arc<Notify>) -> pixy_core::core::extensions::ToolDefinition {
    crate::suite_support::abortable_tool("block", started, false)
}

#[tokio::test]
async fn last_assistant_text_returns_the_previous_answer_after_esc_during_a_tool_call() {
    let started = Arc::new(Notify::new());
    let harness = create_harness(HarnessOptions {
        tools: vec![blocking_tool(started.clone())],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![
        reply("Here is the answer."),
        tool_calls(vec![("block", json!({}))]),
    ]);

    prompt(&harness, "first question").await;
    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt("run the blocking tool", Default::default())
            .await
    });
    started.notified().await;
    harness.session.abort().await;
    let _ = run.await.unwrap();

    assert_eq!(
        harness.session.get_last_assistant_text().as_deref(),
        Some("Here is the answer.")
    );
}

#[tokio::test]
async fn last_assistant_text_returns_the_previous_answer_after_a_provider_error() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        reply("Here is the answer."),
        failed("400 invalid_request_error"),
    ]);

    prompt(&harness, "first question").await;
    prompt(&harness, "second question").await;

    assert_eq!(
        harness.session.get_last_assistant_text().as_deref(),
        Some("Here is the answer.")
    );
}

#[tokio::test]
async fn last_assistant_text_keeps_a_reply_that_ended_normally_without_text() {
    let harness = create_harness(HarnessOptions::default()).await;
    harness.set_responses(vec![
        reply("Here is the answer."),
        faux_assistant_message(
            Vec::<pixy_ai::providers::faux::FauxContentBlock>::new(),
            FauxAssistantMessageOptions::default(),
        )
        .into(),
    ]);

    prompt(&harness, "first question").await;
    prompt(&harness, "second question").await;

    assert_eq!(harness.session.get_last_assistant_text(), None);
}

#[tokio::test]
async fn aborting_a_blocked_tool_ends_the_turn_as_aborted() {
    let started = Arc::new(Notify::new());
    let harness = create_harness(HarnessOptions {
        tools: vec![blocking_tool(started.clone())],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![tool_calls(vec![("block", json!({}))])]);

    let session = harness.session.clone();
    let run = tokio::spawn(async move {
        session
            .prompt("run the blocking tool", Default::default())
            .await
    });
    started.notified().await;
    harness.session.abort().await;
    let _ = run.await.unwrap();

    let last_assistant = harness
        .session
        .messages()
        .iter()
        .rev()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(last_assistant["stopReason"], "aborted");
}

fn append_user(manager: &pixy_core::core::session_manager::SharedSession, text: &str) -> String {
    manager
        .lock()
        .append_message(CoreMessage::new(json!({
            "role": "user",
            "content": [{"type": "text", "text": text}],
            "timestamp": 1,
        })))
        .unwrap()
}

fn append_assistant(
    manager: &pixy_core::core::session_manager::SharedSession,
    text: &str,
) -> String {
    let message = crate::suite_support::with_timestamp(text, pixy_ai::types::StopReason::Stop, 1);
    manager
        .lock()
        .append_message(CoreMessage::new(
            crate::agent_session_compaction::assistant_json(&message),
        ))
        .unwrap()
}

fn models_json(path: &std::path::Path) {
    let provider = json!({
        "baseUrl": "https://example.test/v1",
        "api": "openai-completions",
        "models": [{"id": "model"}]
    });
    fs::write(
        path,
        json!({"providers": {"failing-command": provider, "working-command": provider}})
            .to_string(),
    )
    .unwrap();
}

fn stored_key(key: &str) -> Credential {
    Credential::ApiKey(ApiKeyCredential {
        key: Some(key.to_owned()),
        env: None,
    })
}

async fn refresh_offline(runtime: &mut ModelRuntime) {
    runtime
        .refresh(pixy_core::core::model_runtime::ModelsRefreshOptions {
            allow_network: false,
            providers: None,
            signal: None,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stored_key_whose_command_fails_is_stored_but_not_configured() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    models_json(&path);
    let environment = crate::support::environment(dir.path(), []);
    let store: Arc<dyn CredentialStore> = Arc::new(
        AuthStorage::in_memory(
            [
                ("failing-command".to_owned(), stored_key("!exit 1")),
                ("working-command".to_owned(), stored_key("!echo key")),
            ],
            AuthStorageContext::empty(),
        )
        .unwrap(),
    );
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(store),
            models_path: ModelsPath::File(path),
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    refresh_offline(&mut runtime).await;

    assert_eq!(
        runtime.get_provider_auth_status("failing-command"),
        AuthStatus {
            configured: false,
            source: Some(AuthSource::Stored),
            label: None
        }
    );
    assert!(!runtime.has_configured_auth("failing-command"));
    assert_eq!(
        runtime.get_provider_auth_status("working-command"),
        AuthStatus {
            configured: true,
            source: Some(AuthSource::Stored),
            label: None
        }
    );
    assert!(runtime.has_configured_auth("working-command"));
}

struct FlakyStore {
    inner: Arc<dyn CredentialStore>,
    fail_reads: AtomicBool,
}

impl CredentialStore for FlakyStore {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(AuthError::new(
                    AuthErrorKind::Io,
                    "stale credential list failure",
                ))
            });
        }
        self.inner.read(provider_id, options)
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        self.inner.list(options)
    }

    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.inner.modify(provider_id, update, options)
    }

    fn delete<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        self.inner.delete(provider_id, options)
    }
}

#[tokio::test]
async fn availability_refresh_keeps_only_the_newest_credential_snapshot_and_clears_stale_errors() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    models_json(&path);
    let environment = crate::support::environment(dir.path(), []);
    let inner: Arc<dyn CredentialStore> = Arc::new(
        AuthStorage::in_memory(
            [("failing-command".to_owned(), stored_key("stale-key"))],
            AuthStorageContext::empty(),
        )
        .unwrap(),
    );
    let flaky = Arc::new(FlakyStore {
        inner: inner.clone(),
        fail_reads: AtomicBool::new(false),
    });
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(flaky.clone()),
            models_path: ModelsPath::File(path),
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    refresh_offline(&mut runtime).await;
    assert!(runtime.has_configured_auth("failing-command"));

    flaky.fail_reads.store(true, Ordering::SeqCst);
    let failure = runtime
        .get_available(None, AuthOperationOptions::default())
        .await;
    assert!(failure.err().is_some_and(|error| {
        error
            .message
            .starts_with("Credential store read failed for failing-command")
    }));
    assert!(runtime.get_error().is_some());

    flaky.fail_reads.store(false, Ordering::SeqCst);
    inner
        .delete("failing-command", AuthOperationOptions::default())
        .await
        .unwrap();
    inner
        .modify(
            "working-command",
            Box::new(|_| Box::pin(async { Ok(Some(stored_key("current-key"))) })),
            AuthOperationOptions::default(),
        )
        .await
        .unwrap();
    refresh_offline(&mut runtime).await;

    assert_eq!(runtime.get_error(), None);
    assert!(!runtime.has_configured_auth("failing-command"));
    assert_eq!(
        runtime.get_provider_auth_status("failing-command"),
        AuthStatus::default()
    );
    assert_eq!(
        runtime.get_provider_auth_status("working-command"),
        AuthStatus {
            configured: true,
            source: Some(AuthSource::Stored),
            label: None
        }
    );
}

#[tokio::test]
async fn a_failed_provider_scoped_availability_pass_is_cleared_by_the_next_full_pass() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("models.json");
    models_json(&path);
    let environment = crate::support::environment(dir.path(), []);
    let inner: Arc<dyn CredentialStore> =
        Arc::new(AuthStorage::in_memory(Vec::new(), AuthStorageContext::empty()).unwrap());
    let flaky = Arc::new(FlakyStore {
        inner,
        fail_reads: AtomicBool::new(true),
    });
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(flaky.clone()),
            models_path: ModelsPath::File(path),
            builtin_models: Some(Vec::new()),
            skip_initial_refresh: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let failure = runtime
        .get_available(Some("working-command"), AuthOperationOptions::default())
        .await;
    assert!(failure.is_err());
    assert!(runtime.get_error().is_some());

    flaky.fail_reads.store(false, Ordering::SeqCst);
    runtime
        .get_available(None, AuthOperationOptions::default())
        .await
        .unwrap();
    assert_eq!(runtime.get_error(), None);
}

struct GatedOAuth {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl OAuthAuth for GatedOAuth {
    fn name(&self) -> &str {
        "OAuth"
    }

    fn login<'a>(
        &'a self,
        _: &'a dyn AuthInteraction,
        _: LoginOptions<'a>,
        _: &'a tokio_util::sync::CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async { Err(AuthError::new(AuthErrorKind::OAuth, "unused")) })
    }

    fn refresh<'a>(
        &'a self,
        _: &'a OAuthCredential,
        _: &'a tokio_util::sync::CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            Ok(OAuthCredential {
                refresh: "new-refresh".into(),
                access: "new-access".into(),
                expires: (pixy_ai::utils::event_stream::now_ms() + 3_600_000) as f64,
                extra: Default::default(),
            })
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}

fn oauth_credential(access: &str, refresh: &str, expires: f64) -> Credential {
    Credential::OAuth(OAuthCredential {
        refresh: refresh.to_owned(),
        access: access.to_owned(),
        expires,
        extra: Default::default(),
    })
}

fn provider_config(
    oauth: Arc<dyn OAuthAuth>,
    stream: Option<Arc<pixy_core::core::provider_composer::ProviderStream>>,
) -> ProviderConfigInput {
    ProviderConfigInput {
        name: Some("OAuth Only".into()),
        base_url: Some("https://example.test/v1".into()),
        api: Some("openai-completions".into()),
        models: Some(vec![crate::support::definition(json!({
            "id": "oauth-model", "name": "OAuth Model", "reasoning": false, "input": ["text"],
            "contextWindow": 128000, "maxTokens": 4096,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
        }))]),
        oauth: Some(oauth),
        stream_simple: stream,
        ..Default::default()
    }
}

struct SessionFixture {
    _dir: TempDir,
    root: PathBuf,
    cwd: PathBuf,
    agent: PathBuf,
}

fn session_fixture() -> SessionFixture {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_owned();
    let cwd = root.join("project");
    let agent = root.join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent).unwrap();
    SessionFixture {
        _dir: dir,
        root,
        cwd,
        agent,
    }
}

async fn oauth_session(
    fixture: &SessionFixture,
    runtime: ModelRuntime,
) -> (
    pixy_core::core::agent_session::AgentSession,
    pixy_core::core::session_environment::SessionEnvironment,
    pixy_core::core::session_manager::SharedSession,
) {
    let environment = crate::session_support::environment(&fixture.root);
    let model = runtime
        .get_model("oauth-only-provider", "oauth-model")
        .unwrap()
        .model
        .clone();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        Default::default(),
        SettingsManagerCreateOptions::default(),
    )));
    let manager = pixy_core::core::session_manager::share_session(
        SessionManager::in_memory(&environment, NewSessionOptions::default(), Vec::new()).unwrap(),
    );
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &fixture.cwd,
        &fixture.agent,
        settings.clone(),
        DefaultResourceLoaderOptions {
            no_extensions: true,
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            no_context_files: true,
            ..Default::default()
        },
    );
    loader.reload(Default::default()).await.unwrap();
    let created = create_agent_session(
        &environment,
        CreateAgentSessionOptions {
            cwd: Some(fixture.cwd.clone()),
            agent_dir: Some(fixture.agent.clone()),
            model_runtime: Some(runtime),
            model: Some(model),
            settings_manager: Some(settings),
            session_manager: Some(manager.clone()),
            resource_loader: Some(Box::new(loader)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (created.session, environment, manager)
}

#[tokio::test]
async fn branch_summaries_let_the_runtime_resolve_the_stored_oauth_login() {
    let fixture = session_fixture();
    let environment = crate::session_support::environment(&fixture.root);
    let store: Arc<dyn CredentialStore> = Arc::new(
        AuthStorage::in_memory(
            [(
                "oauth-only-provider".to_owned(),
                oauth_credential(
                    "oauth-access",
                    "refresh",
                    (pixy_ai::utils::event_stream::now_ms() + 3_600_000) as f64,
                ),
            )],
            AuthStorageContext::empty(),
        )
        .unwrap(),
    );
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(store),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let requests = Requests::default();
    let recorded = requests.clone();
    let summary: AssistantMessage = serde_json::from_value(json!({
        "content": [{"type": "text", "text": "branch summary text"}],
        "api": "openai-completions", "provider": "oauth-only-provider", "model": "oauth-model",
        "usage": crate::summary_support::mock_usage(1, 1, 0, 0),
        "stopReason": "stop", "timestamp": 1,
    }))
    .unwrap();
    let (stream_fn, scripted) = scripted_stream_fn(summary, Vec::new());
    drop(recorded);
    let stream: Arc<pixy_core::core::provider_composer::ProviderStream> =
        Arc::new(move |model, context, options| {
            let future = stream_fn(model, context, options);
            futures::executor::block_on(future)
        });
    runtime
        .register_provider(
            "oauth-only-provider",
            provider_config(
                Arc::new(crate::support::TestOAuth {
                    name: "Subscription",
                    subscription: true,
                    refresh_signal: None,
                }),
                Some(stream),
            ),
        )
        .unwrap();
    let (session, _environment, manager) = oauth_session(&fixture, runtime).await;
    let target = append_user(&manager, "first branch");
    append_assistant(&manager, "first reply");
    append_user(&manager, "abandoned branch work");
    append_assistant(&manager, "abandoned reply");

    let result = session
        .navigate_tree(
            &target,
            NavigateTreeOptions {
                summarize: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let entry = result.summary_entry.expect("summary entry");
    assert!(
        entry["summary"]
            .as_str()
            .unwrap()
            .contains("branch summary text")
    );
    assert_eq!(scripted.len(), 1);
    assert_eq!(
        scripted.options(0).stream.api_key.as_deref(),
        Some("oauth-access")
    );
    session.dispose();
}

#[tokio::test]
async fn dispose_waits_until_the_rotated_oauth_token_is_saved() {
    let fixture = session_fixture();
    let environment = crate::session_support::environment(&fixture.root);
    let store: Arc<dyn CredentialStore> = Arc::new(
        AuthStorage::in_memory(
            [(
                "oauth-only-provider".to_owned(),
                oauth_credential(
                    "old-access",
                    "old-refresh",
                    (pixy_ai::utils::event_stream::now_ms() - 1000) as f64,
                ),
            )],
            AuthStorageContext::empty(),
        )
        .unwrap(),
    );
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(store.clone()),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    runtime
        .register_provider(
            "oauth-only-provider",
            provider_config(
                Arc::new(GatedOAuth {
                    started: started.clone(),
                    release: release.clone(),
                }),
                None,
            ),
        )
        .unwrap();
    let (session, environment, _manager) = oauth_session(&fixture, runtime).await;
    let unused: CreateAgentSessionRuntimeFactory = Arc::new(|_options| {
        Box::pin(async { Err("runtime replacement is not used in this test".into()) })
    });
    let runtime = Arc::new(AgentSessionRuntime::new(
        environment,
        session.clone(),
        AgentSessionRuntimeServices {
            cwd: fixture.cwd.clone(),
            agent_dir: fixture.agent.clone(),
        },
        unused,
        Vec::new(),
        None,
    ));

    let model_runtime = session.model_runtime().clone();
    let handle = tokio::runtime::Handle::current();
    let refreshing = tokio::task::spawn_blocking(move || {
        let runtime = model_runtime.lock();
        handle.block_on(runtime.get_auth("oauth-only-provider", AuthResolutionOverrides::default()))
    });
    started.notified().await;

    let disposed = Arc::new(AtomicBool::new(false));
    let flag = disposed.clone();
    let disposing = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime.dispose().await;
            flag.store(true, Ordering::SeqCst);
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!disposed.load(Ordering::SeqCst));

    release.notify_one();
    refreshing.await.unwrap().unwrap();
    disposing.await.unwrap();
    let saved = store
        .read("oauth-only-provider", AuthOperationOptions::default())
        .await
        .unwrap();
    let Some(Credential::OAuth(saved)) = saved else {
        panic!("expected an OAuth credential");
    };
    assert_eq!(saved.access, "new-access");
    assert_eq!(saved.refresh, "new-refresh");
}

struct EnterpriseOAuth;

impl OAuthAuth for EnterpriseOAuth {
    fn name(&self) -> &str {
        "Copilot OAuth"
    }

    fn login<'a>(
        &'a self,
        _: &'a dyn AuthInteraction,
        _: LoginOptions<'a>,
        _: &'a tokio_util::sync::CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async { Err(AuthError::new(AuthErrorKind::OAuth, "unused")) })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _: &'a tokio_util::sync::CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async move { Ok(credential.clone()) })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async move {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                base_url: Some("https://api.enterprise.githubcopilot.com".into()),
                ..Default::default()
            })
        })
    }
}

#[tokio::test]
async fn compaction_uses_the_auth_resolved_base_url_through_the_session_stream() {
    let fixture = session_fixture();
    let environment = crate::session_support::environment(&fixture.root);
    let store: Arc<dyn CredentialStore> = Arc::new(
        AuthStorage::in_memory(
            [(
                "oauth-only-provider".to_owned(),
                oauth_credential(
                    "enterprise-token",
                    "refresh-token",
                    (pixy_ai::utils::event_stream::now_ms() + 3_600_000) as f64,
                ),
            )],
            AuthStorageContext::empty(),
        )
        .unwrap(),
    );
    let mut runtime = ModelRuntime::create(
        &environment,
        CreateModelRuntimeOptions {
            credentials: Some(store),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let seen_base_url: Arc<Mutex<Option<String>>> = Arc::default();
    let sink = seen_base_url.clone();
    let stream: Arc<pixy_core::core::provider_composer::ProviderStream> = Arc::new(
        move |request_model, _context, _options| {
            *sink.lock() = Some(request_model.base_url.clone());
            let (sender, stream) = pixy_ai::types::AssistantMessageEventStream::channel();
            let message: AssistantMessage = serde_json::from_value(json!({
                "content": [{"type": "text", "text": "summary"}],
                "api": "copilot-regression", "provider": "oauth-only-provider", "model": "oauth-model",
                "usage": crate::summary_support::mock_usage(1, 1, 0, 0),
                "stopReason": "stop", "timestamp": 1,
            }))
            .unwrap();
            sender.end(SharedAssistantMessage::new(message));
            Ok(stream)
        },
    );
    let mut config = provider_config(Arc::new(EnterpriseOAuth), Some(stream));
    config.api = Some("copilot-regression".into());
    config.base_url = Some("https://api.individual.githubcopilot.com".into());
    runtime
        .register_provider("oauth-only-provider", config)
        .unwrap();
    let (session, _environment, manager) = oauth_session(&fixture, runtime).await;
    append_user(&manager, "message to compact");
    let assistant = {
        let mut message = crate::suite_support::with_timestamp(
            "assistant response to compact",
            pixy_ai::types::StopReason::Stop,
            2,
        );
        message.api = "copilot-regression".into();
        message.provider = "oauth-only-provider".into();
        message.model = "oauth-model".into();
        message.usage = crate::agent_session_compaction::usage_of(100);
        message
    };
    manager
        .lock()
        .append_message(CoreMessage::new(
            crate::agent_session_compaction::assistant_json(&assistant),
        ))
        .unwrap();
    session.refresh_context();
    session
        .settings_manager()
        .lock()
        .apply_overrides(&crate::agent_session_compaction::settings(
            json!({"compaction": {"keepRecentTokens": 1}}),
        ));

    session.compact(None).await.unwrap();

    assert_eq!(
        seen_base_url.lock().as_deref(),
        Some("https://api.enterprise.githubcopilot.com")
    );
    session.dispose();
}
