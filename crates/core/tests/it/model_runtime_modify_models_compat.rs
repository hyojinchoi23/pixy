use std::sync::Arc;

use pixy_ai::auth::types::{
    ApiKeyAuth, ApiKeyCredential, AuthContext, AuthEvent, AuthFuture, AuthInteraction, AuthPrompt,
    AuthResult, AuthType, Credential, LoginOptions, ModelAuth, OAuthCredential, ProviderAuth,
};
use pixy_core::core::{
    model_registry::ModelRegistry,
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions},
    provider_composer::ModelProvider,
};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::support::{TestOAuth, environment, model, model_value, storage};

fn native_model(base_url: &str) -> pixy_core::core::model_config::ConfiguredModel {
    let mut value = model_value("extension-native", "native");
    value["baseUrl"] = json!(base_url);
    value["reasoning"] = json!(false);
    value["contextWindow"] = json!(1000);
    value["maxTokens"] = json!(100);
    model(value)
}

#[tokio::test]
async fn marks_a_native_provider_with_a_stored_credential_as_configured_when_it_registers() {
    let dir = TempDir::new().unwrap();
    let credentials = storage([(
        "extension-native".to_owned(),
        Credential::OAuth(OAuthCredential {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: pixy_ai::utils::event_stream::now_ms() as f64 + 3_600_000.0,
            extra: Default::default(),
        }),
    )]);
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut provider = ModelProvider::new(
        "extension-native",
        "Extension Native",
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(TestOAuth {
                name: "Native OAuth",
                subscription: false,
                refresh_signal: None,
            })),
        },
    );
    provider.models = vec![Arc::new(native_model("https://example.test/v1"))];

    runtime.register_native_provider(provider).unwrap();

    assert!(runtime.has_configured_auth("extension-native"));
    assert!(runtime.is_using_oauth("extension-native"));
    assert!(
        runtime
            .get_available_snapshot()
            .iter()
            .any(|model| model.provider == "extension-native" && model.id == "native")
    );
    runtime
        .refresh(ModelsRefreshOptions {
            allow_network: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(runtime.has_configured_auth("extension-native"));
}

#[tokio::test]
async fn applies_models_json_overrides_above_native_providers() {
    let dir = TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    std::fs::write(
        &models_path,
        json!({"providers": {"extension-native": {
            "modelOverrides": {"native": {"contextWindow": 4242}},
        }}})
        .to_string(),
    )
    .unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::File(models_path),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut provider = ModelProvider::new(
        "extension-native",
        "Extension Native",
        ProviderAuth::default(),
    );
    provider.models = vec![Arc::new(native_model("https://native.test/v1"))];

    runtime.register_native_provider(provider).unwrap();

    assert_eq!(
        runtime
            .get_model("extension-native", "native")
            .unwrap()
            .context_window,
        4242
    );
}

struct NativeSetup;

impl ApiKeyAuth for NativeSetup {
    fn name(&self) -> &str {
        "Native setup"
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            let key = interaction
                .prompt(
                    AuthPrompt::Secret {
                        message: "API key".into(),
                        placeholder: None,
                    },
                    signal.clone(),
                )
                .await?;
            Ok(ApiKeyCredential {
                key: Some(key),
                env: None,
            })
        })
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            Ok(credential
                .and_then(|credential| credential.key.clone())
                .map(|key| AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(key),
                        base_url: Some("https://resolved.test/v1".into()),
                        ..Default::default()
                    },
                    env: None,
                    source: Some("stored native key".into()),
                }))
        })
    }
}

struct Secret;

impl AuthInteraction for Secret {
    fn prompt(&self, _prompt: AuthPrompt, _signal: CancellationToken) -> AuthFuture<'_, String> {
        Box::pin(async { Ok("secret".to_owned()) })
    }

    fn notify(&self, _event: AuthEvent) {}
}

#[tokio::test]
async fn registers_native_pi_ai_providers_with_their_auth_implementation() {
    let dir = TempDir::new().unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut provider = ModelProvider::new(
        "extension-native",
        "Extension Native",
        ProviderAuth {
            api_key: Some(Arc::new(NativeSetup)),
            oauth: None,
        },
    );
    provider.models = vec![Arc::new(native_model("https://fallback.test/v1"))];

    runtime.register_native_provider(provider).unwrap();

    {
        let registry = ModelRegistry::new(&mut runtime);
        assert!(registry.get_provider("extension-native").is_some());
        assert!(
            registry
                .get_registered_native_provider("extension-native")
                .is_some()
        );
        assert!(
            registry
                .get_registered_provider_ids()
                .contains(&"extension-native".to_owned())
        );
        assert!(registry.find("extension-native", "native").is_some());
    }

    let runtime = parking_lot::Mutex::new(runtime);
    pixy_core::core::model_runtime::login_shared(
        &runtime,
        "extension-native",
        AuthType::ApiKey,
        &Secret,
        LoginOptions::default(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let mut runtime = runtime.into_inner();
    let mut registry = ModelRegistry::new(&mut runtime);
    let auth = registry
        .get_provider_auth("extension-native")
        .await
        .unwrap()
        .expect("auth");
    assert_eq!(auth.auth.api_key.as_deref(), Some("secret"));
    assert_eq!(
        auth.auth.base_url.as_deref(),
        Some("https://resolved.test/v1")
    );

    registry.unregister_provider("extension-native");
    assert!(registry.get_provider("extension-native").is_none());
}

struct FixedKey;

impl ApiKeyAuth for FixedKey {
    fn name(&self) -> &str {
        "Native key"
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth {
                    api_key: Some("key".into()),
                    ..Default::default()
                },
                env: None,
                source: Some("native".into()),
            }))
        })
    }
}

#[tokio::test]
async fn preserves_native_deferred_methods_through_provider_overlays() {
    use parking_lot::Mutex;
    use pixy_ai::types::{
        AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, DeferredFetchOptions,
        DeferredHandle, Model, SharedAssistantMessage, StopReason, StreamError, StreamOptions,
    };

    let dir = TempDir::new().unwrap();
    let models_path = dir.path().join("models.json");
    std::fs::write(
        &models_path,
        json!({"providers": {"extension-native-deferred": {"baseUrl": "https://overlay.test/v1"}}})
            .to_string(),
    )
    .unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::File(models_path),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut native = model_value("extension-native-deferred", "native-deferred");
    native["baseUrl"] = json!("https://native.test/v1");
    native["reasoning"] = json!(false);
    native["contextWindow"] = json!(1000);
    native["maxTokens"] = json!(100);
    type FetchSeen = Arc<Mutex<Option<(String, DeferredFetchOptions)>>>;
    type CancelSeen = Arc<Mutex<Option<(String, StreamOptions)>>>;
    let fetched: FetchSeen = Arc::default();
    let cancelled: CancelSeen = Arc::default();
    let (fetch_sink, cancel_sink) = (fetched.clone(), cancelled.clone());
    let mut provider = ModelProvider::new(
        "extension-native-deferred",
        "Extension Native Deferred",
        ProviderAuth {
            api_key: Some(Arc::new(FixedKey)),
            oauth: None,
        },
    )
    .with_deferred(
        Arc::new(move |model: Arc<Model>, _handle: DeferredHandle, options: DeferredFetchOptions| {
            *fetch_sink.lock() = Some((model.base_url.clone(), options));
            let message: AssistantMessage = serde_json::from_value(json!({
                "content": [], "api": model.api, "provider": model.provider, "model": model.id,
                "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                "stopReason": "stop", "timestamp": 0,
            }))
            .unwrap();
            let shared = SharedAssistantMessage::new(message);
            let (sender, stream) = AssistantMessageEventStream::channel();
            sender.push(AssistantMessageEvent::Start {
                partial: shared.clone(),
            });
            sender.finish(
                AssistantMessageEvent::Done {
                    reason: StopReason::Stop,
                    message: shared.clone(),
                },
                shared,
            );
            Ok::<_, StreamError>(stream)
        }),
        Arc::new(move |model: Arc<Model>, handle: DeferredHandle, options: StreamOptions| {
            *cancel_sink.lock() = Some((handle.id.clone(), options));
            let _ = model;
            Box::pin(async { Ok::<_, StreamError>(()) })
        }),
    );
    provider.models = vec![Arc::new(model(native))];
    runtime.register_native_provider(provider).unwrap();
    let composed = runtime
        .get_model("extension-native-deferred", "native-deferred")
        .expect("composed model")
        .model
        .clone();
    let handle = |id: &str| DeferredHandle {
        provider: composed.provider.clone(),
        model_id: composed.id.clone(),
        api: composed.api.clone(),
        id: id.to_owned(),
        expires_at: None,
        poll_after_ms: None,
        data: None,
    };
    let transform = |label: &'static str| -> Arc<pixy_core::core::model_runtime::TransformHeaders> {
        Arc::new(move |mut headers| {
            headers.insert("X-Transformed".into(), Some(label.to_owned()));
            Box::pin(async move { Ok(headers) })
        })
    };
    let mut fetch_options = DeferredFetchOptions {
        wait: Some(25),
        ..Default::default()
    };
    fetch_options
        .stream
        .headers
        .insert("X-Fetch".into(), Some("fetch".to_owned()));

    let stream = runtime
        .fetch_deferred(
            composed.clone(),
            handle("fetch-id"),
            fetch_options,
            Some(&*transform("fetch")),
        )
        .await
        .unwrap();
    stream.result().await.unwrap();
    let cancel_options = StreamOptions {
        timeout_ms: Some(100),
        ..Default::default()
    };
    runtime
        .cancel_deferred(
            composed.clone(),
            handle("cancel-id"),
            cancel_options,
            Some(&*transform("cancel")),
        )
        .await
        .unwrap();

    let (base_url, options) = fetched.lock().clone().expect("fetched");
    assert_eq!(base_url, "https://overlay.test/v1");
    assert_eq!(options.stream.api_key.as_deref(), Some("key"));
    assert_eq!(options.wait, Some(25));
    assert_eq!(options.stream.headers["X-Fetch"].as_deref(), Some("fetch"));
    assert_eq!(
        options.stream.headers["X-Transformed"].as_deref(),
        Some("fetch")
    );
    let (cancelled_id, options) = cancelled.lock().clone().expect("cancelled");
    assert_eq!(cancelled_id, "cancel-id");
    assert_eq!(options.api_key.as_deref(), Some("key"));
    assert_eq!(options.timeout_ms, Some(100));
    assert_eq!(options.headers["X-Transformed"].as_deref(), Some("cancel"));
}

#[tokio::test]
async fn keeps_one_shot_deferred_access_from_sending_credentials_to_another_providers_model() {
    use parking_lot::Mutex;
    use pixy_ai::types::{
        AssistantMessageEventStream, DeferredFetchOptions, DeferredHandle, Model, StreamError,
        StreamOptions,
    };

    let dir = TempDir::new().unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let (fetch_calls, cancel_calls) = (calls.clone(), calls.clone());
    let mut owner = ModelProvider::new(
        "deferred-owner",
        "Deferred Owner",
        ProviderAuth {
            api_key: Some(Arc::new(FixedKey)),
            oauth: None,
        },
    )
    .with_deferred(
        Arc::new(
            move |model: Arc<Model>, _handle: DeferredHandle, _options: DeferredFetchOptions| {
                fetch_calls.lock().push(format!("fetch {}", model.provider));
                Ok::<AssistantMessageEventStream, StreamError>(
                    AssistantMessageEventStream::channel().1,
                )
            },
        ),
        Arc::new(
            move |model: Arc<Model>, _handle: DeferredHandle, _options: StreamOptions| {
                cancel_calls
                    .lock()
                    .push(format!("cancel {}", model.provider));
                Box::pin(async { Ok::<_, StreamError>(()) })
            },
        ),
    );
    owner.models = vec![Arc::new(native_model("https://owner.test/v1"))];
    let mut other = ModelProvider::new("deferred-other", "Deferred Other", ProviderAuth::default());
    let mut other_model = model_value("deferred-other", "other");
    other_model["baseUrl"] = json!("https://other.test/v1");
    other_model["reasoning"] = json!(false);
    other_model["contextWindow"] = json!(1000);
    other_model["maxTokens"] = json!(100);
    other.models = vec![Arc::new(model(other_model))];
    runtime.register_native_provider(owner).unwrap();
    runtime.register_native_provider(other).unwrap();
    let foreign = runtime
        .get_model("deferred-other", "other")
        .expect("foreign model")
        .model
        .clone();
    let handle = DeferredHandle {
        provider: foreign.provider.clone(),
        model_id: foreign.id.clone(),
        api: foreign.api.clone(),
        id: "handle".to_owned(),
        expires_at: None,
        poll_after_ms: None,
        data: None,
    };
    let access = runtime.one_shot_access("deferred-owner");

    let fetched = access
        .fetch_deferred(
            foreign.clone(),
            handle.clone(),
            DeferredFetchOptions::default(),
            None,
        )
        .await;
    let cancelled = access
        .cancel_deferred(foreign, handle, StreamOptions::default(), None)
        .await;

    assert!(fetched.is_err());
    assert!(cancelled.is_err());
    assert!(calls.lock().is_empty(), "{:?}", calls.lock());
}

#[tokio::test]
async fn preserves_the_checked_oauth_availability_when_a_native_provider_registers_again() {
    let dir = TempDir::new().unwrap();
    let credentials = storage([(
        "extension-native".to_owned(),
        Credential::OAuth(OAuthCredential {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: pixy_ai::utils::event_stream::now_ms() as f64 + 3_600_000.0,
            extra: Default::default(),
        }),
    )]);
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let oauth = || {
        Arc::new(TestOAuth {
            name: "Native OAuth",
            subscription: true,
            refresh_signal: None,
        })
    };
    let mut oauth_only = ModelProvider::new(
        "extension-native",
        "Extension Native",
        ProviderAuth {
            api_key: None,
            oauth: Some(oauth()),
        },
    );
    oauth_only.models = vec![Arc::new(native_model("https://example.test/v1"))];
    runtime.register_native_provider(oauth_only).unwrap();
    runtime
        .refresh(ModelsRefreshOptions {
            allow_network: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(runtime.is_using_oauth("extension-native"));

    let mut both = ModelProvider::new(
        "extension-native",
        "Extension Native",
        ProviderAuth {
            api_key: Some(Arc::new(FixedKey)),
            oauth: Some(oauth()),
        },
    );
    both.models = vec![Arc::new(native_model("https://example.test/v1"))];
    runtime.register_native_provider(both).unwrap();

    assert!(runtime.is_using_oauth("extension-native"));
    assert!(runtime.is_using_subscription("extension-native"));
}
