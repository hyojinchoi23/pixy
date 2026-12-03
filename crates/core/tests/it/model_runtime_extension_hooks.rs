use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_ai::auth::types::{Credential, OAuthCredential};
use pixy_core::core::{
    model_runtime::{
        CreateModelRuntimeOptions, ModelRuntime, ModelsPath, SharedRefreshOptions, logout_shared,
        refresh_shared,
    },
    provider_composer::ProviderConfigInput,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::support::{TestOAuth, definition, environment, storage};

type Shared = Arc<Mutex<ModelRuntime>>;

fn oauth(access: &str) -> Credential {
    Credential::OAuth(OAuthCredential {
        access: access.into(),
        refresh: "refresh".into(),
        expires: pixy_ai::utils::event_stream::now_ms() as f64 + 3_600_000.0,
        extra: Default::default(),
    })
}

fn extension_input(
    modify_calls: Arc<Mutex<Vec<String>>>,
    runtime: Arc<OnceLock<Shared>>,
) -> ProviderConfigInput {
    ProviderConfigInput {
        base_url: Some("https://example.test/v1".into()),
        api: Some("openai-completions".into()),
        oauth: Some(Arc::new(TestOAuth {
            name: "Extension OAuth",
            subscription: false,
            refresh_signal: None,
        })),
        refresh_models: Some(Arc::new(|_| {
            async {
                Ok(vec![definition(json!({
                    "id": "ext-model", "name": "ext-model", "reasoning": false, "input": ["text"],
                    "contextWindow": 1000, "maxTokens": 100,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
                }))])
            }
            .boxed()
        })),
        modify_models: Some(Arc::new(move |models: Vec<Value>, credential| {
            if let Some(runtime) = runtime.get() {
                let _ = runtime.lock().get_available_snapshot();
            }
            modify_calls.lock().push(credential.access.clone());
            Ok(models
                .into_iter()
                .map(|mut model| {
                    let id = format!(
                        "{}@{}",
                        model["id"].as_str().unwrap_or(""),
                        credential.access
                    );
                    model["id"] = json!(id);
                    model
                })
                .collect())
        })),
        ..Default::default()
    }
}

async fn runtime_with_extension(
    credentials: Arc<dyn pixy_ai::auth::types::CredentialStore>,
) -> (Shared, Arc<Mutex<Vec<String>>>, TempDir) {
    let dir = TempDir::new().unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let slot: Arc<OnceLock<Shared>> = Arc::default();
    runtime
        .register_provider("ext", extension_input(calls.clone(), slot.clone()))
        .unwrap();
    let shared = Arc::new(Mutex::new(runtime));
    let _ = slot.set(shared.clone());
    (shared, calls, dir)
}

fn model_ids(runtime: &Shared) -> Vec<String> {
    runtime
        .lock()
        .get_models(Some("ext"))
        .iter()
        .map(|model| model.id.clone())
        .collect()
}

async fn finishes_in_time<T: Send + 'static>(
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = sender.send(runtime.block_on(work));
    });
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("finished without a deadlock")
}

#[tokio::test]
async fn refreshes_a_session_registered_provider_with_its_extension_hooks() {
    let (runtime, calls, _dir) =
        runtime_with_extension(storage([("ext".to_owned(), oauth("token-1"))])).await;
    let result = refresh_shared(
        &runtime,
        SharedRefreshOptions {
            providers: Some(vec!["ext".into()]),
            ..Default::default()
        },
    )
    .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(model_ids(&runtime), ["ext-model@token-1"]);
    assert_eq!(*calls.lock(), ["token-1"]);
}

#[tokio::test]
async fn runs_modify_models_without_the_runtime_lock_when_the_hook_reads_the_registry() {
    let (runtime, _calls, dir) =
        runtime_with_extension(storage([("ext".to_owned(), oauth("token-1"))])).await;
    let ids = finishes_in_time(async move {
        let _keep = dir;
        let result = refresh_shared(
            &runtime,
            SharedRefreshOptions {
                providers: Some(vec!["ext".into()]),
                ..Default::default()
            },
        )
        .await;
        assert!(result.errors.is_empty());
        model_ids(&runtime)
    })
    .await;
    assert_eq!(ids, ["ext-model@token-1"]);
}

#[tokio::test]
async fn drops_the_extension_credential_when_the_user_logs_out() {
    let credentials = storage([("ext".to_owned(), oauth("token-1"))]);
    let (runtime, calls, dir) = runtime_with_extension(credentials).await;
    let ids = finishes_in_time(async move {
        let _keep = dir;
        refresh_shared(
            &runtime,
            SharedRefreshOptions {
                providers: Some(vec!["ext".into()]),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(model_ids(&runtime), ["ext-model@token-1"]);
        logout_shared(&runtime, "ext", &CancellationToken::new())
            .await
            .unwrap();
        let ids = model_ids(&runtime);
        (ids, calls.lock().clone())
    })
    .await;
    assert_eq!(ids.0, ["ext-model"]);
    assert_eq!(ids.1, ["token-1"]);
}
