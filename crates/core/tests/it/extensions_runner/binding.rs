use super::*;
use pixy_ai::types::{Model, ThinkingLevel};
use pixy_core::core::{
    auth_storage::{AuthStorage, AuthStorageContext},
    model_config::ConfiguredModel,
    model_resolver::ScopedModel,
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions},
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn reflects_the_get_scoped_models_context_action() {
    let runner = runner();
    let ctx = runner.create_context();
    assert!(ctx.scoped_models().unwrap().is_empty());
    let scoped: Arc<[ScopedModel]> = [ScopedModel {
        model: Arc::new(serde_json::from_value::<ConfiguredModel>(json!({
            "id": "scoped-test", "name": "scoped-test", "provider": "test", "api": "openai-completions",
            "baseUrl": "https://example.invalid", "reasoning": true, "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 128000, "maxTokens": 8192,
        })).unwrap()),
        thinking_level: Some(ThinkingLevel::High),
    }].into();
    let bound = scoped.clone();
    runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                get_scoped_models: Some(Arc::new(move || bound.clone())),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        &runner.create_context().scoped_models().unwrap(),
        &scoped
    ));
}

#[tokio::test]
async fn exposes_current_abort_signal_on_extension_context() {
    let runner = runner();
    let signal = CancellationToken::new();
    let bound = signal.clone();
    runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                get_signal: Some(Arc::new(move || Some(bound.clone()))),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let ctx = runner.create_context();
    assert!(!ctx.signal().unwrap().unwrap().is_cancelled());
    signal.cancel();
    assert!(ctx.signal().unwrap().unwrap().is_cancelled());
}

#[test]
fn exposes_print_mode_and_has_ui_false_by_default() {
    let runner = runner();
    let ctx = runner.create_context();
    assert_eq!(ctx.mode().unwrap(), ExtensionMode::Print);
    assert!(!ctx.has_ui().unwrap());
}

#[tokio::test]
async fn exposes_project_trust_state_on_extension_context() {
    let runner = runner();
    runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                is_project_trusted: Some(Arc::new(|| false)),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!runner.create_context().is_project_trusted().unwrap());
}

struct TestUi;
impl ExtensionUIContext for TestUi {}

#[test]
fn exposes_rpc_mode_with_has_ui_true_when_provided() {
    let runner = runner();
    runner.set_ui_context(Some(Arc::new(TestUi)), ExtensionMode::Rpc);
    let ctx = runner.create_context();
    assert_eq!(ctx.mode().unwrap(), ExtensionMode::Rpc);
    assert!(ctx.has_ui().unwrap());
}

#[test]
fn exposes_tui_mode_with_has_ui_true_when_provided() {
    let runner = runner();
    runner.set_ui_context(Some(Arc::new(TestUi)), ExtensionMode::Tui);
    let ctx = runner.create_context();
    assert_eq!(ctx.mode().unwrap(), ExtensionMode::Tui);
    assert!(ctx.has_ui().unwrap());
}

async fn in_memory_runtime() -> ModelRuntime {
    ModelRuntime::create(
        &SessionEnvironment::new("/work", "/home", |_| None),
        CreateModelRuntimeOptions {
            credentials: Some(Arc::new(
                AuthStorage::in_memory([], AuthStorageContext::empty()).unwrap(),
            )),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn provider_config(id: &str) -> ProviderConfig {
    ProviderConfig {
        base_url: Some("https://provider.test/v1".into()),
        api_key: Some("provider-test-key".into()),
        api: Some("openai-completions".into()),
        models: Some(vec![serde_json::from_value(json!({
            "id": id, "name": "Instant Model", "reasoning": false, "input": ["text"],
            "cost": {
                "input": 1, "output": 2, "cacheRead": 0.1, "cacheWrite": 1.25,
                "tiers": [{"inputTokensAbove": 272000, "input": 2, "output": 3, "cacheRead": 0.2, "cacheWrite": 2.5}],
            },
            "contextWindow": 128000, "maxTokens": 4096,
        })).unwrap()]),
        ..Default::default()
    }
}

#[tokio::test]
async fn bind_core_ignores_invalid_queued_registrations_and_reports_extension_error() {
    let runner = runner();
    runner
        .register_extension("/tmp/broken-extension.ts", |api| {
            api.register_provider(
                "broken-provider",
                ProviderConfig {
                    stream_simple: Some(Arc::new(|_, _, _| panic!("should not run"))),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    let runtime = Arc::new(Mutex::new(in_memory_runtime().await));
    let errors = errors(&runner);
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        *errors.lock(),
        [ExtensionError {
            extension_path: "/tmp/broken-extension.ts".into(),
            event: "register_provider".into(),
            error: "Provider broken-provider: \"api\" is required when registering streamSimple."
                .into(),
        }]
    );
    let mut runtime = Arc::into_inner({
        drop(runner);
        runtime
    })
    .unwrap()
    .into_inner();
    runtime
        .refresh(ModelsRefreshOptions::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn pre_bind_unregister_removes_all_queued_registrations_for_a_provider() {
    let runner = runner();
    runner
        .register_extension("provider", |api| {
            api.register_provider("queued-provider", provider_config("instant-model"))?;
            api.register_provider("queued-provider", provider_config("instant-model-2"))?;
            api.register_provider("other-provider", provider_config("instant-model"))?;
            api.unregister_provider("queued-provider")
        })
        .unwrap();
    let bound = Arc::new(Mutex::new(Vec::new()));
    let names = bound.clone();
    runner
        .bind_core(CoreBindings {
            providers: ProviderActions {
                register_provider: Some(Arc::new(move |name, _| {
                    names.lock().push(name.to_owned());
                    Ok(())
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(*bound.lock(), ["other-provider"]);
}

#[tokio::test]
async fn post_bind_register_and_unregister_take_effect_immediately() {
    let runner = runner();
    let mut retained = None;
    runner
        .register_extension("instant", |api| {
            retained = Some(api);
            Ok(())
        })
        .unwrap();
    let api = retained.unwrap();

    runner
        .bind_core(CoreBindings {
            model_runtime: Some(Arc::new(Mutex::new(in_memory_runtime().await))),
            ..Default::default()
        })
        .await
        .unwrap();

    api.register_provider("instant-provider", provider_config("instant-model"))
        .unwrap();
    let ctx = runner.create_context();
    let model = ctx
        .with_model_registry(|registry| registry.find("instant-provider", "instant-model"))
        .unwrap()
        .unwrap();
    let model: &Model = &model.model;
    let [tier] = model.cost.tiers.as_slice() else {
        panic!("Expected one price tier");
    };
    assert_eq!(tier.input_tokens_above, 272000);
    assert_eq!(
        (
            tier.rates.input,
            tier.rates.output,
            tier.rates.cache_read,
            tier.rates.cache_write
        ),
        (2.0, 3.0, 0.2, 2.5)
    );
    api.unregister_provider("instant-provider").unwrap();
    assert!(
        ctx.with_model_registry(|registry| registry.find("instant-provider", "instant-model"))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn passes_fork_options_through_to_the_bound_handler() {
    let runner = runner();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captured = calls.clone();
    runner.bind_command_context(Some(ExtensionCommandContextActions {
        fork: Some(Arc::new(move |(id, options)| {
            captured
                .lock()
                .push((id, options.map(|options| options.position)));
            Box::pin(async { Ok(SessionChange { cancelled: false }) })
        })),
        ..Default::default()
    }));

    let ctx = runner.create_command_context();
    ctx.fork("entry-1", None).await.unwrap();
    ctx.fork(
        "entry-2",
        Some(ForkOptions {
            position: Some(ForkPosition::At),
            with_session: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        *calls.lock(),
        [
            ("entry-1".into(), None),
            ("entry-2".into(), Some(Some(ForkPosition::At)))
        ]
    );
}

#[tokio::test]
async fn queued_native_provider_replaces_legacy_provider_on_bind() {
    let runner = runner();
    runner
        .register_extension("providers", |api| {
            let native = NativeProvider::new("same-provider", "Native", Default::default());
            api.register_native_provider(native)?;
            api.register_provider("same-provider", provider_config("instant-model"))
        })
        .unwrap();
    let runtime = Arc::new(Mutex::new(in_memory_runtime().await));
    runner
        .bind_core(CoreBindings {
            model_runtime: Some(runtime.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    let runtime = runtime.lock();
    assert_eq!(
        runtime.get_provider("same-provider").unwrap().name,
        "Native"
    );
    assert!(
        runtime
            .get_model("same-provider", "instant-model")
            .is_none()
    );
    assert!(
        runtime
            .get_registered_provider_config("same-provider")
            .is_none()
    );
    assert_eq!(
        runtime.get_registered_provider_ids().collect::<Vec<_>>(),
        ["same-provider"]
    );
}

#[tokio::test]
async fn blocking_ui_prompt_does_not_wait_for_its_observers() {
    use std::time::Duration;
    use tokio::{sync::mpsc, time::timeout};

    let runner = runner();
    runner.set_ui_context(Some(Arc::new(TestUi)), ExtensionMode::Tui);
    let (events, mut observed) = mpsc::unbounded_channel();
    let prompt_finished = CancellationToken::new();

    runner
        .register_extension("ui-observers", |api| {
            let start = events.clone();
            let finished = prompt_finished.clone();
            api.on::<UiPromptStartEvent>(move |event, _| {
                let start = start.clone();
                let finished = finished.clone();
                Box::pin(async move {
                    assert_eq!(event.0.kind, UiPromptKind::Confirm);
                    start.send("start").unwrap();
                    finished.cancelled().await;
                    Ok(None)
                })
            })?;
            api.on_sync::<UiPromptEndEvent>(move |event, _| {
                assert_eq!(event.0.title.as_deref(), Some("Confirm"));
                events.send("end").unwrap();
                prompt_finished.cancel();
                Ok(None)
            })?;
            Ok(())
        })
        .unwrap();

    let ui = runner.get_ui_context();
    let response = timeout(
        Duration::from_secs(1),
        ui.prompt(UiRequest::Confirm {
            title: "Confirm".into(),
            message: "Confirm this action".into(),
            dialog: DialogOptions::default(),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(response, UiResponse::Confirmed(false)));
    let ordered = timeout(Duration::from_secs(1), async {
        [
            observed.recv().await.unwrap(),
            observed.recv().await.unwrap(),
        ]
    })
    .await
    .unwrap();
    assert_eq!(ordered, ["start", "end"]);
}
