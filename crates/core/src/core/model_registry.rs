use std::sync::Arc;

use pixy_ai::{
    auth::{
        resolve::AuthResolutionOverrides,
        types::{AuthErrorKind, AuthResultValue},
    },
    types::{
        AnyModel, AssistantMessageEventStream, Model, ModelType, ProviderEnv, ProviderHeaders,
        RequestAuthErrorKind, SimpleStreamOptions, TranscriptContext,
    },
};

use super::{
    model_config::ConfiguredModel,
    model_runtime::{
        ModelRuntime, ModelsRefreshOptions, OneShotAccess, TransformHeaders, request_error_message,
    },
    provider_composer::{AuthStatus, ModelProvider},
    settings_manager::SettingsManager,
};

pub use super::provider_composer::ProviderConfigInput;

#[derive(Debug, Default)]
pub struct ResolvedRequestAuth {
    pub api_key: Option<String>,
    pub headers: ProviderHeaders,
    pub base_url: Option<String>,
    pub env: Option<ProviderEnv>,
}

/// Synchronous compatibility facade exposed to extensions.
pub struct ModelRegistry<'a> {
    runtime: &'a mut ModelRuntime,
}

impl<'a> ModelRegistry<'a> {
    pub fn new(runtime: &'a mut ModelRuntime) -> Self {
        Self { runtime }
    }

    pub async fn refresh(&mut self, options: ModelsRefreshOptions<'_>) -> AuthResultValue<()> {
        self.runtime.refresh(options).await
    }

    pub fn get_error(&self) -> Option<String> {
        self.runtime.get_error()
    }

    pub fn get_all(&self) -> Vec<Arc<ConfiguredModel>> {
        self.runtime.get_models(None)
    }

    pub fn get_available(&self) -> Vec<Arc<ConfiguredModel>> {
        self.runtime.get_available_snapshot()
    }

    pub fn find(&self, provider: &str, id: &str) -> Option<Arc<ConfiguredModel>> {
        self.runtime.get_model(provider, id)
    }

    pub fn get_models_of_type(
        &self,
        model_type: ModelType,
        provider: Option<&str>,
    ) -> Vec<AnyModel> {
        self.runtime.get_models_of_type(model_type, provider)
    }

    pub fn get_model_of_type(
        &self,
        model_type: ModelType,
        provider: &str,
        id: &str,
    ) -> Option<AnyModel> {
        self.runtime.get_model_of_type(model_type, provider, id)
    }

    pub fn get_available_of_type(
        &self,
        model_type: ModelType,
        provider: Option<&str>,
    ) -> Vec<AnyModel> {
        self.runtime
            .get_available_of_type_snapshot(model_type, provider)
    }

    /// Handle for `classify` and `generate_images`, which await the provider and so run after the
    /// registry's lock is released.
    pub fn one_shot_access(&self, provider: &str) -> OneShotAccess {
        self.runtime.one_shot_access(provider)
    }

    pub fn has_configured_auth(&self, model: &Model) -> bool {
        self.runtime.has_configured_auth(&model.provider)
    }

    pub fn get_provider(&self, provider: &str) -> Option<&ModelProvider> {
        self.runtime.get_provider(provider)
    }

    pub fn get_registered_native_provider(&self, provider: &str) -> Option<&ModelProvider> {
        self.runtime.get_registered_native_provider(provider)
    }

    pub fn get_registered_provider_ids(&self) -> Vec<String> {
        self.runtime
            .get_registered_provider_ids()
            .map(str::to_owned)
            .collect()
    }

    pub async fn get_provider_auth(
        &self,
        provider: &str,
    ) -> pixy_ai::auth::types::AuthResultValue<Option<pixy_ai::auth::types::AuthResult>> {
        self.runtime.get_auth(provider, Default::default()).await
    }

    pub fn get_provider_display_name(&self, provider: &str) -> String {
        self.get_provider(provider)
            .map_or(provider, |entry| &entry.name)
            .to_owned()
    }

    pub fn get_provider_auth_status(&self, provider: &str) -> AuthStatus {
        self.runtime.get_provider_auth_status(provider)
    }

    pub async fn get_api_key_for_provider(&self, provider: &str) -> Option<String> {
        self.runtime
            .get_auth(provider, Default::default())
            .await
            .ok()
            .flatten()?
            .auth
            .api_key
    }

    pub async fn get_api_key_and_headers(
        &self,
        model: &Model,
    ) -> Result<ResolvedRequestAuth, String> {
        match self
            .runtime
            .get_model_auth(model, AuthResolutionOverrides::default())
            .await
        {
            Ok(Some(result)) => Ok(ResolvedRequestAuth {
                api_key: result.auth.api_key,
                headers: result.auth.headers,
                base_url: result.auth.base_url.filter(|url| !url.is_empty()),
                env: result.env,
            }),
            Ok(None) => self
                .runtime
                .compatibility_headers(model)
                .await
                .map(|headers| ResolvedRequestAuth {
                    headers,
                    ..Default::default()
                })
                .map_err(|error| request_error_message(&error)),
            Err(error)
                if error.kind
                    == AuthErrorKind::Request(RequestAuthErrorKind::MissingResolvedKey) =>
            {
                Err(format!("No API key found for \"{}\"", model.provider))
            }
            Err(error) => {
                let message = request_error_message(&error);
                Err(if message == "authHeader requires a resolved API key" {
                    format!("No API key found for \"{}\"", model.provider)
                } else {
                    message
                })
            }
        }
    }

    pub async fn stream_simple(
        &self,
        model: Arc<ConfiguredModel>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
        settings: Option<&SettingsManager>,
        transform: Option<&TransformHeaders>,
    ) -> AssistantMessageEventStream {
        self.runtime
            .stream_simple(model, context, options, settings, transform)
            .await
    }

    pub fn register_provider(
        &mut self,
        provider: &str,
        config: ProviderConfigInput,
    ) -> Result<(), String> {
        self.runtime.register_provider(provider, config)
    }

    pub fn register_native_provider(&mut self, provider: ModelProvider) -> Result<(), String> {
        self.runtime.register_native_provider(provider)
    }

    pub fn unregister_provider(&mut self, provider: &str) {
        self.runtime.unregister_provider(provider);
    }
}
