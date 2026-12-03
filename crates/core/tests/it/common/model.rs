use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_ai::auth::types::{Credential, CredentialStore};
use pixy_core::core::{
    auth_storage::{AuthStorage, AuthStorageContext},
    model_config::{ConfiguredModel, ModelsJsonModel},
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    provider_composer::ProviderConfigInput,
    session_environment::SessionEnvironment,
};
use serde_json::{Value, json};

pub fn environment(
    directory: &Path,
    values: impl IntoIterator<Item = (&'static str, &'static str)>,
) -> SessionEnvironment {
    let overrides: Vec<(&str, &str)> = values.into_iter().collect();
    crate::host_support::environment_from(
        directory,
        directory,
        crate::host_support::override_vars(crate::host_support::host_env_vars(), &overrides),
    )
}

pub fn storage(
    entries: impl IntoIterator<Item = (String, Credential)>,
) -> Arc<dyn CredentialStore> {
    Arc::new(AuthStorage::in_memory(entries, AuthStorageContext::empty()).unwrap())
}

pub fn model(value: Value) -> ConfiguredModel {
    serde_json::from_value(value).unwrap()
}

pub fn definition(value: Value) -> ModelsJsonModel {
    serde_json::from_value(value).unwrap()
}

pub fn model_value(provider: &str, id: &str) -> Value {
    json!({
        "id": id, "name": id, "provider": provider, "api": "openai-completions",
        "baseUrl": "https://example.invalid", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192
    })
}

pub async fn runtime(
    env: &SessionEnvironment,
    path: Option<PathBuf>,
    models: Option<Vec<ConfiguredModel>>,
) -> ModelRuntime {
    ModelRuntime::create(
        env,
        CreateModelRuntimeOptions {
            credentials: Some(storage([])),
            models_path: path.map_or(ModelsPath::Disabled, ModelsPath::File),
            builtin_models: models,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub fn provider_config(url: &str, api: &str, ids: &[&str]) -> ProviderConfigInput {
    ProviderConfigInput {
        base_url: Some(url.into()),
        api: Some(api.into()),
        api_key: Some("test-key".into()),
        models: Some(
            ids.iter()
                .map(|id| {
                    definition(json!({
                        "id": id, "name": id, "reasoning": false, "input": ["text"],
                        "contextWindow": 100000, "maxTokens": 8000,
                        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
                    }))
                })
                .collect(),
        ),
        ..Default::default()
    }
}

pub struct TestOAuth {
    pub name: &'static str,
    pub subscription: bool,
    pub refresh_signal:
        Option<Arc<parking_lot::Mutex<Option<tokio_util::sync::CancellationToken>>>>,
}

impl pixy_ai::auth::types::OAuthAuth for TestOAuth {
    fn name(&self) -> &str {
        self.name
    }

    fn is_subscription(&self) -> bool {
        self.subscription
    }

    fn login<'a>(
        &'a self,
        _: &'a dyn pixy_ai::auth::types::AuthInteraction,
        _: pixy_ai::auth::types::LoginOptions<'a>,
        _: &'a tokio_util::sync::CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'a, pixy_ai::auth::types::OAuthCredential> {
        Box::pin(async {
            Ok(serde_json::from_value(json!({
                "access":"access", "refresh":"refresh", "expires": pixy_ai::utils::event_stream::now_ms() + 60_000
            })).unwrap())
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a pixy_ai::auth::types::OAuthCredential,
        signal: &'a tokio_util::sync::CancellationToken,
    ) -> pixy_ai::auth::types::AuthFuture<'a, pixy_ai::auth::types::OAuthCredential> {
        Box::pin(async move {
            if let Some(slot) = &self.refresh_signal {
                *slot.lock() = Some(signal.clone());
            }
            let mut credential = credential.clone();
            credential.expires = (pixy_ai::utils::event_stream::now_ms() + 60_000) as f64;
            Ok(credential)
        })
    }

    fn to_auth<'a>(
        &'a self,
        credential: &'a pixy_ai::auth::types::OAuthCredential,
    ) -> pixy_ai::auth::types::AuthFuture<'a, pixy_ai::auth::types::ModelAuth> {
        Box::pin(async move {
            Ok(pixy_ai::auth::types::ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}
