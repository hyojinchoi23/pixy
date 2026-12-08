use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::StreamExt;
use pixy_ai::{
    auth::{
        credential_store::InMemoryCredentialStore,
        resolve::AuthResolutionOverrides,
        types::{
            AuthError, AuthErrorKind, AuthFuture, AuthOperationOptions, AuthType, Credential,
            CredentialInfo, CredentialStore, CredentialUpdate, OAuthCredential,
        },
    },
    models::{
        CreateModelsOptions, Models, ModelsPersistence, ModelsPublication, ModelsRefreshOptions,
        ModelsRequestTransforms, RefreshModelsAuth, calculate_cost, create_models,
    },
    models_store::{InMemoryModelsStore, ModelsStore, ModelsStoreEntry},
    types::{ProviderHeaders, RequestAuthErrorKind, SimpleStreamOptions, Usage},
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::support::models::{
    EnvKeyAuth, FakeContext, TestProvider, ambient_auth, chat_context, env_key_auth, oauth_auth,
    test_model,
};

fn failure<T>(result: Result<T, AuthError>) -> AuthError {
    match result {
        Err(error) => error,
        Ok(_) => panic!("expected a failure"),
    }
}

fn usage(value: Value) -> Usage {
    serde_json::from_value(value).expect("usage json")
}

fn expired(access: &str, refresh: &str) -> Credential {
    Credential::OAuth(OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: 0.0,
        extra: Default::default(),
    })
}

fn fresh(access: &str, refresh: &str) -> OAuthCredential {
    OAuthCredential {
        access: access.into(),
        refresh: refresh.into(),
        expires: pixy_ai::utils::event_stream::now_ms() as f64 + 3_600_000.0,
        extra: Default::default(),
    }
}

async fn put(store: &InMemoryCredentialStore, provider: &str, credential: Credential) {
    store
        .modify(
            provider,
            Box::new(move |_| Box::pin(async move { Ok(Some(credential)) })),
            AuthOperationOptions::default(),
        )
        .await
        .expect("store credential");
}

#[tokio::test]
async fn enumerates_credential_metadata_without_exposing_secrets() {
    let credentials = InMemoryCredentialStore::default();
    put(
        &credentials,
        "api-provider",
        Credential::ApiKey(pixy_ai::auth::types::ApiKeyCredential {
            key: Some("secret".into()),
            env: None,
        }),
    )
    .await;
    put(
        &credentials,
        "oauth-provider",
        Credential::OAuth(fresh("access", "refresh")),
    )
    .await;
    let listed = credentials
        .list(AuthOperationOptions::default())
        .await
        .expect("list");
    assert_eq!(
        listed,
        vec![
            CredentialInfo {
                provider_id: "api-provider".into(),
                auth_type: AuthType::ApiKey
            },
            CredentialInfo {
                provider_id: "oauth-provider".into(),
                auth_type: AuthType::OAuth
            },
        ]
    );
}

#[test]
fn applies_request_wide_pricing_tiers_above_the_configured_input_threshold() {
    let mut model = (*test_model("openai", "gpt-5.6-sol")).clone();
    model.cost = serde_json::from_value(json!({
        "input": 5, "output": 30, "cacheRead": 0.5, "cacheWrite": 6.25,
        "tiers": [{"inputTokensAbove": 272000, "input": 10, "output": 45, "cacheRead": 1, "cacheWrite": 12.5}],
    }))
    .expect("cost");
    let create_usage = |cache_write: i64| {
        usage(json!({
            "input": 200000, "output": 100000, "cacheRead": 72000, "cacheWrite": cache_write,
            "totalTokens": 372000 + cache_write,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        }))
    };
    let short = calculate_cost(&model, &create_usage(0));
    assert_eq!(
        (
            short.input,
            short.output,
            short.cache_read,
            short.cache_write
        ),
        (1.0, 3.0, 0.036, 0.0)
    );
    let long = calculate_cost(&model, &create_usage(1));
    assert_eq!(long.input, 2.0);
    assert_eq!(long.output, 4.5);
    assert_eq!(long.cache_read, 0.072);
    assert_eq!(long.cache_write, 0.0000125);
}

#[test]
fn prices_image_output_tokens_at_the_image_rate_and_the_rest_of_output_at_the_output_rate() {
    let mut model = (*test_model("openrouter", "google/gemini-3-pro-image")).clone();
    model.cost = serde_json::from_value(json!({
        "input": 2, "output": 12, "imageOutput": 120, "cacheRead": 0.2, "cacheWrite": 0.375,
    }))
    .expect("cost");
    let create_usage = |image_output: Option<i64>| {
        let mut value = json!({
            "input": 10, "output": 1370, "cacheRead": 0, "cacheWrite": 0, "reasoning": 250,
            "totalTokens": 1380,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        });
        if let Some(image_output) = image_output {
            value["imageOutput"] = json!(image_output);
        }
        usage(value)
    };
    let close = |actual: f64, expected: f64| {
        assert!((actual - expected).abs() < 1e-9, "{actual} {expected}")
    };
    close(
        calculate_cost(&model, &create_usage(Some(1120))).total,
        0.13742,
    );
    close(calculate_cost(&model, &create_usage(None)).output, 0.1644);
    close(
        calculate_cost(&model, &create_usage(Some(5000))).output,
        0.1644,
    );
    model.cost.image_output = None;
    close(
        calculate_cost(&model, &create_usage(Some(1120))).output,
        0.01644,
    );
}

#[test]
fn marks_catalog_derived_totals_as_not_provider_reported() {
    let usage = usage(json!({
        "input": 1000000, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 1000000,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 9, "totalFromProvider": true},
    }));
    let cost = calculate_cost(&test_model("openai", "gpt-5.6-sol"), &usage);
    assert_eq!(cost.total_from_provider, Some(false));
}

#[test]
fn registers_replaces_and_deletes_providers() {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(TestProvider::new("p1").build());
    models.set_provider(TestProvider::new("p2").build());
    let ids = |models: &Models| -> Vec<String> {
        models
            .get_providers()
            .iter()
            .map(|provider| provider.id().to_owned())
            .collect()
    };
    assert_eq!(ids(&models), ["p1", "p2"]);
    let replacement = TestProvider::new("p1").build();
    models.set_provider(replacement.clone());
    assert!(Arc::ptr_eq(
        &models.get_provider("p1").expect("p1"),
        &replacement
    ));
    assert_eq!(models.get_providers().len(), 2);
    models.delete_provider("p1");
    assert!(models.get_provider("p1").is_none());
    models.clear_providers();
    assert!(models.get_providers().is_empty());
}

#[test]
fn lists_and_finds_models_per_provider() {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(
        TestProvider::new("p1")
            .with_models(vec![test_model("p1", "m1"), test_model("p1", "m2")])
            .build(),
    );
    models.set_provider(
        TestProvider::new("p2")
            .with_models(vec![test_model("p2", "m3")])
            .build(),
    );
    let ids = |list: Vec<Arc<pixy_ai::types::Model>>| -> Vec<String> {
        list.iter().map(|model| model.id.clone()).collect()
    };
    assert_eq!(ids(models.get_models(None)), ["m1", "m2", "m3"]);
    assert_eq!(ids(models.get_models(Some("p1"))), ["m1", "m2"]);
    assert!(models.get_models(Some("nope")).is_empty());
    assert_eq!(models.get_model("p2", "m3").expect("m3").id, "m3");
    assert!(models.get_model("p2", "missing").is_none());
    let found = pixy_ai::types::AnyModel::Chat(models.get_model("p2", "m3").expect("m3"));
    assert!(!pixy_ai::models::has_api(&found, "openai-completions"));
    assert!(pixy_ai::models::has_api(&found, "test-api"));
}

#[tokio::test]
async fn keeps_chat_reads_independent_from_the_all_model_catalog() {
    let mut provider = TestProvider::new("chat-only");
    provider.all_models_error = true;
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.build());
    let ids: Vec<String> = models
        .get_models(Some("chat-only"))
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(ids, ["model-a"]);
    assert_eq!(
        models.get_model("chat-only", "model-a").expect("model").id,
        "model-a"
    );
    let available = models
        .get_available(Some("chat-only"), AuthOperationOptions::default())
        .await
        .expect("available");
    assert_eq!(available.len(), 1);
    assert!(models.get_all_models(Some("chat-only")).is_empty());
}

#[test]
fn swallows_provider_source_failures_for_both_all_provider_and_single_provider_listing() {
    let mut broken = TestProvider::new("broken");
    broken.models = Arc::new(|| Err(AuthError::new(AuthErrorKind::Provider, "boom")));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(broken.build());
    models.set_provider(
        TestProvider::new("ok")
            .with_models(vec![test_model("ok", "m1")])
            .build(),
    );
    let ids: Vec<String> = models
        .get_models(None)
        .iter()
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(ids, ["m1"]);
    assert!(models.get_models(Some("broken")).is_empty());
    let error = models
        .get_provider("broken")
        .expect("broken")
        .get_models()
        .expect_err("boom");
    assert_eq!(error.message, "boom");
}

#[tokio::test]
async fn refresh_updates_every_configured_dynamic_provider_and_reports_failures() {
    let list = Arc::new(Mutex::new(vec![test_model("dyn", "before")]));
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut dynamic = TestProvider::new("dyn");
    let reader = list.clone();
    dynamic.models = Arc::new(move || Ok(reader.lock().expect("list").clone()));
    let dynamic = dynamic.with_refresh({
        let list = list.clone();
        let refreshes = refreshes.clone();
        move |context| {
            let list = list.clone();
            let refreshes = refreshes.clone();
            Box::pin(async move {
                if !context.allow_network {
                    return Ok(());
                }
                refreshes.fetch_add(1, Ordering::SeqCst);
                context
                    .publish(ModelsPublication {
                        persist: ModelsPersistence::Keep,
                        update: Some(Box::new(move || {
                            *list.lock().expect("list") = vec![test_model("dyn", "after")];
                        })),
                    })
                    .await?;
                Ok(())
            })
        }
    });
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(dynamic.build());
    models.set_provider(
        TestProvider::new("static")
            .with_models(vec![test_model("static", "s1")])
            .build(),
    );
    assert!(models.get_model("dyn", "before").is_some());
    let first = models.refresh(ModelsRefreshOptions::default()).await;
    assert!(first.errors.is_empty());
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    assert!(models.get_model("dyn", "after").is_some());
    assert!(models.get_model("dyn", "before").is_none());

    models.set_provider(
        TestProvider::new("flaky")
            .with_refresh(|context| {
                Box::pin(async move {
                    if context.allow_network {
                        return Err(AuthError::new(AuthErrorKind::ModelSource, "fetch failed"));
                    }
                    Ok(())
                })
            })
            .build(),
    );
    let second = models.refresh(ModelsRefreshOptions::default()).await;
    assert_eq!(refreshes.load(Ordering::SeqCst), 2);
    assert_eq!(
        second.errors.get("flaky").expect("flaky").message,
        "fetch failed"
    );
}

#[tokio::test]
async fn restricts_refresh_work_to_selected_providers() {
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut models = create_models(CreateModelsOptions::default());
    for id in ["one", "two"] {
        let calls = calls.clone();
        models.set_provider(
            TestProvider::new(id)
                .with_refresh(move |context| {
                    let calls = calls.clone();
                    Box::pin(async move {
                        let phase = if context.allow_network {
                            "network"
                        } else {
                            "cache"
                        };
                        calls.lock().expect("calls").push(format!("{id}:{phase}"));
                        Ok(())
                    })
                })
                .build(),
        );
    }
    let result = models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec!["two".into(), "unknown".into()]),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert_eq!(*calls.lock().expect("calls"), ["two:cache", "two:network"]);
}

#[tokio::test]
async fn lets_providers_choose_persistent_deletion_and_ephemeral_publication_atomically() {
    struct DeletingStore(Mutex<Option<ModelsStoreEntry>>);
    impl ModelsStore for DeletingStore {
        fn read<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<ModelsStoreEntry>> {
            Box::pin(async move { Ok(self.0.lock().expect("entry").clone()) })
        }
        fn write<'a>(
            &'a self,
            _provider_id: &'a str,
            entry: ModelsStoreEntry,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async move {
                *self.0.lock().expect("entry") = Some(entry);
                Ok(())
            })
        }
        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async move {
                *self.0.lock().expect("entry") = None;
                Ok(())
            })
        }
    }
    let store = Arc::new(DeletingStore(Mutex::new(Some(ModelsStoreEntry {
        models: vec![serde_json::to_value(&*test_model("dynamic", "stored")).expect("model")],
        ..Default::default()
    }))));
    let state = Arc::new(Mutex::new("initial".to_owned()));
    let observed = Arc::new(Mutex::new(Vec::<bool>::new()));
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    let provider = TestProvider::new("dynamic").with_refresh({
        let state = state.clone();
        let store = store.clone();
        let observed = observed.clone();
        move |context| {
            let state = state.clone();
            let store = store.clone();
            let observed = observed.clone();
            Box::pin(async move {
                let stored_id = context
                    .stored
                    .as_ref()
                    .and_then(|stored| stored.models.first())
                    .and_then(|model| model["id"].as_str().map(str::to_owned));
                assert_eq!(stored_id.as_deref(), Some("stored"));
                let deleted_state = state.clone();
                let entry_gone = store.clone();
                let seen = observed.clone();
                context
                    .publish(ModelsPublication {
                        persist: ModelsPersistence::Delete,
                        update: Some(Box::new(move || {
                            seen.lock()
                                .expect("observed")
                                .push(entry_gone.0.lock().expect("entry").is_none());
                            *deleted_state.lock().expect("state") = "deleted".into();
                        })),
                    })
                    .await?;
                let ephemeral = state.clone();
                context
                    .publish(ModelsPublication {
                        persist: ModelsPersistence::Keep,
                        update: Some(Box::new(move || {
                            *ephemeral.lock().expect("state") = "ephemeral".into();
                        })),
                    })
                    .await?;
                Ok(())
            })
        }
    });
    models.set_provider(provider.build());
    let result = models
        .refresh(ModelsRefreshOptions {
            allow_network: Some(false),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert!(store.0.lock().expect("entry").is_none());
    assert_eq!(*state.lock().expect("state"), "ephemeral");
    assert_eq!(*observed.lock().expect("observed"), [true]);
}

#[tokio::test]
async fn passes_effective_api_key_credentials_and_refresh_options_while_skipping_unconfigured_providers()
 {
    let effective = Arc::new(Mutex::new(None::<Credential>));
    let force = Arc::new(Mutex::new(None::<bool>));
    let unconfigured = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions::default());
    let mut configured = TestProvider::new("configured").with_refresh({
        let effective = effective.clone();
        let force = force.clone();
        move |context| {
            let effective = effective.clone();
            let force = force.clone();
            Box::pin(async move {
                if context.allow_network {
                    *effective.lock().expect("effective") = context.credential.clone();
                    *force.lock().expect("force") = context.force;
                }
                Ok(())
            })
        }
    });
    configured.auth = env_key_auth(Some("ambient-key"));
    models.set_provider(configured.build());
    let mut missing = TestProvider::new("unconfigured").with_refresh({
        let unconfigured = unconfigured.clone();
        move |context| {
            let unconfigured = unconfigured.clone();
            Box::pin(async move {
                if context.allow_network {
                    unconfigured.fetch_add(1, Ordering::SeqCst);
                }
                Ok(())
            })
        }
    });
    missing.auth = env_key_auth(None);
    models.set_provider(missing.build());
    models
        .refresh(ModelsRefreshOptions {
            force: Some(true),
            ..Default::default()
        })
        .await;
    match effective.lock().expect("effective").clone() {
        Some(Credential::ApiKey(credential)) => {
            assert_eq!(credential.key.as_deref(), Some("ambient-key"));
            assert!(credential.env.is_none());
        }
        other => panic!("unexpected credential {}", other.is_some()),
    }
    assert_eq!(*force.lock().expect("force"), Some(true));
    assert_eq!(unconfigured.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn passes_the_registered_providers_base_url_to_refresh_models() {
    let urls = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let mut provider = TestProvider::new("dynamic").with_refresh({
        let urls = urls.clone();
        move |context| {
            let urls = urls.clone();
            Box::pin(async move {
                urls.lock().expect("urls").push(context.base_url.clone());
                Ok(())
            })
        }
    });
    provider.base_url = Some("https://regional.example.test/v1".into());
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.build());
    models.refresh(ModelsRefreshOptions::default()).await;
    assert_eq!(
        *urls.lock().expect("urls"),
        [
            Some("https://regional.example.test/v1".to_owned()),
            Some("https://regional.example.test/v1".to_owned())
        ]
    );
}

#[tokio::test]
async fn refreshes_expired_oauth_before_refreshing_models() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "oauth-dynamic", expired("expired", "refresh")).await;
    let seen = Arc::new(Mutex::new(None::<Credential>));
    let mut provider = TestProvider::new("oauth-dynamic").with_refresh({
        let seen = seen.clone();
        move |context| {
            let seen = seen.clone();
            Box::pin(async move {
                if context.allow_network {
                    *seen.lock().expect("seen") = context.credential.clone();
                }
                Ok(())
            })
        }
    });
    provider.auth = oauth_auth(Some(fresh("fresh", "rotated")));
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    models.set_provider(provider.build());
    assert!(
        models
            .refresh(ModelsRefreshOptions::default())
            .await
            .errors
            .is_empty()
    );
    match seen.lock().expect("seen").clone() {
        Some(Credential::OAuth(credential)) => {
            assert_eq!(
                (credential.access.as_str(), credential.refresh.as_str()),
                ("fresh", "rotated")
            );
        }
        _ => panic!("expected an oauth credential"),
    }
    match credentials
        .read("oauth-dynamic", AuthOperationOptions::default())
        .await
        .expect("read")
    {
        Some(Credential::OAuth(credential)) => assert_eq!(credential.refresh, "rotated"),
        _ => panic!("expected stored oauth credential"),
    }
}

#[tokio::test]
async fn refreshes_catalogs_that_need_only_configured_auth_without_refreshing_oauth() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "catalog-oauth", expired("expired", "revoked")).await;
    let network = Arc::new(Mutex::new(Vec::<bool>::new()));
    let unconfigured = Arc::new(AtomicUsize::new(0));
    let mut catalog = TestProvider::new("catalog-oauth").with_refresh({
        let network = network.clone();
        move |context| {
            let network = network.clone();
            Box::pin(async move {
                if context.allow_network {
                    network
                        .lock()
                        .expect("network")
                        .push(context.credential.is_some());
                }
                Ok(())
            })
        }
    });
    catalog.auth = oauth_auth(None);
    catalog.refresh_auth = RefreshModelsAuth::Configured;
    let mut missing = TestProvider::new("catalog-unconfigured").with_refresh({
        let unconfigured = unconfigured.clone();
        move |context| {
            let unconfigured = unconfigured.clone();
            Box::pin(async move {
                if context.allow_network {
                    unconfigured.fetch_add(1, Ordering::SeqCst);
                }
                Ok(())
            })
        }
    });
    missing.auth = env_key_auth(None);
    missing.refresh_auth = RefreshModelsAuth::Configured;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    models.set_provider(catalog.build());
    models.set_provider(missing.build());
    assert!(
        models
            .refresh(ModelsRefreshOptions::default())
            .await
            .errors
            .is_empty()
    );
    assert_eq!(*network.lock().expect("network"), [false]);
    assert_eq!(unconfigured.load(Ordering::SeqCst), 0);
    match credentials
        .read("catalog-oauth", AuthOperationOptions::default())
        .await
        .expect("read")
    {
        Some(Credential::OAuth(credential)) => {
            assert_eq!(
                (credential.access.as_str(), credential.refresh.as_str()),
                ("expired", "revoked")
            );
        }
        _ => panic!("expected stored oauth credential"),
    }
}

#[tokio::test]
async fn always_gives_providers_a_concrete_signal() {
    let received = Arc::new(Mutex::new(None::<CancellationToken>));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(
        TestProvider::new("dynamic")
            .with_refresh({
                let received = received.clone();
                move |context| {
                    let received = received.clone();
                    Box::pin(async move {
                        *received.lock().expect("received") = Some(context.signal.clone());
                        Ok(())
                    })
                }
            })
            .build(),
    );
    let result = models.refresh(ModelsRefreshOptions::default()).await;
    assert!(!result.aborted);
    let signal = received.lock().expect("received").clone().expect("signal");
    assert!(!signal.is_cancelled());
}

#[tokio::test]
async fn binds_model_store_waits_to_the_provider_refresh_signal() {
    struct SignalStore(Mutex<Vec<bool>>);
    impl ModelsStore for SignalStore {
        fn read<'a>(
            &'a self,
            _provider_id: &'a str,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<ModelsStoreEntry>> {
            self.0
                .lock()
                .expect("signals")
                .push(options.signal.is_some());
            Box::pin(async { Ok(None) })
        }
        fn write<'a>(
            &'a self,
            _provider_id: &'a str,
            _entry: ModelsStoreEntry,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            self.0
                .lock()
                .expect("signals")
                .push(options.signal.is_some());
            Box::pin(async { Ok(()) })
        }
        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            self.0
                .lock()
                .expect("signals")
                .push(options.signal.is_some());
            Box::pin(async { Ok(()) })
        }
    }
    let store = Arc::new(SignalStore(Mutex::default()));
    let mut provider = TestProvider::new("dynamic").with_refresh(|context| {
        Box::pin(async move {
            if !context.allow_network {
                return Ok(());
            }
            context
                .publish(ModelsPublication {
                    persist: ModelsPersistence::Write(ModelsStoreEntry::default()),
                    update: None,
                })
                .await?;
            Ok(())
        })
    });
    provider.auth = env_key_auth(Some("key"));
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    models.set_provider(provider.build());
    let result = models
        .refresh(ModelsRefreshOptions {
            providers: Some(vec!["dynamic".into()]),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert_eq!(*store.0.lock().expect("signals"), [true, true, true]);
}

#[tokio::test]
async fn returns_aborted_state_without_reporting_cancellation_as_a_provider_error() {
    let controller = CancellationToken::new();
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(
        TestProvider::new("dynamic")
            .with_refresh({
                let controller = controller.clone();
                move |_| {
                    let controller = controller.clone();
                    Box::pin(async move {
                        controller.cancel();
                        Ok(())
                    })
                }
            })
            .build(),
    );
    let result = models
        .refresh(ModelsRefreshOptions {
            signal: Some(controller),
            ..Default::default()
        })
        .await;
    assert!(result.aborted);
    assert!(result.errors.is_empty());
}

#[tokio::test]
async fn stops_waiting_on_abort_when_a_provider_ignores_its_signal() {
    let controller = CancellationToken::new();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(
        TestProvider::new("dynamic")
            .with_refresh({
                let started = started.clone();
                let release = release.clone();
                let calls = calls.clone();
                move |_| {
                    let started = started.clone();
                    let release = release.clone();
                    let calls = calls.clone();
                    Box::pin(async move {
                        if calls.fetch_add(1, Ordering::SeqCst) != 0 {
                            return Ok(());
                        }
                        started.notify_one();
                        release.notified().await;
                        Err(AuthError::new(
                            AuthErrorKind::ModelSource,
                            "late provider failure",
                        ))
                    })
                }
            })
            .build(),
    );
    let models = Arc::new(models);
    let pending = tokio::spawn({
        let models = models.clone();
        let signal = controller.clone();
        async move {
            models
                .refresh(ModelsRefreshOptions {
                    signal: Some(signal),
                    ..Default::default()
                })
                .await
        }
    });
    started.notified().await;
    controller.cancel();
    let result = pending.await.expect("refresh task");
    assert!(result.aborted);
    assert!(result.errors.is_empty());
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(result.errors.is_empty());
}

#[tokio::test]
async fn rejects_late_publication_from_a_superseded_non_cooperative_provider() {
    let store = Arc::new(InMemoryModelsStore::default());
    let state = Arc::new(Mutex::new("initial".to_owned()));
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    models.set_provider(
        TestProvider::new("dynamic")
            .with_refresh({
                let state = state.clone();
                let calls = calls.clone();
                let started = started.clone();
                let release = release.clone();
                move |context| {
                    let state = state.clone();
                    let calls = calls.clone();
                    let started = started.clone();
                    let release = release.clone();
                    Box::pin(async move {
                        if !context.allow_network {
                            return Ok(());
                        }
                        let current = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        if current == 1 {
                            started.notify_one();
                            release.notified().await;
                        }
                        let value = format!("generation-{current}");
                        let entry = ModelsStoreEntry {
                            models: vec![
                                serde_json::to_value(&*test_model("dynamic", &value))
                                    .expect("model"),
                            ],
                            ..Default::default()
                        };
                        let published = value.clone();
                        context
                            .publish(ModelsPublication {
                                persist: ModelsPersistence::Write(entry),
                                update: Some(Box::new(move || {
                                    *state.lock().expect("state") = published;
                                })),
                            })
                            .await?;
                        Ok(())
                    })
                }
            })
            .build(),
    );
    let models = Arc::new(models);
    let options = || ModelsRefreshOptions {
        providers: Some(vec!["dynamic".into()]),
        ..Default::default()
    };
    let first = tokio::spawn({
        let models = models.clone();
        async move { models.refresh(options()).await }
    });
    started.notified().await;
    models.refresh(options()).await;
    first.abort();
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(*state.lock().expect("state"), "generation-2");
    let entry = store
        .read("dynamic", AuthOperationOptions::default())
        .await
        .expect("read")
        .expect("entry");
    assert_eq!(entry.models[0]["id"], "generation-2");
}

#[tokio::test]
async fn resolves_auth_stored_credential_owns_the_provider_ambient_only_when_nothing_stored() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(EnvKeyAuth(Some("env-key")))),
        oauth: oauth_auth(None).oauth,
    };
    models.set_provider(provider.build());
    let model = pixy_ai::types::AnyModel::Chat(test_model("p1", "model-a"));

    let key = |result: Option<pixy_ai::auth::types::AuthResult>| {
        result.and_then(|result| result.auth.api_key)
    };
    assert_eq!(
        key(models
            .get_model_auth(&model, Default::default())
            .await
            .expect("auth"))
        .as_deref(),
        Some("env-key")
    );
    assert_eq!(
        key(models
            .get_auth("p1", Default::default())
            .await
            .expect("auth"))
        .as_deref(),
        Some("env-key")
    );
    assert_eq!(
        key(models
            .get_model_auth(
                &model,
                AuthResolutionOverrides {
                    api_key: Some("explicit-key"),
                    ..Default::default()
                }
            )
            .await
            .expect("auth"))
        .as_deref(),
        Some("explicit-key")
    );

    put(
        &credentials,
        "p1",
        Credential::OAuth(OAuthCredential {
            expires: pixy_ai::utils::event_stream::now_ms() as f64 + 600_000.0,
            ..fresh("oauth-token", "r")
        }),
    )
    .await;
    let resolution = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(resolution.auth.api_key.as_deref(), Some("oauth-token"));
    assert_eq!(resolution.source.as_deref(), Some("OAuth"));

    put(
        &credentials,
        "p1",
        Credential::ApiKey(pixy_ai::auth::types::ApiKeyCredential {
            key: Some("stored-key".into()),
            env: None,
        }),
    )
    .await;
    let stored = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(stored.auth.api_key.as_deref(), Some("stored-key"));
    assert_eq!(stored.source.as_deref(), Some("stored"));
}

#[tokio::test]
async fn checks_provider_auth_without_refreshing_oauth_and_filters_available_models() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let refreshes = Arc::new(AtomicUsize::new(0));
    struct CountingOAuth(Arc<AtomicUsize>);
    impl pixy_ai::auth::types::OAuthAuth for CountingOAuth {
        fn name(&self) -> &str {
            "Counting"
        }
        fn login<'a>(
            &'a self,
            _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
            _options: pixy_ai::auth::types::LoginOptions<'a>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Auth, "not used")) })
        }
        fn refresh<'a>(
            &'a self,
            credential: &'a OAuthCredential,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let credential = credential.clone();
            Box::pin(async move { Ok(credential) })
        }
        fn to_auth<'a>(
            &'a self,
            _credential: &'a OAuthCredential,
        ) -> AuthFuture<'a, pixy_ai::auth::types::ModelAuth> {
            Box::pin(async { Ok(Default::default()) })
        }
    }
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut ambient = TestProvider::new("ambient");
    ambient.auth = env_key_auth(Some("env-key"));
    models.set_provider(ambient.build());
    let mut missing = TestProvider::new("missing");
    missing.auth = env_key_auth(None);
    models.set_provider(missing.build());
    let mut oauth = TestProvider::new("oauth");
    oauth.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: None,
        oauth: Some(Arc::new(CountingOAuth(refreshes.clone()))),
    };
    models.set_provider(oauth.build());
    put(&credentials, "oauth", expired("expired", "refresh")).await;

    let ambient_check = models
        .check_auth("ambient", AuthOperationOptions::default())
        .await
        .expect("check")
        .expect("configured");
    assert_eq!(ambient_check.source.as_deref(), Some("env"));
    assert_eq!(ambient_check.auth_type, AuthType::ApiKey);
    assert!(
        models
            .check_auth("missing", AuthOperationOptions::default())
            .await
            .expect("check")
            .is_none()
    );
    let oauth_check = models
        .check_auth("oauth", AuthOperationOptions::default())
        .await
        .expect("check")
        .expect("configured");
    assert_eq!(oauth_check.source.as_deref(), Some("OAuth"));
    assert_eq!(oauth_check.auth_type, AuthType::OAuth);
    assert_eq!(refreshes.load(Ordering::SeqCst), 0);
    let providers = |list: Vec<Arc<pixy_ai::types::Model>>| -> Vec<String> {
        list.iter().map(|model| model.provider.clone()).collect()
    };
    assert_eq!(
        providers(
            models
                .get_available(None, AuthOperationOptions::default())
                .await
                .expect("available")
        ),
        ["ambient", "oauth"]
    );
    assert_eq!(
        providers(
            models
                .get_available(Some("ambient"), AuthOperationOptions::default())
                .await
                .expect("available")
        ),
        ["ambient"]
    );
}

#[tokio::test]
async fn a_stored_credential_without_a_matching_handler_blocks_ambient_fallback() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = env_key_auth(Some("env-key"));
    models.set_provider(provider.build());
    put(&credentials, "p1", expired("a", "r")).await;
    assert!(
        models
            .get_auth("p1", Default::default())
            .await
            .expect("auth")
            .is_none()
    );
}

#[tokio::test]
async fn rejects_with_code_oauth_when_refresh_fails_preserving_the_stored_credential() {
    struct FailingOAuth;
    impl pixy_ai::auth::types::OAuthAuth for FailingOAuth {
        fn name(&self) -> &str {
            "Failing"
        }
        fn login<'a>(
            &'a self,
            _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
            _options: pixy_ai::auth::types::LoginOptions<'a>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Auth, "not used")) })
        }
        fn refresh<'a>(
            &'a self,
            _credential: &'a OAuthCredential,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, OAuthCredential> {
            Box::pin(async {
                Err(AuthError::new(
                    AuthErrorKind::Auth,
                    "token refresh failed (400): invalid_grant",
                ))
            })
        }
        fn to_auth<'a>(
            &'a self,
            _credential: &'a OAuthCredential,
        ) -> AuthFuture<'a, pixy_ai::auth::types::ModelAuth> {
            Box::pin(async { Ok(Default::default()) })
        }
    }
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old", "r")).await;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: None,
        oauth: Some(Arc::new(FailingOAuth)),
    };
    models.set_provider(provider.build());
    let error = match models.get_auth("p1", Default::default()).await {
        Err(error) => error,
        Ok(_) => panic!("refresh should fail"),
    };
    assert_eq!(error.kind, AuthErrorKind::OAuth);
    assert!(error.message.contains("OAuth refresh failed for p1"));
    match credentials
        .read("p1", AuthOperationOptions::default())
        .await
        .expect("read")
    {
        Some(Credential::OAuth(credential)) => assert_eq!(credential.access, "old"),
        _ => panic!("expected stored oauth credential"),
    }
}

#[tokio::test]
async fn wraps_credential_store_failures_in_the_auth_error_kind() {
    struct FailingStore;
    impl CredentialStore for FailingStore {
        fn read<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Io, "disk on fire")) })
        }
        fn list(&self, _options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn modify<'a>(
            &'a self,
            _provider_id: &'a str,
            _update: CredentialUpdate,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async { Ok(None) })
        }
        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(Arc::new(FailingStore)),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = env_key_auth(Some("env-key"));
    models.set_provider(provider.build());
    let error = match models.get_auth("p1", Default::default()).await {
        Err(error) => error,
        Ok(_) => panic!("read should fail"),
    };
    assert_eq!(error.kind, AuthErrorKind::Auth);

    struct ModifyFailing;
    impl CredentialStore for ModifyFailing {
        fn read<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async { Ok(Some(expired("old", "r"))) })
        }
        fn list(&self, _options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn modify<'a>(
            &'a self,
            _provider_id: &'a str,
            _update: CredentialUpdate,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Io, "disk on fire")) })
        }
        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let mut oauth_models = create_models(CreateModelsOptions {
        credentials: Some(Arc::new(ModifyFailing)),
        ..Default::default()
    });
    let mut oauth_provider = TestProvider::new("p1");
    oauth_provider.auth = oauth_auth(None);
    oauth_models.set_provider(oauth_provider.build());
    let error = match oauth_models.get_auth("p1", Default::default()).await {
        Err(error) => error,
        Ok(_) => panic!("modify should fail"),
    };
    assert_eq!(error.kind, AuthErrorKind::Auth);
}

#[tokio::test]
async fn wraps_api_key_auth_failures_in_the_auth_error_kind() {
    struct Failing;
    impl pixy_ai::auth::types::ApiKeyAuth for Failing {
        fn name(&self) -> &str {
            "Failing"
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async { Err(AuthError::new(AuthErrorKind::Auth, "nope")) })
        }
    }
    let mut models = create_models(CreateModelsOptions::default());
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(Failing)),
        oauth: None,
    };
    models.set_provider(provider.build());
    let error = match models.get_auth("p1", Default::default()).await {
        Err(error) => error,
        Ok(_) => panic!("resolve should fail"),
    };
    assert_eq!(error.kind, AuthErrorKind::Auth);
}

#[tokio::test]
async fn runs_provider_login_and_logout_through_the_credential_store() {
    struct LoginKey;
    impl pixy_ai::auth::types::ApiKeyAuth for LoginKey {
        fn name(&self) -> &str {
            "Login"
        }
        fn login<'a>(
            &'a self,
            _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, pixy_ai::auth::types::ApiKeyCredential> {
            Box::pin(async {
                Ok(pixy_ai::auth::types::ApiKeyCredential {
                    key: Some("logged-in".into()),
                    env: None,
                })
            })
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async { Ok(None) })
        }
    }
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(LoginKey)),
        oauth: None,
    };
    models.set_provider(provider.build());
    let interaction = crate::support::Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok("unused".into()) }) },
        notify: |_| {},
    };
    let credential = models
        .login(
            "p1",
            AuthType::ApiKey,
            &interaction,
            Default::default(),
            &CancellationToken::new(),
        )
        .await
        .expect("login");
    assert!(
        credential
            == credentials
                .read("p1", AuthOperationOptions::default())
                .await
                .expect("read")
                .expect("stored")
    );
    models
        .logout("p1", AuthOperationOptions::default())
        .await
        .expect("logout");
    assert!(
        credentials
            .read("p1", AuthOperationOptions::default())
            .await
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn uses_explicit_request_api_key_and_env_during_provider_auth_resolution() {
    struct Scoped;
    impl pixy_ai::auth::types::ApiKeyAuth for Scoped {
        fn name(&self) -> &str {
            "Scoped"
        }
        fn resolve<'a>(
            &'a self,
            ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async move {
                let account = credential
                    .and_then(|credential| credential.env.as_ref())
                    .and_then(|env| env.get("ACCOUNT_ID").cloned())
                    .or_else(|| ctx.env("ACCOUNT_ID"));
                let (Some(key), Some(account)) = (
                    credential.and_then(|credential| credential.key.clone()),
                    account,
                ) else {
                    return Ok(None);
                };
                Ok(Some(pixy_ai::auth::types::AuthResult {
                    session_env: None,
                    auth: pixy_ai::auth::types::ModelAuth {
                        api_key: Some(key),
                        base_url: Some(format!("https://example.test/{account}")),
                        ..Default::default()
                    },
                    env: Some([("ACCOUNT_ID".to_owned(), account)].into_iter().collect()),
                    source: None,
                }))
            })
        }
    }
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(Scoped)),
        oauth: None,
    };
    let calls = provider.calls.clone();
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.build());
    let models = Arc::new(models);
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("explicit-key".into());
    options
        .stream
        .env
        .insert("ACCOUNT_ID".into(), "acct".into());
    models
        .complete_simple(
            test_model("p1", "model-a"),
            chat_context(),
            options,
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[0].model.base_url, "https://example.test/acct");
    assert_eq!(calls[0].options.api_key.as_deref(), Some("explicit-key"));
    assert_eq!(
        calls[0].options.env.get("ACCOUNT_ID").map(String::as_str),
        Some("acct")
    );
    assert_eq!(calls[0].options.env.len(), 1);
}

#[tokio::test]
async fn merges_resolved_auth_into_stream_options_explicit_options_win_per_field() {
    struct Resolving;
    impl pixy_ai::auth::types::ApiKeyAuth for Resolving {
        fn name(&self) -> &str {
            "Test"
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async {
                Ok(Some(pixy_ai::auth::types::AuthResult {
                    session_env: None,
                    auth: pixy_ai::auth::types::ModelAuth {
                        api_key: Some("resolved-key".into()),
                        headers: ProviderHeaders::from([
                            (
                                "Authorization".to_owned(),
                                Some("Bearer resolved-key".to_owned()),
                            ),
                            ("x-a".to_owned(), Some("auth".to_owned())),
                            ("x-b".to_owned(), Some("auth".to_owned())),
                        ]),
                        base_url: Some("https://auth.test/v1".into()),
                    },
                    env: None,
                    source: None,
                }))
            })
        }
    }
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(Resolving)),
        oauth: None,
    };
    let calls = provider.calls.clone();
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.build());
    let models = Arc::new(models);
    let model = test_model("p1", "model-a");
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("explicit-key".into());
    options.stream.headers = ProviderHeaders::from([
        (
            "authorization".to_owned(),
            Some("Explicit token".to_owned()),
        ),
        ("x-b".to_owned(), Some("explicit".to_owned())),
    ]);
    let result = models
        .complete_simple(
            model.clone(),
            chat_context(),
            options,
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    assert_eq!(
        result.read(|message| message.stop_reason),
        pixy_ai::types::StopReason::Stop
    );
    {
        let calls = calls.lock().expect("calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].options.api_key.as_deref(), Some("explicit-key"));
        assert_eq!(
            serde_json::to_value(&calls[0].options.headers).expect("headers"),
            json!({"authorization": "Explicit token", "x-a": "auth", "x-b": "explicit"})
        );
        assert_eq!(calls[0].model.base_url, "https://auth.test/v1");
    }
    models
        .complete_simple(
            model,
            chat_context(),
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    assert_eq!(
        calls.lock().expect("calls")[1].options.api_key.as_deref(),
        Some("resolved-key")
    );
}

#[tokio::test]
async fn adds_model_headers_only_for_model_auth_and_transforms_assembled_headers_once() {
    let mut provider = TestProvider::new("p1");
    provider.auth = env_key_auth(Some("key"));
    let calls = provider.calls.clone();
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.build());
    let models = Arc::new(models);
    let mut model = (*test_model("p1", "model-a")).clone();
    model.headers = ProviderHeaders::from([
        ("x-model".to_owned(), Some("model".to_owned())),
        ("x-shared".to_owned(), Some("model".to_owned())),
    ]);
    let provider_auth = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert!(provider_auth.auth.headers.is_empty());
    let model_auth = models
        .get_model_auth(
            &pixy_ai::types::AnyModel::Chat(Arc::new(model.clone())),
            Default::default(),
        )
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(
        serde_json::to_value(&model_auth.auth.headers).expect("headers"),
        json!({"x-model": "model", "x-shared": "model"})
    );

    let transforms_seen = Arc::new(AtomicUsize::new(0));
    let transform: pixy_ai::models::TransformHeaders = {
        let transforms_seen = transforms_seen.clone();
        Arc::new(move |mut headers| {
            transforms_seen.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                serde_json::to_value(&headers).expect("headers"),
                json!({"x-model": "model", "x-explicit": "explicit", "X-Shared": "explicit"})
            );
            headers.insert("x-transformed".into(), Some("yes".into()));
            Box::pin(async move { headers })
        })
    };
    let mut options = SimpleStreamOptions::default();
    options.stream.headers = ProviderHeaders::from([
        ("x-explicit".to_owned(), Some("explicit".to_owned())),
        ("X-Shared".to_owned(), Some("explicit".to_owned())),
    ]);
    models
        .complete_simple(
            Arc::new(model),
            chat_context(),
            options,
            ModelsRequestTransforms {
                transform_headers: Some(transform),
            },
        )
        .await
        .expect("complete");
    assert_eq!(transforms_seen.load(Ordering::SeqCst), 1);
    assert_eq!(
        serde_json::to_value(&calls.lock().expect("calls")[0].options.headers).expect("headers"),
        json!({"x-model": "model", "x-explicit": "explicit", "X-Shared": "explicit", "x-transformed": "yes"})
    );
}

#[tokio::test]
async fn produces_an_error_stream_for_unknown_providers_instead_of_throwing() {
    let models = Arc::new(create_models(CreateModelsOptions::default()));
    let result = models
        .complete_simple(
            test_model("ghost", "model-a"),
            chat_context(),
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    result.read(|message| {
        assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Error);
        assert_eq!(
            message
                .error_info
                .as_ref()
                .and_then(|info| info.request_auth_error),
            Some(RequestAuthErrorKind::UnknownProvider)
        );
        assert!(
            message
                .error_message
                .as_deref()
                .unwrap_or_default()
                .contains("Unknown provider: ghost")
        );
    });
}

#[tokio::test]
async fn streams_through_the_provider() {
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(TestProvider::new("p1").build());
    let models = Arc::new(models);
    let mut stream = models.stream_simple(
        test_model("p1", "model-a"),
        chat_context(),
        Default::default(),
        ModelsRequestTransforms::default(),
    );
    let mut kinds = Vec::new();
    while let Some(event) = stream.next().await {
        kinds.push(
            serde_json::to_value(&event).expect("event")["type"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
    }
    assert_eq!(kinds, ["start", "done"]);
    let message = stream.result().await.expect("result");
    assert_eq!(
        message.read(|message| message.stop_reason),
        pixy_ai::types::StopReason::Stop
    );
}

#[tokio::test]
async fn ambient_auth_reports_configured_without_values() {
    let mut models = create_models(CreateModelsOptions {
        auth_context: Some(FakeContext::new(&[], &[])),
        ..Default::default()
    });
    let mut provider = TestProvider::new("ambient");
    provider.auth = ambient_auth();
    models.set_provider(provider.build());
    assert!(
        models
            .get_auth("ambient", Default::default())
            .await
            .expect("auth")
            .is_some()
    );
}

fn oauth_provider(
    id: &str,
    refresh: impl Fn(
        OAuthCredential,
    ) -> futures::future::BoxFuture<
        'static,
        pixy_ai::auth::types::AuthResultValue<OAuthCredential>,
    > + Send
    + Sync
    + 'static,
) -> TestProvider {
    let mut provider = TestProvider::new(id);
    provider.auth = crate::support::models::callback_oauth(refresh);
    provider
}

fn now() -> f64 {
    pixy_ai::utils::event_stream::now_ms() as f64
}

async fn stored_oauth(store: &InMemoryCredentialStore, id: &str) -> OAuthCredential {
    match store
        .read(id, AuthOperationOptions::default())
        .await
        .expect("read")
    {
        Some(Credential::OAuth(credential)) => credential,
        _ => panic!("expected stored oauth credential"),
    }
}

#[tokio::test]
async fn refreshes_expired_oauth_credentials_and_persists_the_rotated_credential() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old-token", "r")).await;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", |credential| {
            Box::pin(async move {
                Ok(OAuthCredential {
                    access: "new-token".into(),
                    expires: now() + 3_600_000.0,
                    ..credential
                })
            })
        })
        .build(),
    );
    let resolution = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(resolution.auth.api_key.as_deref(), Some("new-token"));
    assert_eq!(stored_oauth(&credentials, "p1").await.access, "new-token");
}

#[tokio::test]
async fn refreshes_oauth_credentials_with_less_than_five_minutes_remaining() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(
        &credentials,
        "p1",
        Credential::OAuth(OAuthCredential {
            expires: now() + 60_000.0,
            ..fresh("old-token", "r")
        }),
    )
    .await;
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", {
            let refreshes = refreshes.clone();
            move |credential| {
                refreshes.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(OAuthCredential {
                        access: "new-token".into(),
                        expires: now() + 3_600_000.0,
                        ..credential
                    })
                })
            }
        })
        .build(),
    );
    let resolution = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(resolution.auth.api_key.as_deref(), Some("new-token"));
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn honors_a_callers_longer_oauth_minimum_validity() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(
        &credentials,
        "p1",
        Credential::OAuth(OAuthCredential {
            expires: now() + 600_000.0,
            ..fresh("old-token", "r")
        }),
    )
    .await;
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", {
            let refreshes = refreshes.clone();
            move |credential| {
                refreshes.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(OAuthCredential {
                        access: "new-token".into(),
                        expires: now() + 3_600_000.0,
                        ..credential
                    })
                })
            }
        })
        .build(),
    );
    let resolution = models
        .get_auth(
            "p1",
            AuthResolutionOverrides {
                min_oauth_validity_ms: Some(30 * 60_000),
                ..Default::default()
            },
        )
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(resolution.auth.api_key.as_deref(), Some("new-token"));
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn serializes_concurrent_oauth_refreshes_through_store_modify() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old", "r1")).await;
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", {
            let refreshes = refreshes.clone();
            move |_| {
                let count = refreshes.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Ok(fresh(&format!("new-{count}"), "r2"))
                })
            }
        })
        .build(),
    );
    let (a, b) = tokio::join!(
        models.get_auth("p1", Default::default()),
        models.get_auth("p1", Default::default())
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    for resolution in [a, b] {
        assert_eq!(
            resolution
                .expect("auth")
                .expect("some")
                .auth
                .api_key
                .as_deref(),
            Some("new-1")
        );
    }
}

#[tokio::test]
async fn valid_oauth_tokens_resolve_without_touching_modify() {
    struct CountingStore {
        inner: InMemoryCredentialStore,
        modifies: AtomicUsize,
    }
    impl CredentialStore for CountingStore {
        fn read<'a>(
            &'a self,
            provider_id: &'a str,
            options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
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
            self.modifies.fetch_add(1, Ordering::SeqCst);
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
    let store = Arc::new(CountingStore {
        inner: InMemoryCredentialStore::default(),
        modifies: AtomicUsize::new(0),
    });
    put(
        &store.inner,
        "p1",
        Credential::OAuth(OAuthCredential {
            expires: now() + 600_000.0,
            ..fresh("valid", "r")
        }),
    )
    .await;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(store.clone()),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", |credential| Box::pin(async move { Ok(credential) })).build(),
    );
    let resolution = models
        .get_auth("p1", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(resolution.auth.api_key.as_deref(), Some("valid"));
    assert_eq!(store.modifies.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn persists_an_oauth_refresh_that_started_before_the_request_was_cancelled() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old", "old-refresh")).await;
    let controller = CancellationToken::new();
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", {
            let controller = controller.clone();
            move |credential| {
                controller.cancel();
                Box::pin(async move {
                    Ok(OAuthCredential {
                        access: "new".into(),
                        refresh: "new-refresh".into(),
                        expires: now() + 60_000.0,
                        ..credential
                    })
                })
            }
        })
        .build(),
    );
    let error = match models
        .get_auth(
            "p1",
            AuthResolutionOverrides {
                signal: Some(&controller),
                ..Default::default()
            },
        )
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("cancelled request should fail"),
    };
    assert_eq!(error.kind, AuthErrorKind::Cancelled);
    for _ in 0..50 {
        if stored_oauth(&credentials, "p1").await.refresh == "new-refresh" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("rotated refresh token was not persisted");
}

#[tokio::test]
async fn persists_an_oauth_refresh_that_started_before_the_model_refresh_was_cancelled() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old", "old-refresh")).await;
    let controller = CancellationToken::new();
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        ..Default::default()
    });
    let mut provider = oauth_provider("p1", {
        let controller = controller.clone();
        move |credential| {
            controller.cancel();
            Box::pin(async move {
                Ok(OAuthCredential {
                    access: "new".into(),
                    refresh: "new-refresh".into(),
                    expires: now() + 60_000.0,
                    ..credential
                })
            })
        }
    })
    .with_refresh(|_| Box::pin(async { Ok(()) }));
    provider.refresh_auth = RefreshModelsAuth::Credential;
    models.set_provider(provider.build());
    let result = models
        .refresh(ModelsRefreshOptions {
            signal: Some(controller),
            ..Default::default()
        })
        .await;
    assert!(result.aborted);
    for _ in 0..50 {
        if stored_oauth(&credentials, "p1").await.refresh == "new-refresh" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("rotated refresh token was not persisted");
}

#[tokio::test]
async fn passes_caller_signals_to_provider_auth_callbacks() {
    struct Signals(Arc<Mutex<Vec<CancellationToken>>>);
    impl pixy_ai::auth::types::ApiKeyAuth for Signals {
        fn name(&self) -> &str {
            "Signal auth"
        }
        fn login<'a>(
            &'a self,
            _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
            signal: &'a CancellationToken,
        ) -> AuthFuture<'a, pixy_ai::auth::types::ApiKeyCredential> {
            self.0.lock().expect("signals").push(signal.clone());
            Box::pin(async {
                Ok(pixy_ai::auth::types::ApiKeyCredential {
                    key: Some("saved".into()),
                    env: None,
                })
            })
        }
        fn check<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthCheck>> {
            self.0.lock().expect("signals").push(signal.clone());
            Box::pin(async {
                Ok(Some(pixy_ai::auth::types::AuthCheck {
                    source: None,
                    auth_type: AuthType::ApiKey,
                }))
            })
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            self.0.lock().expect("signals").push(signal.clone());
            Box::pin(async {
                Ok(Some(pixy_ai::auth::types::AuthResult {
                    session_env: None,
                    auth: pixy_ai::auth::types::ModelAuth {
                        api_key: Some("resolved".into()),
                        ..Default::default()
                    },
                    env: None,
                    source: None,
                }))
            })
        }
    }
    let received = Arc::new(Mutex::new(Vec::new()));
    let controller = CancellationToken::new();
    let mut models = create_models(CreateModelsOptions::default());
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(Signals(received.clone()))),
        oauth: None,
    };
    models.set_provider(provider.build());
    models
        .check_auth(
            "p1",
            AuthOperationOptions {
                signal: Some(controller.clone()),
            },
        )
        .await
        .expect("check");
    models
        .get_auth(
            "p1",
            AuthResolutionOverrides {
                signal: Some(&controller),
                ..Default::default()
            },
        )
        .await
        .expect("auth");
    let interaction = crate::support::Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok("unused".into()) }) },
        notify: |_| {},
    };
    models
        .login(
            "p1",
            AuthType::ApiKey,
            &interaction,
            Default::default(),
            &controller,
        )
        .await
        .expect("login");
    controller.cancel();
    let received = received.lock().expect("signals");
    assert_eq!(received.len(), 3);
    assert!(received.iter().all(CancellationToken::is_cancelled));
}

#[tokio::test]
async fn stops_waiting_for_non_cooperative_auth_callbacks() {
    struct Blocked(Arc<Notify>, Arc<Notify>);
    impl pixy_ai::auth::types::ApiKeyAuth for Blocked {
        fn name(&self) -> &str {
            "Blocked auth"
        }
        fn check<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthCheck>> {
            Box::pin(async {
                self.0.notify_one();
                std::future::pending::<()>().await;
                Ok(None)
            })
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async {
                self.1.notify_one();
                std::future::pending::<()>().await;
                Ok(None)
            })
        }
    }
    let check_started = Arc::new(Notify::new());
    let resolve_started = Arc::new(Notify::new());
    let mut models = create_models(CreateModelsOptions::default());
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(Blocked(
            check_started.clone(),
            resolve_started.clone(),
        ))),
        oauth: None,
    };
    models.set_provider(provider.build());
    let models = Arc::new(models);

    let available_controller = CancellationToken::new();
    let available = tokio::spawn({
        let models = models.clone();
        let signal = available_controller.clone();
        async move {
            models
                .get_available(
                    None,
                    AuthOperationOptions {
                        signal: Some(signal),
                    },
                )
                .await
                .map(|models| models.len())
        }
    });
    check_started.notified().await;
    available_controller.cancel();
    let error = failure(available.await.expect("task"));
    assert_eq!(error.kind, AuthErrorKind::Cancelled);

    let auth_controller = CancellationToken::new();
    let auth = tokio::spawn({
        let models = models.clone();
        let signal = auth_controller.clone();
        async move {
            models
                .get_auth(
                    "p1",
                    AuthResolutionOverrides {
                        signal: Some(&signal),
                        ..Default::default()
                    },
                )
                .await
                .map(|result| result.is_some())
        }
    });
    resolve_started.notified().await;
    auth_controller.cancel();
    let error = failure(auth.await.expect("task"));
    assert_eq!(error.kind, AuthErrorKind::Cancelled);
}

#[tokio::test]
async fn cancels_queued_credential_mutations_without_running_them_later() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    let release = Arc::new(Notify::new());
    let first = tokio::spawn({
        let credentials = credentials.clone();
        let release = release.clone();
        async move {
            credentials
                .modify(
                    "p1",
                    Box::new(move |_| {
                        Box::pin(async move {
                            release.notified().await;
                            Ok(Some(Credential::ApiKey(
                                pixy_ai::auth::types::ApiKeyCredential {
                                    key: Some("first".into()),
                                    env: None,
                                },
                            )))
                        })
                    }),
                    AuthOperationOptions::default(),
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let ran = Arc::new(AtomicUsize::new(0));
    let controller = CancellationToken::new();
    let second = tokio::spawn({
        let credentials = credentials.clone();
        let ran = ran.clone();
        let signal = controller.clone();
        async move {
            credentials
                .modify(
                    "p1",
                    Box::new(move |_| {
                        ran.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async {
                            Ok(Some(Credential::ApiKey(
                                pixy_ai::auth::types::ApiKeyCredential {
                                    key: Some("second".into()),
                                    env: None,
                                },
                            )))
                        })
                    }),
                    AuthOperationOptions {
                        signal: Some(signal),
                    },
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    controller.cancel();
    let error = failure(second.await.expect("task"));
    assert_eq!(error.kind, AuthErrorKind::Cancelled);
    release.notify_one();
    first.await.expect("task").expect("first");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    match credentials
        .read("p1", AuthOperationOptions::default())
        .await
        .expect("read")
    {
        Some(Credential::ApiKey(credential)) => {
            assert_eq!(credential.key.as_deref(), Some("first"))
        }
        _ => panic!("expected api key credential"),
    }
}

#[tokio::test]
async fn restores_cached_models_before_waiting_for_network_auth() {
    struct Blocking(Arc<Notify>);
    impl pixy_ai::auth::types::ApiKeyAuth for Blocking {
        fn name(&self) -> &str {
            "Blocked auth"
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async {
                self.0.notify_one();
                std::future::pending::<()>().await;
                Ok(None)
            })
        }
    }
    let store = Arc::new(InMemoryModelsStore::default());
    store
        .write(
            "dynamic",
            ModelsStoreEntry {
                models: vec![
                    serde_json::to_value(&*test_model("dynamic", "cached")).expect("model"),
                ],
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .expect("write");
    let auth_started = Arc::new(Notify::new());
    let mut options = pixy_ai::models::CreateProviderOptions::new(
        "dynamic",
        pixy_ai::auth::types::ProviderAuth {
            api_key: Some(Arc::new(Blocking(auth_started.clone()))),
            oauth: None,
        },
    );
    options.fetch_models = Some(Arc::new(|_| {
        Box::pin(async { Err(AuthError::new(AuthErrorKind::ModelSource, "must not fetch")) })
    }));
    options.api = Some(pixy_ai::models::ProviderApis::Single(Arc::new(
        crate::support::models::RecordingStreams {
            label: "a",
            calls: Arc::default(),
        },
    )));
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store),
        ..Default::default()
    });
    models.set_provider(pixy_ai::models::create_provider(options).expect("provider"));
    let models = Arc::new(models);
    let controller = CancellationToken::new();
    let pending = tokio::spawn({
        let models = models.clone();
        let signal = controller.clone();
        async move {
            models
                .refresh(ModelsRefreshOptions {
                    providers: Some(vec!["dynamic".into()]),
                    signal: Some(signal),
                    ..Default::default()
                })
                .await
        }
    });
    auth_started.notified().await;
    assert!(models.get_model("dynamic", "cached").is_some());
    controller.cancel();
    assert!(pending.await.expect("task").aborted);
}

#[tokio::test]
async fn persists_dynamic_catalogs_and_restores_them_without_network_access() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(
        &credentials,
        "dynamic",
        Credential::ApiKey(pixy_ai::auth::types::ApiKeyCredential {
            key: Some("key".into()),
            env: None,
        }),
    )
    .await;
    let store = Arc::new(InMemoryModelsStore::default());
    let provider = |fetch: Option<pixy_ai::models::FetchModels>| {
        let mut options =
            pixy_ai::models::CreateProviderOptions::new("dynamic", env_key_auth(None));
        options.fetch_models = fetch;
        options.api = Some(pixy_ai::models::ProviderApis::Single(Arc::new(
            crate::support::models::RecordingStreams {
                label: "a",
                calls: Arc::default(),
            },
        )));
        pixy_ai::models::create_provider(options).expect("provider")
    };
    let mut online = create_models(CreateModelsOptions {
        credentials: Some(credentials.clone()),
        models_store: Some(store.clone()),
        ..Default::default()
    });
    online.set_provider(provider(Some(Arc::new(|_| {
        Box::pin(async {
            Ok(vec![
                serde_json::to_value(&*test_model("dynamic", "fetched")).expect("model"),
            ])
        })
    }))));
    assert!(
        online
            .refresh(ModelsRefreshOptions::default())
            .await
            .errors
            .is_empty()
    );
    assert!(online.get_model("dynamic", "fetched").is_some());

    let mut offline = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        models_store: Some(store),
        ..Default::default()
    });
    offline.set_provider(provider(Some(Arc::new(|_| {
        Box::pin(async { Err(AuthError::new(AuthErrorKind::ModelSource, "must not fetch")) })
    }))));
    let result = offline
        .refresh(ModelsRefreshOptions {
            allow_network: Some(false),
            ..Default::default()
        })
        .await;
    assert!(result.errors.is_empty());
    assert!(offline.get_model("dynamic", "fetched").is_some());
}

#[tokio::test]
async fn merges_fetched_models_over_the_baseline_once_per_publish() {
    let baseline = [test_model("dynamic", "a"), test_model("dynamic", "b")];
    let mut fetched_b = (*test_model("dynamic", "b")).clone();
    fetched_b.name = "fetched b".into();
    let fetched_c = test_model("dynamic", "c");
    let mut options =
        pixy_ai::models::CreateProviderOptions::new("dynamic", env_key_auth(Some("key")));
    options.models = baseline
        .iter()
        .cloned()
        .map(pixy_ai::types::AnyModel::Chat)
        .collect();
    options.fetch_models = Some(Arc::new(move |_| {
        let values = vec![
            serde_json::to_value(&*fetched_c).expect("c"),
            serde_json::to_value(&fetched_b).expect("b"),
        ];
        Box::pin(async move { Ok(values) })
    }));
    options.api = Some(pixy_ai::models::ProviderApis::Single(Arc::new(
        crate::support::models::RecordingStreams {
            label: "a",
            calls: Arc::default(),
        },
    )));
    let provider = pixy_ai::models::create_provider(options).expect("provider");
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.clone());
    let listed = |provider: &Arc<pixy_ai::models::ConfiguredProvider>| {
        pixy_ai::models::Provider::get_models(&**provider)
            .expect("models")
            .iter()
            .map(|model| (model.id.clone(), model.name.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        listed(&provider),
        [("a".into(), "a".into()), ("b".into(), "b".into())]
    );
    assert!(
        models
            .refresh(ModelsRefreshOptions::default())
            .await
            .errors
            .is_empty()
    );
    assert_eq!(
        listed(&provider),
        [
            ("a".into(), "a".into()),
            ("b".into(), "fetched b".into()),
            ("c".into(), "c".into())
        ]
    );
}

#[tokio::test]
async fn cancels_login_while_the_credential_store_is_still_waiting_for_its_lock() {
    struct LoginKey;
    impl pixy_ai::auth::types::ApiKeyAuth for LoginKey {
        fn name(&self) -> &str {
            "Login"
        }
        fn login<'a>(
            &'a self,
            _interaction: &'a dyn pixy_ai::auth::types::AuthInteraction,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, pixy_ai::auth::types::ApiKeyCredential> {
            Box::pin(async {
                Ok(pixy_ai::auth::types::ApiKeyCredential {
                    key: Some("logged-in".into()),
                    env: None,
                })
            })
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn pixy_ai::auth::types::AuthContext,
            _credential: Option<&'a pixy_ai::auth::types::ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<pixy_ai::auth::types::AuthResult>> {
            Box::pin(async { Ok(None) })
        }
    }
    struct LockedStore {
        waiting: Arc<Notify>,
        updated: Arc<AtomicUsize>,
    }
    impl CredentialStore for LockedStore {
        fn read<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async { Ok(None) })
        }
        fn list(&self, _options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn modify<'a>(
            &'a self,
            _provider_id: &'a str,
            _update: CredentialUpdate,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, Option<Credential>> {
            Box::pin(async move {
                self.waiting.notify_one();
                std::future::pending::<()>().await;
                self.updated.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            })
        }
        fn delete<'a>(
            &'a self,
            _provider_id: &'a str,
            _options: AuthOperationOptions,
        ) -> AuthFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let waiting = Arc::new(Notify::new());
    let updated = Arc::new(AtomicUsize::new(0));
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(Arc::new(LockedStore {
            waiting: waiting.clone(),
            updated: updated.clone(),
        })),
        ..Default::default()
    });
    let mut provider = TestProvider::new("p1");
    provider.auth = pixy_ai::auth::types::ProviderAuth {
        api_key: Some(Arc::new(LoginKey)),
        oauth: None,
    };
    models.set_provider(provider.build());
    let interaction = crate::support::Interaction {
        prompt: |_, _| -> AuthFuture<'static, String> { Box::pin(async { Ok("unused".into()) }) },
        notify: |_| {},
    };
    let controller = CancellationToken::new();
    let login = models.login(
        "p1",
        AuthType::ApiKey,
        &interaction,
        Default::default(),
        &controller,
    );
    let cancel = async {
        waiting.notified().await;
        controller.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(login, cancel)
    })
    .await
    .expect("login must stop waiting once cancelled");
    assert_eq!(failure(result).kind, AuthErrorKind::Cancelled);
    assert_eq!(updated.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn keeps_the_underlying_reason_in_wrapped_oauth_refresh_errors() {
    let credentials = Arc::new(InMemoryCredentialStore::default());
    put(&credentials, "p1", expired("old", "r")).await;
    let mut models = create_models(CreateModelsOptions {
        credentials: Some(credentials),
        ..Default::default()
    });
    models.set_provider(
        oauth_provider("p1", |_| {
            Box::pin(async {
                Err(AuthError::new(
                    AuthErrorKind::Auth,
                    "token refresh failed (400): invalid_grant",
                ))
            })
        })
        .build(),
    );
    let error = match models.get_auth("p1", Default::default()).await {
        Err(error) => error,
        Ok(_) => panic!("refresh should fail"),
    };
    assert_eq!(
        error.message,
        "OAuth refresh failed for p1: token refresh failed (400): invalid_grant"
    );
}
