use std::{error::Error, path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_ai::{
    api::{
        anthropic_messages, azure_openai_responses, bedrock_converse_stream, google_generative_ai,
        google_vertex, mistral_conversations, openai_codex_responses, openai_completions,
        openai_responses,
    },
    auth::{
        context::EnvContext,
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::openai_codex::OpenAICodexOAuth,
        resolve::{AuthResolutionOverrides, resolve_provider_auth},
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind,
            AuthFuture, AuthInteraction, AuthOperationOptions, AuthResult, AuthResultValue,
            AuthType, Credential, CredentialInfo, CredentialStore, ModelAuth, OAuthAuth,
            ProviderAuth,
        },
    },
    env_api_keys::{find_env_keys, get_env_api_key},
    models::{classifier_error_result, image_error_result},
    providers::anthropic,
    session_resources::SessionResources,
    types::{
        AnyModel, AssistantImages, AssistantMessage, AssistantMessageEvent,
        AssistantMessageEventStream, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierResult, ImageModel, ImagesContext, ImagesOptions, InputModality, Model,
        ModelType, ProviderHeaders, SharedAssistantMessage, SimpleStreamOptions, StopReason,
        StreamError, StreamOptions, TranscriptContext,
    },
    utils::{event_stream::now_ms, identity::get_open_code_session_headers_for},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    config::get_agent_dir,
    utils::{
        abort::{check_signal, race_with_abort_signal},
        paths::normalize_path,
    },
};

use super::{
    auth_storage::{AuthStorage, AuthStorageContext},
    model_config::{ConfiguredModel, ModelConfig},
    models_store::{
        FileModelsStore, InMemoryCodingAgentModelsStore, ModelsStore, ModelsStoreContext,
    },
    provider_composer::{
        AuthSource, AuthStatus, ModelProvider, ProviderConfigInput, ProviderStream,
        RequestConfigValues, compose_model_provider, configured_request_auth_status, merge_headers,
    },
    remote_catalog_provider::{is_chat, restore_catalog},
    resolve_config_value::ConfigValues,
    runtime_credentials::RuntimeCredentials,
    session_environment::SessionEnvironment,
    settings_manager::SettingsManager,
};

#[derive(Default)]
pub enum ModelsPath {
    #[default]
    Default,
    File(PathBuf),
    Disabled,
}

#[derive(Default)]
pub struct CreateModelRuntimeOptions {
    pub credentials: Option<Arc<dyn CredentialStore>>,
    pub auth_path: Option<PathBuf>,
    pub models_path: ModelsPath,
    pub models_store_path: Option<PathBuf>,
    pub models_store: Option<Arc<dyn ModelsStore>>,
    pub models_store_context: ModelsStoreContext,
    pub allow_model_network: bool,
    pub skip_initial_refresh: bool,
    pub signal: Option<CancellationToken>,
    pub builtin_models: Option<Vec<ConfiguredModel>>,
}

#[derive(Default)]
pub struct ModelsRefreshOptions<'a> {
    pub allow_network: bool,
    pub providers: Option<&'a [&'a str]>,
    pub signal: Option<CancellationToken>,
}

pub type TransformHeaders = dyn Fn(ProviderHeaders) -> BoxFuture<'static, Result<ProviderHeaders, StreamError>>
    + Send
    + Sync;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamApi {
    AnthropicMessages,
    OpenAICompletions,
    OpenAIResponses,
    OpenAICodexResponses,
    GoogleGenerativeAi,
    GoogleVertex,
    MistralConversations,
    AzureOpenAIResponses,
    BedrockConverseStream,
    Extension,
}

impl StreamApi {
    fn for_provider(provider: &ModelProvider, model: &Model) -> Result<Self, StreamError> {
        if provider.stream_simple.is_some() && provider.api.as_deref() == Some(model.api.as_str()) {
            return Ok(Self::Extension);
        }
        Self::for_api(model.api.as_str())
    }

    fn for_api(api: &str) -> Result<Self, StreamError> {
        match api {
            "anthropic-messages" => Ok(Self::AnthropicMessages),
            "openai-completions" => Ok(Self::OpenAICompletions),
            "openai-responses" => Ok(Self::OpenAIResponses),
            "openai-codex-responses" => Ok(Self::OpenAICodexResponses),
            "google-generative-ai" => Ok(Self::GoogleGenerativeAi),
            "google-vertex" => Ok(Self::GoogleVertex),
            "mistral-conversations" => Ok(Self::MistralConversations),
            "azure-openai-responses" => Ok(Self::AzureOpenAIResponses),
            "bedrock-converse-stream" => Ok(Self::BedrockConverseStream),
            api => Err(StreamError::new(format!(
                "No API provider registered for api: {api}"
            ))),
        }
    }
}

pub fn stream_simple_by_api(
    model: Arc<Model>,
    context: TranscriptContext,
    options: SimpleStreamOptions,
) -> Result<AssistantMessageEventStream, StreamError> {
    PreparedRequest {
        api: StreamApi::for_api(model.api.as_str())?,
        model,
        options,
        extension_stream: None,
    }
    .start(context)
}

pub struct PreparedRequest {
    pub api: StreamApi,
    pub model: Arc<Model>,
    pub options: SimpleStreamOptions,
    extension_stream: Option<Arc<ProviderStream>>,
}

impl PreparedRequest {
    pub async fn transform_headers(
        &mut self,
        transform: Option<&TransformHeaders>,
    ) -> Result<(), StreamError> {
        let Some(transform) = transform else {
            return Ok(());
        };
        let headers = std::mem::take(&mut self.options.stream.headers);
        self.options.stream.headers = match self.options.stream.signal.as_ref() {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => return Err(StreamError::new("Request aborted")),
                result = transform(headers) => result?,
            },
            None => transform(headers).await?,
        };
        Ok(())
    }

    pub fn start(
        self,
        context: TranscriptContext,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let Self {
            api,
            model,
            options,
            extension_stream,
        } = self;
        match api {
            StreamApi::AnthropicMessages => {
                anthropic_messages::stream_simple(model, context, options)
            }
            StreamApi::OpenAICompletions => {
                openai_completions::stream_simple(model, context, options)
            }
            StreamApi::OpenAIResponses => openai_responses::stream_simple(model, context, options),
            StreamApi::OpenAICodexResponses => {
                openai_codex_responses::stream_simple(model, context, options)
            }
            StreamApi::GoogleGenerativeAi => {
                google_generative_ai::stream_simple(model, context, options)
            }
            StreamApi::GoogleVertex => google_vertex::stream_simple(model, context, options),
            StreamApi::MistralConversations => {
                mistral_conversations::stream_simple(model, context, options)
            }
            StreamApi::AzureOpenAIResponses => {
                azure_openai_responses::stream_simple(model, context, options)
            }
            StreamApi::BedrockConverseStream => {
                bedrock_converse_stream::stream_simple(model, context, options)
            }
            StreamApi::Extension => extension_stream
                .ok_or_else(|| StreamError::new("Extension stream is unavailable"))
                .and_then(|stream| stream(model, context, options)),
        }
    }
}

struct ProviderAvailability {
    auth: Option<AuthCheck>,
    stored: bool,
}

pub struct ModelRuntime {
    environment: SessionEnvironment,
    auth_context: Arc<dyn AuthContext>,
    credentials: Arc<RuntimeCredentials>,
    values: RequestConfigValues,
    builtins: IndexMap<String, ModelProvider>,
    local_catalogs: IndexMap<String, Vec<Arc<ConfiguredModel>>>,
    extension_providers: IndexMap<String, ProviderConfigInput>,
    native_extension_providers: IndexMap<String, ModelProvider>,
    providers: IndexMap<String, ModelProvider>,
    config: ModelConfig,
    models_path: Option<PathBuf>,
    models_store: Arc<dyn ModelsStore>,
    allow_model_network: bool,
    composition_errors: IndexMap<String, String>,
    availability: IndexMap<String, ProviderAvailability>,
    availability_error: Option<String>,
    session_resources: Arc<SessionResources>,
}

impl ModelRuntime {
    pub async fn create(
        environment: &SessionEnvironment,
        options: CreateModelRuntimeOptions,
    ) -> AuthResultValue<Self> {
        let agent_dir = get_agent_dir(environment)?;
        let models_path = match options.models_path {
            ModelsPath::Default => Some(agent_dir.join("models.json")),
            ModelsPath::File(path) => Some(normalize_path(
                &path,
                Some(environment.home_dir()),
                Some(environment.cwd()),
            )?),
            ModelsPath::Disabled => None,
        };
        let env = environment.clone();
        let auth_context: Arc<dyn AuthContext> = Arc::new(
            EnvContext::new(
                move |name: &str| env.env(name),
                Some(environment.home_dir().to_owned()),
            )
            .with_working_dir(environment.cwd().to_owned()),
        );
        let store_context = AuthStorageContext::new(auth_context.clone())
            .with_environment(environment.clone())
            .with_paths(
                Some(environment.home_dir().to_owned()),
                Some(environment.cwd().to_owned()),
            );
        let credentials: Arc<dyn CredentialStore> = match (options.credentials, options.auth_path) {
            (Some(credentials), _) => credentials,
            (None, Some(path)) => Arc::new(AuthStorage::from_path(path, store_context)?),
            (None, None) => Arc::new(AuthStorage::create(&agent_dir, store_context)?),
        };
        let store_path = options.models_store_path.or_else(|| {
            models_path
                .as_ref()?
                .parent()
                .map(|dir| dir.join("models-store.json"))
        });
        let models_store: Arc<dyn ModelsStore> = match (options.models_store, store_path) {
            (Some(store), _) => store,
            (None, Some(path)) => Arc::new(FileModelsStore::new(
                &path,
                environment,
                &options.models_store_context,
            )?),
            _ => Arc::new(InMemoryCodingAgentModelsStore::default()),
        };
        let config = ModelConfig::load(models_path.as_deref(), environment).await;
        let builtins = builtins(options.builtin_models, &auth_context)?;
        let mut runtime = Self {
            environment: environment.clone(),
            values: RequestConfigValues {
                values: Arc::new(
                    ConfigValues::new(auth_context.clone()).with_environment(environment.clone()),
                ),
                cwd: environment.cwd().to_owned(),
            },
            auth_context,
            credentials: Arc::new(RuntimeCredentials::new(credentials)),
            builtins,
            local_catalogs: IndexMap::new(),
            extension_providers: IndexMap::new(),
            native_extension_providers: IndexMap::new(),
            providers: IndexMap::new(),
            config,
            models_path,
            models_store,
            allow_model_network: environment.env("PI_OFFLINE").is_none()
                && options.allow_model_network,
            composition_errors: IndexMap::new(),
            availability: IndexMap::new(),
            availability_error: None,
            session_resources: Arc::default(),
        };
        runtime.rebuild_providers();
        let refresh = ModelsRefreshOptions {
            allow_network: runtime.allow_model_network,
            signal: options.signal,
            ..Default::default()
        };
        if !options.skip_initial_refresh {
            runtime.refresh(refresh).await?;
        }
        Ok(runtime)
    }

    pub async fn refresh(&mut self, options: ModelsRefreshOptions<'_>) -> AuthResultValue<()> {
        let auth_options = AuthOperationOptions {
            signal: options.signal,
        };
        check_signal(auth_options.signal.as_ref())?;
        if options.allow_network && self.allow_model_network {
            return Err(auth_error("Remote model catalog refresh is not available"));
        }
        let config = ModelConfig::load(self.models_path.as_deref(), &self.environment).await;
        let mut catalog_updates = IndexMap::new();
        for (id, provider) in &self.builtins {
            if id == "radius"
                || options
                    .providers
                    .is_some_and(|ids| !ids.contains(&id.as_str()))
            {
                continue;
            }
            let entry = self
                .models_store
                .read(
                    id,
                    AuthOperationOptions {
                        signal: auth_options.signal.clone(),
                    },
                )
                .await?;
            let catalog = match entry {
                Some(entry) => restore_catalog(id, &provider.models, entry)?,
                None => None,
            };
            catalog_updates.insert(id.clone(), catalog);
        }
        check_signal(auth_options.signal.as_ref())?;
        self.config = config;
        for (id, models) in catalog_updates {
            if let Some(models) = models {
                self.local_catalogs.insert(id, models);
            } else {
                self.local_catalogs.shift_remove(&id);
            }
        }
        self.rebuild_providers();
        self.refresh_availability(options.providers, auth_options)
            .await
    }

    fn empty_provider(&self, id: &str) -> ModelProvider {
        ModelProvider::new(id, id, ProviderAuth::default())
    }

    fn base_provider(&self, id: &str) -> Option<ModelProvider> {
        let mut base = self.builtins.get(id)?.clone();
        if let Some(models) = self.local_catalogs.get(id) {
            base.models.clone_from(models);
        }
        Some(base)
    }

    fn rebuild_providers(&mut self) {
        self.providers.clear();
        self.composition_errors.clear();
        let ids: indexmap::IndexSet<String> = self
            .builtins
            .keys()
            .map(String::as_str)
            .chain(self.config.get_provider_ids())
            .chain(self.extension_providers.keys().map(String::as_str))
            .chain(self.native_extension_providers.keys().map(String::as_str))
            .map(str::to_owned)
            .collect();
        for id in ids {
            let builtin = self
                .native_extension_providers
                .get(&id)
                .cloned()
                .or_else(|| self.base_provider(&id));
            let config = self.config.get_provider(&id);
            let extension = self.extension_providers.get(&id);
            let provider = builtin.clone().unwrap_or_else(|| self.empty_provider(&id));
            match compose_model_provider(provider, config, extension, &self.values) {
                Ok(provider) => {
                    self.providers.insert(id, provider);
                }
                Err(error) => {
                    if let Some(builtin) = builtin {
                        self.providers.insert(id.clone(), builtin);
                    }
                    self.composition_errors.insert(id, error);
                }
            }
        }
        self.availability
            .retain(|id, _| self.providers.contains_key(id));
    }

    pub fn register_provider(
        &mut self,
        id: &str,
        input: ProviderConfigInput,
    ) -> Result<(), String> {
        let base = self
            .base_provider(id)
            .unwrap_or_else(|| self.empty_provider(id));
        let config = self.config.get_provider(id);
        compose_model_provider(base.clone(), config, Some(&input), &self.values)?;
        let effective = input.overlay(
            self.extension_providers
                .get(id)
                .cloned()
                .unwrap_or_default(),
        );
        let provider = compose_model_provider(base, config, Some(&effective), &self.values)?;
        let provisionally_configured =
            configured_request_auth_status(&provider, &*self.auth_context)
                .is_some_and(|status| status.configured);
        if provisionally_configured {
            let availability =
                self.availability
                    .entry(id.to_owned())
                    .or_insert(ProviderAvailability {
                        auth: None,
                        stored: false,
                    });
            availability.auth.get_or_insert_with(|| AuthCheck {
                source: Some("configured provider".into()),
                auth_type: AuthType::ApiKey,
            });
        }
        self.native_extension_providers.shift_remove(id);
        self.extension_providers.insert(id.to_owned(), effective);
        self.providers.insert(id.to_owned(), provider);
        Ok(())
    }

    pub fn register_native_provider(&mut self, provider: ModelProvider) -> Result<(), String> {
        let id = &provider.id;
        if crate::utils::text::trim_js(id).is_empty() {
            return Err("Provider id must not be empty.".into());
        }
        let effective = compose_model_provider(
            provider.clone(),
            self.config.get_provider(id),
            None,
            &self.values,
        )?;
        self.extension_providers.shift_remove(id);
        self.availability.shift_remove(id);
        self.providers.insert(id.clone(), effective);
        self.native_extension_providers.insert(id.clone(), provider);
        Ok(())
    }

    pub fn unregister_provider(&mut self, id: &str) {
        self.extension_providers.shift_remove(id);
        self.native_extension_providers.shift_remove(id);
        self.availability.shift_remove(id);
        self.rebuild_providers();
    }

    pub fn clear_extension_providers(&mut self) {
        if self.extension_providers.is_empty() && self.native_extension_providers.is_empty() {
            return;
        }
        let ids: Vec<String> = self
            .get_registered_provider_ids()
            .map(str::to_owned)
            .collect();
        self.extension_providers.clear();
        self.native_extension_providers.clear();
        for id in &ids {
            self.availability.shift_remove(id);
        }
        self.rebuild_providers();
    }

    pub fn get_registered_provider_config(&self, id: &str) -> Option<&ProviderConfigInput> {
        self.extension_providers.get(id)
    }

    pub fn get_registered_provider_ids(&self) -> impl Iterator<Item = &str> {
        self.extension_providers
            .keys()
            .chain(self.native_extension_providers.keys())
            .map(String::as_str)
    }

    pub fn get_providers(&self) -> impl Iterator<Item = &ModelProvider> {
        self.providers.values()
    }

    pub fn get_provider(&self, id: &str) -> Option<&ModelProvider> {
        self.providers.get(id)
    }

    pub fn get_models(&self, provider: Option<&str>) -> Vec<Arc<ConfiguredModel>> {
        self.providers
            .values()
            .filter(|p| provider.is_none_or(|id| p.id == id))
            .flat_map(|p| p.models.iter().cloned())
            .collect()
    }

    pub fn get_model(&self, provider: &str, id: &str) -> Option<Arc<ConfiguredModel>> {
        self.get_provider(provider)?
            .models
            .iter()
            .find(|model| model.id == id)
            .cloned()
    }

    pub fn get_error(&self) -> Option<String> {
        let mut problems = Vec::new();
        if let Some(error) = self.config.get_error() {
            problems.push(error.to_owned());
        }
        problems.extend(
            self.composition_errors
                .iter()
                .map(|(id, error)| format!("Provider \"{id}\": {error}")),
        );
        if let Some(error) = &self.availability_error {
            problems.push(format!("Availability refresh: {error}"));
        }
        (!problems.is_empty()).then(|| problems.join("\n\n"))
    }

    async fn provider_availability(
        &self,
        provider: &ModelProvider,
        options: AuthOperationOptions,
    ) -> AuthResultValue<ProviderAvailability> {
        check_signal(options.signal.as_ref())?;
        let default_signal = CancellationToken::new();
        let signal = options.signal.as_ref().unwrap_or(&default_signal).clone();
        let credential = self
            .credentials
            .read_persistent(&provider.id, options)
            .await
            .map_err(|cause| {
                AuthError::with_cause(
                    AuthErrorKind::Auth,
                    format!("Credential store read failed for {}", provider.id),
                    cause,
                )
            })?;
        let auth = match &credential {
            Some(Credential::OAuth(_)) => provider.auth.oauth.as_ref().map(|_| AuthCheck {
                auth_type: AuthType::OAuth,
                source: Some("OAuth".into()),
            }),
            Some(Credential::ApiKey(credential)) => match &provider.auth.api_key {
                Some(api_key) => {
                    api_key
                        .check(&*self.auth_context, Some(credential), &signal)
                        .await?
                }
                None => None,
            },
            None => match &provider.auth.api_key {
                Some(api_key) => api_key.check(&*self.auth_context, None, &signal).await?,
                None => None,
            },
        };
        Ok(ProviderAvailability {
            auth,
            stored: credential.is_some(),
        })
    }

    async fn refresh_availability(
        &mut self,
        providers: Option<&[&str]>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<()> {
        let mut refreshed = IndexMap::new();
        for provider in self.providers.values() {
            if providers.is_some_and(|ids| !ids.contains(&provider.id.as_str())) {
                continue;
            }
            match self
                .provider_availability(
                    provider,
                    AuthOperationOptions {
                        signal: options.signal.clone(),
                    },
                )
                .await
            {
                Ok(availability) => {
                    refreshed.insert(provider.id.clone(), availability);
                }
                Err(error) => {
                    if !options
                        .signal
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled)
                    {
                        self.availability_error = Some(error.message.clone());
                    }
                    return Err(error);
                }
            }
        }
        if providers.is_none() {
            self.availability = refreshed;
        } else {
            self.availability.extend(refreshed);
        }
        self.availability_error = None;
        Ok(())
    }

    pub async fn get_available(
        &mut self,
        provider: Option<&str>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Vec<Arc<ConfiguredModel>>> {
        let scope = provider.map(|id| [id]);
        self.refresh_availability(scope.as_ref().map(|ids| ids.as_slice()), options)
            .await?;
        Ok(self
            .get_models(provider)
            .into_iter()
            .filter(|model| self.has_configured_auth(&model.provider))
            .collect())
    }

    pub fn get_available_snapshot(&self) -> Vec<Arc<ConfiguredModel>> {
        self.get_models(None)
            .into_iter()
            .filter(|model| self.has_configured_auth(&model.provider))
            .collect()
    }

    pub fn has_configured_auth(&self, provider: &str) -> bool {
        self.credentials.has_runtime_api_key(provider)
            || self
                .availability
                .get(provider)
                .is_some_and(|entry| entry.auth.is_some())
    }

    pub fn get_provider_auth_status(&self, id: &str) -> AuthStatus {
        if self.credentials.has_runtime_api_key(id) {
            return AuthStatus {
                configured: true,
                source: Some(AuthSource::Runtime),
                label: None,
            };
        }
        let availability = self.availability.get(id);
        if availability.is_some_and(|entry| entry.stored) {
            return AuthStatus {
                configured: availability.is_some_and(|entry| entry.auth.is_some()),
                source: Some(AuthSource::Stored),
                label: None,
            };
        }
        self.providers
            .get(id)
            .and_then(|provider| configured_request_auth_status(provider, &*self.auth_context))
            .or_else(|| {
                availability?.auth.as_ref().map(|auth| AuthStatus {
                    configured: true,
                    source: Some(AuthSource::Environment),
                    label: auth.source.clone(),
                })
            })
            .unwrap_or_default()
    }

    pub async fn check_auth(
        &self,
        id: &str,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Option<AuthCheck>> {
        let Some(provider) = self.get_provider(id) else {
            return Ok(None);
        };
        if self.credentials.has_runtime_api_key(id) {
            return Ok(Some(AuthCheck {
                auth_type: AuthType::ApiKey,
                source: Some("runtime".into()),
            }));
        }
        Ok(self.provider_availability(provider, options).await?.auth)
    }

    pub fn is_using_oauth(&self, id: &str) -> bool {
        !self.credentials.has_runtime_api_key(id)
            && self
                .availability
                .get(id)
                .and_then(|availability| availability.auth.as_ref())
                .is_some_and(|auth| auth.auth_type == AuthType::OAuth)
    }

    pub fn is_using_subscription(&self, id: &str) -> bool {
        self.is_using_oauth(id)
            && self
                .get_provider(id)
                .and_then(|provider| provider.auth.oauth.as_ref())
                .is_some_and(|oauth| oauth.is_subscription())
    }

    pub fn set_runtime_api_key(&mut self, provider: &str, key: String) {
        self.credentials.set_runtime_api_key(provider, key);
    }

    pub fn remove_runtime_api_key(&mut self, provider: &str) {
        self.credentials.remove_runtime_api_key(provider);
    }

    pub async fn list_credentials(
        &self,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Vec<CredentialInfo>> {
        self.credentials.list(options).await
    }

    pub async fn settle_credential_writes(&self) {
        self.credentials.settled().await;
    }

    pub async fn get_auth(
        &self,
        id: &str,
        overrides: AuthResolutionOverrides<'_>,
    ) -> AuthResultValue<Option<AuthResult>> {
        self.resolve_auth(id, None, overrides).await
    }

    pub async fn get_model_auth(
        &self,
        model: &Model,
        overrides: AuthResolutionOverrides<'_>,
    ) -> AuthResultValue<Option<AuthResult>> {
        self.resolve_auth(&model.provider, Some(model), overrides)
            .await
    }

    async fn resolve_auth(
        &self,
        id: &str,
        model: Option<&Model>,
        overrides: AuthResolutionOverrides<'_>,
    ) -> AuthResultValue<Option<AuthResult>> {
        let Some(provider) = self.get_provider(id) else {
            return Ok(None);
        };
        resolve_request_auth(
            provider,
            &self.credentials,
            &*self.auth_context,
            &self.values,
            model.map(|model| (model.id.as_str(), &model.headers)),
            overrides,
        )
        .await
    }

    pub(crate) async fn compatibility_headers(
        &self,
        model: &Model,
    ) -> AuthResultValue<ProviderHeaders> {
        let mut headers = model.headers.clone();
        if let Some(provider) = self.get_provider(&model.provider) {
            let mut configured = provider.headers.clone();
            if let Some(model_headers) = provider.model_headers.get(&model.id) {
                configured.extend(model_headers.clone());
            }
            let owner = format!("model \"{}/{}\"", model.provider, model.id);
            merge_headers(
                &mut headers,
                self.values.headers(&configured, &owner, None).await?,
            );
            if provider.auth_header {
                return Err(auth_error(format!(
                    "No API key found for \"{}\"",
                    model.provider
                )));
            }
        }
        Ok(headers)
    }

    pub fn get_models_of_type(
        &self,
        model_type: ModelType,
        provider: Option<&str>,
    ) -> Vec<AnyModel> {
        self.providers
            .values()
            .filter(|entry| provider.is_none_or(|id| entry.id == id))
            .flat_map(|entry| {
                let chat = (model_type == ModelType::Chat)
                    .then(|| {
                        entry
                            .models
                            .iter()
                            .map(|model| AnyModel::Chat(model.model.clone()))
                    })
                    .into_iter()
                    .flatten();
                let other = entry
                    .other_models
                    .iter()
                    .filter(move |model| model.model_type() == model_type)
                    .cloned();
                chat.chain(other)
            })
            .collect()
    }

    pub fn get_model_of_type(
        &self,
        model_type: ModelType,
        provider: &str,
        id: &str,
    ) -> Option<AnyModel> {
        self.get_models_of_type(model_type, Some(provider))
            .into_iter()
            .find(|model| model.id() == id)
    }

    pub fn get_available_of_type_snapshot(
        &self,
        model_type: ModelType,
        provider: Option<&str>,
    ) -> Vec<AnyModel> {
        self.get_models_of_type(model_type, provider)
            .into_iter()
            .filter(|model| self.has_configured_auth(model.provider()))
            .collect()
    }

    pub fn one_shot_access(&self, provider: &str) -> OneShotAccess {
        OneShotAccess {
            provider: self.get_provider(provider).cloned(),
            credentials: self.credentials.clone(),
            auth_context: self.auth_context.clone(),
            values: self.values.clone(),
            session_resources: self.session_resources.clone(),
        }
    }

    pub async fn prepare_request(
        &self,
        model: Arc<ConfiguredModel>,
        options: SimpleStreamOptions,
        settings: Option<&SettingsManager>,
        transform: Option<&TransformHeaders>,
    ) -> Result<PreparedRequest, StreamError> {
        let mut request = self
            .prepare_request_untransformed(model, options, settings)
            .await?;
        request.transform_headers(transform).await?;
        Ok(request)
    }

    pub async fn prepare_request_untransformed(
        &self,
        model: Arc<ConfiguredModel>,
        options: SimpleStreamOptions,
        settings: Option<&SettingsManager>,
    ) -> Result<PreparedRequest, StreamError> {
        let transport = settings.map(|settings| settings.get_transport().to_owned());
        self.one_shot_access(&model.provider)
            .prepare_request(model, options, transport)
            .await
    }

    pub async fn stream_simple(
        &self,
        model: Arc<ConfiguredModel>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
        settings: Option<&SettingsManager>,
        transform: Option<&TransformHeaders>,
    ) -> AssistantMessageEventStream {
        let signal = options.stream.signal.clone();
        let result = match self
            .prepare_request(model.clone(), options, settings, transform)
            .await
        {
            Ok(request) => request.start(context),
            Err(error) => Err(error),
        };
        result.unwrap_or_else(|error| failed_stream(&model, error, signal.as_ref()))
    }
}

async fn resolve_request_auth(
    provider: &ModelProvider,
    credentials: &Arc<RuntimeCredentials>,
    auth_context: &dyn AuthContext,
    values: &RequestConfigValues,
    model: Option<(&str, &ProviderHeaders)>,
    overrides: AuthResolutionOverrides<'_>,
) -> AuthResultValue<Option<AuthResult>> {
    let id = provider.id.as_str();
    let signal = overrides.signal;
    let explicit_env = overrides.env;
    race_with_abort_signal(
        async {
            let result = resolve_provider_auth(
                id,
                &provider.auth,
                credentials.clone(),
                auth_context,
                overrides,
            )
            .await?;
            let Some(mut result) = result else {
                return Ok(None);
            };
            let mut env = result.env.clone().unwrap_or_default();
            if let Some(explicit) = explicit_env {
                env.extend(explicit.clone());
            }
            merge_headers(
                &mut result.auth.headers,
                values
                    .headers(&provider.headers, &format!("provider \"{id}\""), Some(&env))
                    .await?,
            );
            if provider.auth_header {
                let key = result
                    .auth
                    .api_key
                    .as_deref()
                    .filter(|key| !key.is_empty())
                    .ok_or_else(|| auth_error("authHeader requires a resolved API key"))?;
                merge_headers(
                    &mut result.auth.headers,
                    IndexMap::from([("Authorization".into(), Some(format!("Bearer {key}")))]),
                );
            }
            if let Some((model_id, model_headers)) = model {
                merge_headers(&mut result.auth.headers, model_headers.clone());
                if let Some(headers) = provider.model_headers.get(model_id) {
                    merge_headers(
                        &mut result.auth.headers,
                        values
                            .headers(headers, &format!("model \"{id}/{model_id}\""), Some(&env))
                            .await?,
                    );
                }
            }
            Ok(Some(result))
        },
        signal,
    )
    .await
}

/// Owned handle for one classifier or image call. Taken while the runtime is locked and used
/// after the lock is released, because the call awaits the provider.
pub struct OneShotAccess {
    provider: Option<ModelProvider>,
    credentials: Arc<RuntimeCredentials>,
    auth_context: Arc<dyn AuthContext>,
    values: RequestConfigValues,
    session_resources: Arc<SessionResources>,
}

impl OneShotAccess {
    pub async fn api_key(&self) -> Option<String> {
        self.resolve_provider_auth()
            .await
            .ok()
            .flatten()?
            .auth
            .api_key
    }

    pub async fn resolve_provider_auth(&self) -> AuthResultValue<Option<AuthResult>> {
        let Some(provider) = &self.provider else {
            return Ok(None);
        };
        resolve_request_auth(
            provider,
            &self.credentials,
            &*self.auth_context,
            &self.values,
            None,
            AuthResolutionOverrides::default(),
        )
        .await
    }

    pub async fn prepare_request(
        &self,
        model: Arc<ConfiguredModel>,
        mut options: SimpleStreamOptions,
        transport: Option<String>,
    ) -> Result<PreparedRequest, StreamError> {
        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| StreamError::new(format!("Unknown provider: {}", model.provider)))?;
        if provider.id != model.provider {
            return Err(StreamError::new(format!(
                "Model provider {} does not match authenticated provider {}",
                model.provider, provider.id
            )));
        }
        let auth = resolve_request_auth(
            provider,
            &self.credentials,
            &*self.auth_context,
            &self.values,
            Some((model.id.as_str(), &model.headers)),
            AuthResolutionOverrides {
                api_key: options.stream.api_key.as_deref(),
                env: Some(&options.stream.env),
                signal: options.stream.signal.as_ref(),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| StreamError::new(request_error_message(&error)))?
        .ok_or_else(|| {
            StreamError::new(format!("Provider is not configured: {}", model.provider))
        })?;
        let mut model = model.model.clone();
        if let Some(base_url) = auth.auth.base_url.filter(|url| !url.is_empty()) {
            Arc::make_mut(&mut model).base_url = base_url;
        }
        let mut headers = get_open_code_session_headers_for(
            &model.provider,
            &model.base_url,
            options.stream.session_id.as_deref(),
        );
        merge_headers(&mut headers, auth.auth.headers);
        merge_headers(&mut headers, std::mem::take(&mut options.stream.headers));
        options.stream.headers = headers;
        if let Some(mut env) = auth.env {
            env.extend(std::mem::take(&mut options.stream.env));
            options.stream.env = env;
        }
        if let Some(mut session_env) = auth.session_env {
            session_env.extend(std::mem::take(&mut options.stream.session_env));
            options.stream.session_env = session_env;
        }
        options.stream.api_key = options.stream.api_key.or(auth.auth.api_key);
        if let Some(transport) = transport {
            options.stream.transport.get_or_insert(transport);
        }
        options
            .stream
            .session_resources
            .get_or_insert_with(|| self.session_resources.clone());
        let api = StreamApi::for_provider(provider, &model)?;
        Ok(PreparedRequest {
            api,
            model,
            options,
            extension_stream: provider.stream_simple.clone(),
        })
    }

    async fn apply_request_auth(
        &self,
        provider: &ModelProvider,
        model: &AnyModel,
        stream: &mut StreamOptions,
    ) -> AuthResultValue<AnyModel> {
        let resolution = resolve_request_auth(
            provider,
            &self.credentials,
            &*self.auth_context,
            &self.values,
            Some((model.id(), model.headers())),
            AuthResolutionOverrides {
                api_key: stream.api_key.as_deref(),
                env: (!stream.env.is_empty()).then_some(&stream.env),
                signal: stream.signal.as_ref(),
                ..Default::default()
            },
        )
        .await?
        .ok_or_else(|| auth_error(format!("Provider is not configured: {}", model.provider())))?;
        let AuthResult {
            auth,
            env,
            session_env,
            ..
        } = resolution;
        let request_model = match auth.base_url.as_deref().filter(|url| !url.is_empty()) {
            Some(base_url) => model.with_base_url(base_url),
            None => model.clone(),
        };
        if stream.api_key.is_none() {
            stream.api_key = auth.api_key;
        }
        let mut headers = get_open_code_session_headers_for(
            request_model.provider(),
            request_model.base_url(),
            stream.session_id.as_deref(),
        );
        merge_headers(&mut headers, auth.headers);
        merge_headers(&mut headers, std::mem::take(&mut stream.headers));
        stream.headers = headers;
        if let Some(mut merged) = env {
            merged.extend(std::mem::take(&mut stream.env));
            stream.env = merged;
        }
        if let Some(mut merged) = session_env {
            merged.extend(std::mem::take(&mut stream.session_env));
            stream.session_env = merged;
        }
        if stream.session_resources.is_none() {
            stream.session_resources = Some(self.session_resources.clone());
        }
        Ok(request_model)
    }

    fn provider_for(&self, model: &AnyModel) -> Result<&ModelProvider, String> {
        self.provider
            .as_ref()
            .ok_or_else(|| format!("Unknown provider: {}", model.provider()))
    }

    pub async fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        mut options: ClassifierOptions,
    ) -> ClassifierResult {
        let any = AnyModel::Classifier(model.clone());
        let prepared = async {
            if context
                .images
                .as_ref()
                .is_some_and(|images| !images.is_empty())
                && !model.input.contains(&InputModality::Image)
            {
                return Err(format!(
                    "Model {}/{} does not accept image input",
                    model.provider, model.id
                ));
            }
            let provider = self.provider_for(&any)?;
            let classifier = provider.classifier.clone().ok_or_else(|| {
                format!(
                    "Provider {} does not support classification",
                    model.provider
                )
            })?;
            let request_model = self
                .apply_request_auth(provider, &any, &mut options.stream)
                .await
                .map_err(|error| request_error_message(&error))?;
            Ok::<_, String>((classifier, request_model))
        }
        .await;
        match prepared {
            Ok((classifier, AnyModel::Classifier(request_model))) => {
                classifier.classify(request_model, context, options).await
            }
            Ok(_) => classifier_error_result(&model, "Model is not a classifier model", &options),
            Err(message) => classifier_error_result(&model, &message, &options),
        }
    }

    pub async fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        mut options: ImagesOptions,
    ) -> AssistantImages {
        let any = AnyModel::Image(model.clone());
        let prepared = async {
            let provider = self.provider_for(&any)?;
            let images = provider.images.clone().ok_or_else(|| {
                format!(
                    "Provider {} does not support image generation",
                    model.provider
                )
            })?;
            let request_model = self
                .apply_request_auth(provider, &any, &mut options.stream)
                .await
                .map_err(|error| request_error_message(&error))?;
            Ok::<_, String>((images, request_model))
        }
        .await;
        match prepared {
            Ok((images, AnyModel::Image(request_model))) => {
                images
                    .generate_images(request_model, context, options)
                    .await
            }
            Ok(_) => image_error_result(&model, "Model is not an image model", &options.stream),
            Err(message) => image_error_result(&model, &message, &options.stream),
        }
    }
}

pub(crate) fn request_error_message(error: &AuthError) -> String {
    error
        .source()
        .map_or_else(|| error.message.clone(), ToString::to_string)
}

fn auth_error(message: impl Into<String>) -> AuthError {
    AuthError::new(AuthErrorKind::Auth, message)
}

pub(crate) fn failed_stream(
    model: &Model,
    error: StreamError,
    signal: Option<&CancellationToken>,
) -> AssistantMessageEventStream {
    let reason = if signal.is_some_and(CancellationToken::is_cancelled) {
        StopReason::Aborted
    } else {
        StopReason::Error
    };
    let message = SharedAssistantMessage::new(AssistantMessage {
        content: Vec::new(),
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: Default::default(),
        stop_reason: reason,
        timestamp: now_ms(),
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        error_message: Some(error.message),
        duration_ms: None,
        metadata: Default::default(),
    });
    let (sender, stream) = AssistantMessageEventStream::channel();
    sender.finish(
        AssistantMessageEvent::Error {
            reason,
            error: message.clone(),
        },
        message,
    );
    stream
}

fn builtins(
    supplied: Option<Vec<ConfiguredModel>>,
    context: &Arc<dyn AuthContext>,
) -> AuthResultValue<IndexMap<String, ModelProvider>> {
    let auth = |id: &str, name: &str| match id {
        "anthropic" => anthropic::provider_auth(),
        "openai-codex" => {
            let context = context.clone();
            ProviderAuth {
                api_key: None,
                oauth: Some(Arc::new(LazyOAuth::new(
                    "OpenAI (ChatGPT Plus/Pro)",
                    true,
                    None,
                    move || {
                        let context = context.clone();
                        Box::pin(async move {
                            OpenAICodexOAuth::system(context)
                                .map(|auth| Arc::new(auth) as Arc<dyn OAuthAuth>)
                        })
                    },
                ))),
            }
        }
        _ => ProviderAuth {
            api_key: Some(Arc::new(CatalogApiKey {
                id: id.to_owned(),
                name: format!("{name} API key"),
            })),
            oauth: None,
        },
    };
    if let Some(models) = supplied {
        let mut providers = IndexMap::new();
        for model in models {
            let id = model.provider.clone();
            let provider = providers
                .entry(id.clone())
                .or_insert_with(|| ModelProvider::new(&id, &id, auth(&id, &id)));
            provider
                .base_url
                .get_or_insert_with(|| model.base_url.clone());
            provider.models.push(Arc::new(model));
        }
        return Ok(providers);
    }
    let mut providers = IndexMap::new();
    for &(id, name, data) in BUILTIN_CATALOGS {
        let groups: IndexMap<String, IndexMap<String, Value>> = serde_json::from_str(data)
            .map_err(|error| auth_error(format!("Invalid {id} catalog: {error}")))?;
        let mut models = IndexMap::new();
        for value in groups
            .into_values()
            .flat_map(IndexMap::into_values)
            .filter(is_chat)
        {
            let model: ConfiguredModel = serde_json::from_value(value)
                .map_err(|error| auth_error(format!("Invalid {id} model: {error}")))?;
            models.insert(model.id.clone(), Arc::new(model));
        }
        let mut provider = ModelProvider::new(id, name, auth(id, name));
        provider.base_url = models.first().map(|(_, model)| model.base_url.clone());
        provider.models = models.into_values().collect();
        providers.insert(id.to_owned(), provider);
    }
    Ok(providers)
}

struct CatalogApiKey {
    id: String,
    name: String,
}

impl ApiKeyAuth for CatalogApiKey {
    fn name(&self) -> &str {
        &self.name
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            env_api_key_auth(&self.name, &[])
                .login(interaction, signal)
                .await
        })
    }

    fn resolve<'a>(
        &'a self,
        context: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let auth = env_api_key_auth(&self.name, &[]);
            let stored = auth.resolve(context, credential, signal).await?;
            Ok(stored.or_else(|| {
                let api_key = get_env_api_key(&self.id, context, &Default::default())?;
                Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(api_key),
                        ..Default::default()
                    },
                    source: find_env_keys(&self.id, context, &Default::default())
                        .and_then(|names| names.first().map(|name| (*name).to_owned())),
                    env: None,
                })
            }))
        })
    }
}

macro_rules! catalog {
    ($id:literal, $name:literal) => {
        (
            $id,
            $name,
            include_str!(concat!(
                "../../../../packages/ai/src/providers/data/",
                $id,
                ".json"
            )),
        )
    };
}

const BUILTIN_CATALOGS: &[(&str, &str, &str)] = &[
    catalog!("amazon-bedrock", "Amazon Bedrock"),
    catalog!("ant-ling", "Ant Ling"),
    catalog!("anthropic", "Anthropic"),
    catalog!("azure", "Azure"),
    catalog!("baseten", "Baseten"),
    catalog!("cerebras", "Cerebras"),
    catalog!("cloudflare-ai-gateway", "Cloudflare AI Gateway"),
    catalog!("cloudflare-workers-ai", "Cloudflare Workers AI"),
    catalog!("deepseek", "DeepSeek"),
    catalog!("fireworks", "Fireworks"),
    catalog!("github-copilot", "GitHub Copilot"),
    catalog!("google", "Google"),
    catalog!("google-vertex", "Google Vertex AI"),
    catalog!("groq", "Groq"),
    catalog!("huggingface", "Hugging Face"),
    catalog!("kimi-coding", "Kimi For Coding"),
    catalog!("meta", "Meta"),
    catalog!("minimax", "MiniMax"),
    catalog!("minimax-cn", "MiniMax CN"),
    catalog!("mistral", "Mistral"),
    catalog!("moonshotai", "Moonshot AI"),
    catalog!("moonshotai-cn", "Moonshot AI CN"),
    catalog!("nvidia", "NVIDIA"),
    catalog!("openai", "OpenAI"),
    catalog!("openai-codex", "OpenAI Codex"),
    catalog!("opencode", "OpenCode Zen"),
    catalog!("opencode-go", "OpenCode Go"),
    catalog!("openrouter", "OpenRouter"),
    catalog!("qwen-token-plan", "Qwen Token Plan Team"),
    catalog!("qwen-token-plan-cn", "Qwen Token Plan Team CN"),
    catalog!("qwen-token-plan-individual", "Qwen Token Plan Individual"),
    catalog!(
        "qwen-token-plan-individual-cn",
        "Qwen Token Plan Individual CN"
    ),
    catalog!("radius", "Radius"),
    catalog!("together", "Together"),
    catalog!("typesafe", "TypeSafe"),
    catalog!("vercel-ai-gateway", "Vercel AI Gateway"),
    catalog!("xai", "xAI"),
    catalog!("xiaomi", "Xiaomi"),
    catalog!("xiaomi-token-plan-ams", "Xiaomi Token Plan AMS"),
    catalog!("xiaomi-token-plan-cn", "Xiaomi Token Plan CN"),
    catalog!("xiaomi-token-plan-sgp", "Xiaomi Token Plan SGP"),
    catalog!("zai", "Z.AI"),
    catalog!("zai-coding-cn", "Z.AI Coding CN"),
];
