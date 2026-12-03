use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_ai::auth::types::{AuthOperationOptions, Credential, OAuthCredential};
use pixy_core::core::{
    model_runtime::{
        CreateModelRuntimeOptions, ModelRuntime, ModelsPath, ModelsRefreshOptions,
        SharedRefreshOptions, logout_shared, refresh_shared,
    },
    models_store::{InMemoryCodingAgentModelsStore, ModelsStore},
    provider_composer::ProviderConfigInput,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::support::{TestOAuth, definition, environment, storage};

fn model_definition(id: &str) -> Value {
    json!({
        "id": id, "name": id, "reasoning": false, "input": ["text"],
        "contextWindow": 1000, "maxTokens": 100,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
    })
}

#[tokio::test]
async fn publishes_refresh_models_results_without_forcing_models_store_persistence() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(InMemoryCodingAgentModelsStore::default());
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: ModelsPath::Disabled,
            models_store: Some(store.clone()),
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runtime
        .register_provider(
            "extension-dynamic",
            ProviderConfigInput {
                base_url: Some("http://localhost:8080/v1".into()),
                api_key: Some("local".into()),
                api: Some("openai-completions".into()),
                refresh_models: Some(Arc::new(|_| {
                    async { Ok(vec![definition(model_definition("live"))]) }.boxed()
                })),
                ..Default::default()
            },
        )
        .unwrap();

    runtime
        .refresh(ModelsRefreshOptions {
            allow_network: false,
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(runtime.get_model("extension-dynamic", "live").is_some());
    assert!(
        store
            .read("extension-dynamic", AuthOperationOptions::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn applies_legacy_oauth_modify_models_after_async_credential_initialization() {
    let dir = TempDir::new().unwrap();
    let credentials = storage([(
        "extension-oauth".to_owned(),
        Credential::OAuth(OAuthCredential {
            access: "access".into(),
            refresh: "refresh".into(),
            expires: pixy_ai::utils::event_stream::now_ms() as f64 + 60_000.0,
            extra: Default::default(),
        }),
    )]);
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            models_store: Some(Arc::new(InMemoryCodingAgentModelsStore::default())),
            builtin_models: Some(Vec::new()),
            allow_model_network: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runtime
        .register_provider(
            "extension-oauth",
            ProviderConfigInput {
                base_url: Some("https://example.test/v1".into()),
                api: Some("openai-completions".into()),
                models: Some(vec![definition(model_definition("base"))]),
                oauth: Some(Arc::new(TestOAuth {
                    name: "Extension OAuth",
                    subscription: false,
                    refresh_signal: None,
                })),
                modify_models: Some(Arc::new(|mut models: Vec<Value>, credential| {
                    if credential.access == "access" {
                        let mut added = models[0].clone();
                        added["id"] = json!("credential-model");
                        added["name"] = json!("credential-model");
                        models.push(added);
                    }
                    Ok(models)
                })),
                ..Default::default()
            },
        )
        .unwrap();
    let runtime = Arc::new(Mutex::new(runtime));

    let result = refresh_shared(
        &runtime,
        SharedRefreshOptions {
            providers: Some(vec!["extension-oauth".into()]),
            ..Default::default()
        },
    )
    .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "base")
            .is_some()
    );
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "credential-model")
            .is_some()
    );

    logout_shared(&runtime, "extension-oauth", &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        runtime
            .lock()
            .get_model("extension-oauth", "credential-model")
            .is_none()
    );
}
