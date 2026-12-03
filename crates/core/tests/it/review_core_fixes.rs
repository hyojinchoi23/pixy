use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use pixy_agent::types::AgentMessage;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{SimpleStreamOptions, StopReason},
};
use pixy_core::core::{
    agent_session::{AgentSession, AgentSessionEvent, ExtensionBindings, NavigateTreeOptions},
    extensions::{
        BeforeAgentStartEvent, BeforeProviderHeadersEvent, InputEvent, MessageEndEvent,
        MessageEndEventResult, SessionBeforeTreeEvent,
    },
    messages::AgentMessage as CoreMessage,
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath, StreamApi},
    models_store::InMemoryCodingAgentModelsStore,
    provider_composer::ProviderConfigInput,
    resource_loader::{
        DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
        ResourceLoaderReloadOptions,
    },
    session_environment::SessionEnvironment,
    session_manager::{NewSessionOptions, SessionManager, SessionStorage},
    settings_manager::{SettingsManager, SettingsManagerCreateOptions},
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::{
    agent_session_tool_orchestration::orchestrator,
    session_support::{
        Harness, HarnessOptions, create_harness, environment, factory, message_text,
        provider_config_for,
    },
};

fn reply(text: &str) -> FauxResponseStep {
    faux_assistant_message(text, FauxAssistantMessageOptions::default()).into()
}

#[tokio::test]
async fn a_headers_hook_can_ask_whether_the_project_is_trusted() {
    let asked = Arc::new(AtomicBool::new(false));
    let seen = asked.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let seen = seen.clone();
            api.on::<BeforeProviderHeadersEvent>(move |_event, ctx| {
                let seen = seen.clone();
                let trusted = ctx.is_project_trusted();
                Box::pin(async move {
                    trusted?;
                    seen.store(true, Ordering::SeqCst);
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("done")]);
    tokio::time::timeout(
        Duration::from_secs(20),
        harness.session.prompt("hi", Default::default()),
    )
    .await
    .expect("the request must not wait on a lock held across the hook")
    .unwrap();
    assert!(asked.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_prompt_fails_when_the_session_file_cannot_be_written() {
    let dir = TempDir::new().unwrap();
    let env = environment(dir.path());
    let sessions = dir.path().join("sessions");
    let manager = Arc::new(Mutex::new(
        SessionManager::create(&env, Some(&sessions), NewSessionOptions::default()).unwrap(),
    ));
    let harness = create_harness(HarnessOptions {
        session_manager: Some(manager),
        ..Default::default()
    })
    .await;
    let _ = fs::remove_dir_all(&sessions);
    fs::write(&sessions, "not a directory").unwrap();
    harness.set_responses(vec![reply("never stored")]);

    let result = harness.session.prompt("hi", Default::default()).await;

    assert!(result.is_err(), "storage failure must reach the caller");
    let stored_user = harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .any(|entry| entry["type"] == "message" && entry["message"]["role"] == "user");
    assert!(!stored_user);
}

#[tokio::test]
async fn relative_system_prompt_files_resolve_against_the_session_directory() {
    let dir = TempDir::new().unwrap();
    let env = environment(dir.path());
    let cwd = dir.path().join("project");
    let agent_dir = dir.path().join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    fs::write(cwd.join("only-in-session-cwd.md"), "session prompt body").unwrap();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &env,
        Default::default(),
        SettingsManagerCreateOptions::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &env,
        &cwd,
        &agent_dir,
        settings,
        DefaultResourceLoaderOptions {
            system_prompt: Some("only-in-session-cwd.md".into()),
            append_system_prompt: Some(vec!["only-in-session-cwd.md".into()]),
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

    assert_eq!(loader.get_system_prompt(), Some("session prompt body"));
    assert_eq!(
        loader.get_system_prompt_source(),
        Some(cwd.join("only-in-session-cwd.md").as_path())
    );
    assert_eq!(loader.get_append_system_prompt(), ["session prompt body"]);
    assert_eq!(
        loader.get_append_system_prompt_sources(),
        [cwd.join("only-in-session-cwd.md")]
    );
}

async fn converse(harness: &Harness, prompts: &[&str]) {
    for prompt in prompts {
        harness.set_responses(vec![reply(&format!("answer to {prompt}"))]);
        harness
            .session
            .prompt(prompt, Default::default())
            .await
            .unwrap();
        harness.session.wait_for_idle().await;
    }
}

#[tokio::test]
async fn a_prompt_is_refused_while_a_branch_summary_is_being_prepared() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (signal, gate) = (entered.clone(), release.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let signal = signal.clone();
            let gate = gate.clone();
            api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                let signal = signal.clone();
                let gate = gate.clone();
                Box::pin(async move {
                    signal.notify_one();
                    gate.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    converse(&harness, &["one", "two"]).await;
    let first_user = harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .unwrap();

    let session = harness.session.clone();
    let navigation = tokio::spawn(async move {
        session
            .navigate_tree(
                &first_user,
                NavigateTreeOptions {
                    summarize: true,
                    ..Default::default()
                },
            )
            .await
    });
    entered.notified().await;
    harness.set_responses(vec![reply("must not run")]);
    let refused = harness.session.prompt("late", Default::default()).await;
    release.notify_one();
    let _ = navigation.await.unwrap();

    let message = refused.expect_err("a prompt during tree navigation must be refused");
    assert!(message.contains("compaction is in progress"), "{message}");
}

fn hang_once_hook(
    counter: Arc<AtomicUsize>,
) -> impl Fn(&mut BeforeAgentStartEvent) -> bool + Send + Sync + 'static {
    move |_event| counter.fetch_add(1, Ordering::SeqCst) == 0
}

#[tokio::test]
async fn cancelling_a_prompt_while_before_agent_start_runs_leaves_the_session_usable() {
    let calls = Arc::new(AtomicUsize::new(0));
    let hang = hang_once_hook(calls.clone());
    let hang = Arc::new(hang);
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let hang = hang.clone();
            api.on::<BeforeAgentStartEvent>(move |event, _ctx| {
                let hangs = hang(event);
                Box::pin(async move {
                    if hangs {
                        std::future::pending::<()>().await;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("after cancel")]);

    let cancelled = tokio::time::timeout(
        Duration::from_millis(150),
        harness.session.prompt("first", Default::default()),
    )
    .await;
    assert!(cancelled.is_err());

    tokio::time::timeout(Duration::from_secs(5), harness.session.abort())
        .await
        .expect("abort must see an idle session after the prompt future was dropped");
    tokio::time::timeout(
        Duration::from_secs(10),
        harness.session.prompt("second", Default::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(harness.roles().contains(&"assistant".to_owned()));
}

#[tokio::test]
async fn cancelling_a_prompt_during_input_hooks_does_not_block_tree_navigation() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let counter = counter.clone();
            api.on::<InputEvent>(move |_event, _ctx| {
                let hangs = counter.fetch_add(1, Ordering::SeqCst) == 1;
                Box::pin(async move {
                    if hangs {
                        std::future::pending::<()>().await;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    converse(&harness, &["one"]).await;
    let first_user = harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .unwrap();
    let cancelled = tokio::time::timeout(
        Duration::from_millis(150),
        harness.session.prompt("second", Default::default()),
    )
    .await;
    assert!(cancelled.is_err());

    let navigated = harness
        .session
        .navigate_tree(&first_user, NavigateTreeOptions::default())
        .await;

    assert!(navigated.is_ok(), "{navigated:?}");
}

#[tokio::test]
async fn catalog_models_of_every_ported_api_have_a_stream() {
    for (api, expected) in [
        ("google-generative-ai", StreamApi::GoogleGenerativeAi),
        ("google-vertex", StreamApi::GoogleVertex),
        ("mistral-conversations", StreamApi::MistralConversations),
    ] {
        let dir = TempDir::new().unwrap();
        let env = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
        fs::write(
            dir.path().join("models.json"),
            json!({"providers": {"custom": {
                "baseUrl": "https://example.test/v1",
                "api": api,
                "apiKey": "test-key",
                "models": [{"id": "local"}],
            }}})
            .to_string(),
        )
        .unwrap();
        let runtime = ModelRuntime::create(
            &env,
            CreateModelRuntimeOptions {
                models_path: ModelsPath::File("models.json".into()),
                builtin_models: Some(Vec::new()),
                models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
                credentials: Some(crate::support::storage([])),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let model = runtime.get_model("custom", "local").unwrap();
        let request = runtime
            .prepare_request(model, SimpleStreamOptions::default(), None, None)
            .await
            .unwrap();
        assert_eq!(request.api, expected);
    }
}

#[tokio::test]
async fn reload_does_not_hold_the_loader_lock_while_resources_load() {
    let slot: Arc<Mutex<Option<AgentSession>>> = Arc::new(Mutex::new(None));
    let reached = Arc::new(AtomicBool::new(false));
    let (observer, flag) = (slot.clone(), reached.clone());
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |_api| {
            if let Some(session) = observer.lock().clone() {
                session.with_resource_loader(|loader| loader.get_agents_files().len());
                flag.store(true, Ordering::SeqCst);
            }
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *slot.lock() = Some(harness.session.clone());
    let session = harness.session.clone();

    let reload = tokio::spawn(async move { session.reload(Default::default()).await });
    let finished = tokio::time::timeout(Duration::from_secs(10), reload).await;

    assert!(
        finished.is_ok(),
        "reload waits on a loader lock held by itself"
    );
    assert!(reached.load(Ordering::SeqCst));
}

fn provider_for(harness: &Harness) -> ProviderConfigInput {
    provider_config_for(&harness.faux)
}

#[tokio::test]
async fn reload_drops_providers_registered_by_removed_extensions() {
    let registers = Arc::new(AtomicBool::new(true));
    let flag = registers.clone();
    let holder: Arc<Mutex<Option<ProviderConfigInput>>> = Arc::new(Mutex::new(None));
    let source = holder.clone();
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            if flag.load(Ordering::SeqCst)
                && let Some(config) = source.lock().clone()
            {
                api.register_provider("ext-owned", config)?;
            }
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    *holder.lock() = Some(provider_for(&harness));
    harness.session.reload(Default::default()).await.unwrap();
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    assert!(
        harness
            .session
            .model_runtime()
            .lock()
            .get_provider("ext-owned")
            .is_some()
    );

    registers.store(false, Ordering::SeqCst);
    harness.session.reload(Default::default()).await.unwrap();

    assert!(
        harness
            .session
            .model_runtime()
            .lock()
            .get_provider("ext-owned")
            .is_none()
    );
}

fn replaced_text() -> &'static str {
    "REPLACED BY EXTENSION"
}

#[tokio::test]
async fn message_end_replacements_reach_turn_end_and_agent_end_subscribers() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(|api| {
            api.on_sync::<MessageEndEvent>(|event, _ctx| {
                if event.message["role"] != "assistant" {
                    return Ok(None);
                }
                let mut message = (*event.message).clone();
                message["content"] = json!([{"type": "text", "text": replaced_text()}]);
                Ok(Some(MessageEndEventResult {
                    message: Some(CoreMessage::new(message)),
                }))
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    harness.set_responses(vec![reply("original")]);
    harness
        .session
        .prompt("hi", Default::default())
        .await
        .unwrap();

    let events = harness.events.lock();
    let observed: Vec<(&str, String)> = events
        .iter()
        .filter_map(|event| match event {
            AgentSessionEvent::MessageEnd { message } if is_assistant(message) => {
                Some(("message_end", message_text(message)))
            }
            AgentSessionEvent::TurnEnd { message, .. } => Some(("turn_end", message_text(message))),
            AgentSessionEvent::AgentEnd { messages, .. } => messages
                .iter()
                .rev()
                .find(|message| is_assistant(message))
                .map(|message| ("agent_end", message_text(message))),
            _ => None,
        })
        .collect();
    assert_eq!(observed.len(), 3, "{observed:?}");
    for (name, text) in observed {
        assert_eq!(text, replaced_text(), "{name}");
    }
}

fn is_assistant(message: &AgentMessage) -> bool {
    crate::session_support::role_of(message) == "assistant"
}

#[tokio::test]
async fn nested_tool_call_records_are_on_the_tool_result_from_its_first_event() {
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
            vec![faux_tool_call("run_tools", json!({}), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        reply("done"),
    ]);
    harness
        .session
        .prompt("go", Default::default())
        .await
        .unwrap();

    let events = harness.events.lock();
    let mut checked = 0;
    for event in events.iter() {
        let message = match event {
            AgentSessionEvent::MessageStart { message }
            | AgentSessionEvent::MessageEnd { message } => message,
            _ => continue,
        };
        let value = serde_json::to_value(message).unwrap();
        if value["role"] != "toolResult" {
            continue;
        }
        checked += 1;
        assert!(
            value["nestedCalls"]["calls"].is_array(),
            "event without nested calls: {value}"
        );
    }
    assert_eq!(checked, 2);
}

#[tokio::test]
async fn a_theme_without_colors_is_reported_and_left_out() {
    let dir = TempDir::new().unwrap();
    let env = environment(dir.path());
    let cwd = dir.path().join("project");
    let agent_dir = dir.path().join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent_dir).unwrap();
    let theme = dir.path().join("broken.json");
    fs::write(&theme, r#"{"name": "broken"}"#).unwrap();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &env,
        Default::default(),
        SettingsManagerCreateOptions::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &env,
        &cwd,
        &agent_dir,
        settings,
        DefaultResourceLoaderOptions {
            additional_theme_paths: vec![theme.to_string_lossy().into_owned()],
            no_skills: true,
            no_prompt_templates: true,
            no_context_files: true,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();

    let themes = loader.get_themes();
    assert!(themes.themes.iter().all(|theme| theme.name != "broken"));
    assert!(
        themes
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("colors"))
    );
}

#[tokio::test]
async fn summaries_without_an_injected_stream_use_the_models_own_api() {
    let harness = create_harness(HarnessOptions::default()).await;
    let mut model = (*harness.model()).clone();
    model.api = "google-generative-ai".into();
    let options = pixy_core::core::compaction::SummarizationOptions::default();

    let result =
        pixy_core::core::compaction::generate_summary(&[], &Arc::new(model), None, None, &options)
            .await;

    let message = result.expect_err("no api key was given").to_string();
    assert!(!message.contains("No stream function"), "{message}");
}

fn installed_package(root: &std::path::Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("package.json"), r#"{"name": "installed"}"#).unwrap();
}

#[test]
fn already_installed_temporary_and_legacy_global_npm_packages_are_found() {
    use pixy_core::core::{
        package_manager::{DefaultPackageManager, PackageManagerOptions},
        source_info::SourceScope,
    };
    use sha2::{Digest, Sha256};

    let dir = TempDir::new().unwrap();
    let env = environment(dir.path());
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    let legacy_root = dir.path().join("global-root");
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &env,
        Default::default(),
        SettingsManagerCreateOptions::default(),
    )));
    settings.lock().set_npm_command(Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("echo '{}'", legacy_root.display()),
        "sh".into(),
    ]));
    let manager = DefaultPackageManager::new(PackageManagerOptions {
        environment: env.clone(),
        cwd: dir.path().to_owned(),
        agent_dir: agent.clone(),
        settings_manager: settings,
        builtin_extensions: Vec::new(),
    });

    let digest = hex::encode(Sha256::digest(b"npm-"));
    let temporary = agent
        .join("tmp/extensions/npm")
        .join(&digest[..8])
        .join("node_modules/cached-pkg");
    installed_package(&temporary);
    installed_package(&legacy_root.join("legacy-pkg"));

    assert_eq!(
        manager
            .get_installed_path("npm:cached-pkg", SourceScope::Temporary)
            .unwrap(),
        Some(temporary)
    );
    #[cfg(unix)]
    assert_eq!(
        manager
            .get_installed_path("npm:legacy-pkg", SourceScope::User)
            .unwrap(),
        Some(legacy_root.join("legacy-pkg"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_runtime_lock_is_free_while_a_request_waits_for_its_credential() {
    use pixy_ai::types::TranscriptContext;
    use pixy_core::core::sdk::runtime_stream_fn;

    let dir = TempDir::new().unwrap();
    let env = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let slow_credential = "!sleep 1 && echo placeholder";
    fs::write(
        dir.path().join("models.json"),
        json!({"providers": {"custom": {
            "baseUrl": "http://127.0.0.1:9/v1",
            "api": "openai-completions",
            "apiKey": slow_credential,
            "models": [{"id": "local"}],
        }}})
        .to_string(),
    )
    .unwrap();
    let runtime = ModelRuntime::create(
        &env,
        CreateModelRuntimeOptions {
            models_path: ModelsPath::File("models.json".into()),
            builtin_models: Some(Vec::new()),
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            credentials: Some(crate::support::storage([])),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let model = runtime.get_model("custom", "local").unwrap().model.clone();
    let runtime = Arc::new(Mutex::new(runtime));
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &env,
        Default::default(),
        Default::default(),
    )));
    let runner = Arc::new(pixy_core::core::extensions::ExtensionRunner::new(
        env.clone(),
    ));
    let stream = runtime_stream_fn(runtime.clone(), settings, runner);
    let context = TranscriptContext {
        messages: Vec::new(),
    };
    let request = tokio::spawn(stream(model, context, SimpleStreamOptions::default()));
    tokio::time::sleep(Duration::from_millis(300)).await;

    let probe = runtime.clone();
    let free = std::thread::spawn(move || probe.try_lock_for(Duration::from_millis(200)).is_some())
        .join()
        .unwrap();

    assert!(
        free,
        "the request holds the runtime lock while it waits for auth"
    );
    request.abort();
}

#[tokio::test]
async fn dropping_a_tree_navigation_releases_its_reservation() {
    let entered = Arc::new(Notify::new());
    let (signal, flag) = (entered.clone(), Arc::new(AtomicBool::new(false)));
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| {
            let signal = signal.clone();
            let flag = flag.clone();
            api.on::<SessionBeforeTreeEvent>(move |_event, _ctx| {
                let signal = signal.clone();
                let flag = flag.clone();
                Box::pin(async move {
                    signal.notify_one();
                    if !flag.swap(true, Ordering::SeqCst) {
                        std::future::pending::<()>().await;
                    }
                    Ok(None)
                })
            })?;
            Ok(())
        })],
        ..Default::default()
    })
    .await;
    converse(&harness, &["one", "two"]).await;
    let first_user = harness
        .session_manager
        .lock()
        .get_entries()
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .unwrap();
    let session = harness.session.clone();
    let navigation = tokio::spawn(async move {
        session
            .navigate_tree(
                &first_user,
                NavigateTreeOptions {
                    summarize: true,
                    ..Default::default()
                },
            )
            .await
    });
    entered.notified().await;
    assert!(harness.session.is_compacting());

    navigation.abort();
    let _ = navigation.await;

    assert!(!harness.session.is_compacting());
}
