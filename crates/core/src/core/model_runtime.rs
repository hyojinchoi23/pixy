use std::{
    borrow::Cow,
    collections::HashSet,
    error::Error,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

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
        oauth::{
            load::OAuthFlowLoaders,
            openai_codex::OpenAICodexOAuth,
            radius::{RadiusOAuth, RadiusOAuthOptions},
        },
        resolve::{AuthResolutionOverrides, resolve_provider_auth},
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind,
            AuthFuture, AuthInteraction, AuthOperationOptions, AuthResult, AuthResultValue,
            AuthType, Credential, CredentialInfo, CredentialStore, ModelAuth, OAuthAuth,
            OAuthCredential, ProviderAuth,
        },
    },
    env_api_keys::{find_env_keys, get_env_api_key},
    models::{ApiStreamOptions, Provider, classifier_error_result, image_error_result},
    models_generated::{builtin_catalog, is_copilot_catalog_key},
    providers::{
        all::builtin_providers, amazon_bedrock, anthropic, api_streams, cloudflare_auth,
        google_vertex::provider_auth as vertex_provider_auth,
    },
    session_resources::SessionResources,
    types::{
        AnyModel, AssistantImages, AssistantMessage, AssistantMessageEvent,
        AssistantMessageEventStream, ClassifierContext, ClassifierModel, ClassifierOptions,
        ClassifierResult, ImageModel, ImagesContext, ImagesOptions, InputModality, JsonObject,
        Model, ModelType, ProviderHeaders, SharedAssistantMessage, SimpleStreamOptions, StopReason,
        StreamError, StreamOptions, ThinkingLevel, TranscriptContext,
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
    extensions::{
        ModelRoute, ModelRouteReason, ModelRouteRequest, ModelSelection, VirtualModelDefinition,
    },
    messages::AgentMessage as CoreMessage,
    model_config::{ConfiguredModel, ModelConfig, ModelsJsonModel},
    models_store::{
        FileModelsStore, InMemoryCodingAgentModelsStore, ModelsStore, ModelsStoreContext,
        ModelsStoreEntry,
    },
    provider_composer::{
        AuthSource, AuthStatus, ModelProvider, ModifyModelsHook, ProviderAvailableModels,
        ProviderConfigInput, ProviderStream, RefreshModelsRequest, RequestConfigValues,
        compose_model_provider, configured_request_auth_status, merge_headers,
    },
    remote_catalog_provider::{CatalogMode, RestoredCatalog, restore_catalog},
    resolve_config_value::ConfigValues,
    runtime_credentials::RuntimeCredentials,
    session_environment::SessionEnvironment,
    settings_manager::SettingsManager,
    virtual_models::{
        create_virtual_model, find_latest_response, is_virtual_model, message_thinking_level,
    },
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
        let model = resolve_stream_model(model, &options.stream);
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

    pub(crate) fn start_raw(
        self,
        context: TranscriptContext,
        raw_options: JsonObject,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let Self {
            api,
            model,
            options,
            extension_stream,
        } = self;
        let stream = options.stream;
        let model = resolve_stream_model(model, &stream);
        let provider = match api {
            StreamApi::AnthropicMessages => api_streams::anthropic_messages_api(),
            StreamApi::OpenAICompletions => api_streams::openai_completions_api(),
            StreamApi::OpenAIResponses => api_streams::openai_responses_api(),
            StreamApi::OpenAICodexResponses => api_streams::openai_codex_responses_api(),
            StreamApi::GoogleGenerativeAi => api_streams::google_generative_ai_api(),
            StreamApi::GoogleVertex => api_streams::google_vertex_api(),
            StreamApi::MistralConversations => api_streams::mistral_conversations_api(),
            StreamApi::AzureOpenAIResponses => api_streams::azure_openai_responses_api(),
            StreamApi::BedrockConverseStream => api_streams::bedrock_converse_stream_api(),
            StreamApi::Extension => {
                let mut options: SimpleStreamOptions =
                    serde_json::from_value(Value::Object(raw_options))
                        .map_err(|error| StreamError::new(error.to_string()))?;
                options.stream = stream;
                let extension_stream = extension_stream
                    .ok_or_else(|| StreamError::new("Extension stream is unavailable"))?;
                return extension_stream(model, context, options);
            }
        };
        provider.stream(
            model,
            context,
            ApiStreamOptions {
                stream,
                api: raw_options,
            },
        )
    }
}

fn resolve_stream_model(model: Arc<Model>, options: &StreamOptions) -> Arc<Model> {
    if matches!(
        model.provider.as_str(),
        "cloudflare-ai-gateway" | "cloudflare-workers-ai"
    ) {
        pixy_ai::providers::cloudflare_stream::resolve_cloudflare_model(model, &options.env)
    } else {
        model
    }
}

pub type VirtualRoute =
    Arc<dyn Fn(ModelRouteRequest) -> BoxFuture<'static, Result<ModelRoute, String>> + Send + Sync>;

#[derive(Clone)]
struct RegisteredVirtualModel {
    model: Arc<ConfiguredModel>,
    route: VirtualRoute,
}

pub struct ResolveModelOptions {
    pub reason: ModelRouteReason,
    pub thinking_level: ThinkingLevel,
    pub failed: Option<Arc<AssistantMessage>>,
    pub state: Option<Value>,
    pub signal: Option<CancellationToken>,
}

#[derive(Clone, Debug)]
pub struct ResolvedRoute {
    pub model: Arc<ConfiguredModel>,
    pub thinking_level: ThinkingLevel,
    pub state: Option<Value>,
}

pub struct PendingRoute {
    name: String,
    future: BoxFuture<'static, Result<ModelRoute, String>>,
    signal: Option<CancellationToken>,
}

impl PendingRoute {
    pub async fn wait(self) -> Result<(String, ModelRoute), String> {
        let route = match &self.signal {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => {
                    return Err(format!("{} routing was aborted.", self.name));
                }
                route = self.future => route?,
            },
            None => self.future.await?,
        };
        Ok((self.name, route))
    }
}

struct VirtualApiKey;

impl ApiKeyAuth for VirtualApiKey {
    fn name(&self) -> &str {
        "Virtual model"
    }

    fn resolve<'a>(
        &'a self,
        _context: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async {
            Ok(Some(AuthResult {
                session_env: None,
                auth: ModelAuth::default(),
                source: Some("virtual".into()),
                env: None,
            }))
        })
    }
}

type AvailableModelIds = HashSet<(ModelType, String)>;

#[derive(Default)]
struct ProviderAvailability {
    auth: Option<AuthCheck>,
    stored: bool,
    models: Option<AvailableModelIds>,
    filter_credential: Option<Credential>,
}

mod catalog_refresh;
mod credential_sync;
pub use catalog_refresh::{
    CatalogOutcome, CatalogOutcomeSummary, CatalogRefreshOptions, CatalogRefresher,
    DEFAULT_CATALOG_BASE_URL, refresh_shared_catalogs,
};
pub use credential_sync::{
    CredentialOperation, CredentialOperationError, CredentialSynchronizationError,
    SharedRefreshOptions, SharedRefreshResult, list_credentials_shared, login_shared,
    logout_shared, refresh_shared, remove_runtime_api_key_shared, set_runtime_api_key_shared,
};

pub type HttpSettingsSource = Arc<dyn Fn() -> Option<(Option<String>, Option<u64>)> + Send + Sync>;

pub struct ModelRuntime {
    environment: SessionEnvironment,
    http_source: Arc<parking_lot::Mutex<Option<HttpSettingsSource>>>,
    auth_context: Arc<dyn AuthContext>,
    credentials: Arc<RuntimeCredentials>,
    values: RequestConfigValues,
    builtins: IndexMap<String, ModelProvider>,
    native_model_filters: IndexMap<String, Arc<dyn Provider>>,
    local_catalogs: IndexMap<String, RestoredCatalog>,
    extension_providers: IndexMap<String, ProviderConfigInput>,
    refreshed_extension_models: IndexMap<String, Vec<ModelsJsonModel>>,
    extension_oauth_credentials: IndexMap<String, OAuthCredential>,
    native_extension_providers: IndexMap<String, ModelProvider>,
    composed: IndexMap<String, ModelProvider>,
    providers: IndexMap<String, ModelProvider>,
    virtual_models: IndexMap<String, IndexMap<String, RegisteredVirtualModel>>,
    config: ModelConfig,
    models_path: Option<PathBuf>,
    models_store: Arc<dyn ModelsStore>,
    allow_model_network: bool,
    composition_errors: IndexMap<String, String>,
    availability: IndexMap<String, ProviderAvailability>,
    availability_error: Option<String>,
    stored_providers: HashSet<String>,
    provisional_availability: HashSet<String>,
    catalog_generations: Arc<parking_lot::Mutex<std::collections::HashMap<String, u64>>>,
    catalog_write_order: Arc<tokio::sync::Mutex<()>>,
    operation_locks:
        Arc<parking_lot::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    refresh_generations: Arc<parking_lot::Mutex<std::collections::HashMap<String, u64>>>,
    session_resources: Arc<SessionResources>,
    modify_generation: u64,
    pending_modifications: Vec<PendingModification>,
}

pub(crate) struct ExtensionRefreshJob {
    id: String,
    input: ProviderConfigInput,
    credentials: Arc<RuntimeCredentials>,
    models_store: Arc<dyn ModelsStore>,
}

pub(crate) struct ExtensionRefreshOutcome {
    id: String,
    models: Option<Vec<ModelsJsonModel>>,
    credential: Option<OAuthCredential>,
}

pub(crate) async fn run_extension_refresh(
    job: ExtensionRefreshJob,
    allow_network: bool,
    signal: Option<&CancellationToken>,
) -> AuthResultValue<ExtensionRefreshOutcome> {
    let ExtensionRefreshJob {
        id,
        input,
        credentials,
        models_store,
    } = job;
    let credential = credentials
        .read_persistent(
            &id,
            AuthOperationOptions {
                signal: signal.cloned(),
            },
        )
        .await
        .map_err(|cause| {
            AuthError::with_cause(
                AuthErrorKind::Auth,
                format!("Credential store read failed for {id}"),
                cause,
            )
        })?;
    let mut models = None;
    if let Some(refresh) = &input.refresh_models {
        let stored = models_store
            .read(
                &extension_store_key(&id),
                AuthOperationOptions {
                    signal: signal.cloned(),
                },
            )
            .await?
            .and_then(|entry| {
                serde_json::from_value::<Vec<ModelsJsonModel>>(Value::Array(entry.models)).ok()
            });
        let refreshed = refresh(RefreshModelsRequest {
            provider: id.clone(),
            store: Some(models_store.clone()),
            credential: credential.clone(),
            allow_network,
            signal: signal.cloned(),
            base_url: input.base_url.clone(),
        })
        .await;
        check_signal(signal)?;
        match (refreshed, stored) {
            (Ok(refreshed), _) | (Err(_), Some(refreshed)) => models = Some(refreshed),
            (Err(error), None) => return Err(auth_error(error)),
        }
    }
    Ok(ExtensionRefreshOutcome {
        id,
        models,
        credential: match credential {
            Some(Credential::OAuth(oauth)) => Some(oauth),
            _ => None,
        },
    })
}

pub struct PendingModification {
    id: String,
    generation: u64,
    hook: ModifyModelsHook,
    credential: OAuthCredential,
    models: Vec<Value>,
}

impl ModelRuntime {
    pub fn set_http_settings_source(&self, source: HttpSettingsSource) {
        *self.http_source.lock() = Some(source);
    }

    pub fn http_config(&self) -> Result<pixy_ai::utils::http::HttpConfig, StreamError> {
        self.auth_context.http_config()
    }

    pub fn http_idle_timeout_ms(&self) -> Option<u64> {
        let source = self.http_source.lock().clone();
        match source.and_then(|read| read()) {
            Some((_, idle)) => idle,
            None => self.environment.http_idle_timeout_ms(),
        }
    }

    pub fn session_environment(&self) -> &SessionEnvironment {
        &self.environment
    }

    pub(super) fn apply_cache_retention_default(&self, options: &mut StreamOptions) {
        options.apply_cache_retention_default(&*self.auth_context);
    }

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
        let http_source: Arc<parking_lot::Mutex<Option<HttpSettingsSource>>> = Arc::default();
        let current_http = {
            let source = http_source.clone();
            let fallback = (
                environment.http_proxy_setting().map(str::to_owned),
                environment.http_idle_timeout_ms(),
            );
            Arc::new(move || {
                let read = source.lock().clone();
                read.and_then(|read| read())
                    .unwrap_or_else(|| fallback.clone())
            })
        };
        let auth_context: Arc<dyn AuthContext> = Arc::new(
            EnvContext::new(
                move |name: &str| env.env(name),
                Some(environment.home_dir().to_owned()),
            )
            .with_working_dir(environment.cwd().to_owned())
            .with_http_source(current_http)
            .with_extra_ca(environment.extra_ca()),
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
        let mut native: IndexMap<_, _> = if options.builtin_models.is_none() {
            builtin_providers(auth_context.clone())
                .into_iter()
                .map(|provider| (provider.id().to_owned(), provider))
                .collect()
        } else {
            IndexMap::new()
        };
        let builtins = builtins(options.builtin_models, &auth_context, &native)?;
        native
            .retain(|_, provider| provider.has_filter_models() || provider.has_filter_all_models());
        let mut runtime = Self {
            environment: environment.clone(),
            http_source,
            values: RequestConfigValues {
                values: Arc::new(
                    ConfigValues::new(auth_context.clone()).with_environment(environment.clone()),
                ),
                cwd: environment.cwd().to_owned(),
            },
            auth_context,
            credentials: Arc::new(RuntimeCredentials::new(credentials)),
            builtins,
            native_model_filters: native,
            local_catalogs: IndexMap::new(),
            extension_providers: IndexMap::new(),
            refreshed_extension_models: IndexMap::new(),
            extension_oauth_credentials: IndexMap::new(),
            native_extension_providers: IndexMap::new(),
            composed: IndexMap::new(),
            providers: IndexMap::new(),
            virtual_models: IndexMap::new(),
            config,
            models_path,
            models_store,
            allow_model_network: !environment.product_env().offline().is_present()
                && options.allow_model_network,
            composition_errors: IndexMap::new(),
            availability: IndexMap::new(),
            availability_error: None,
            stored_providers: HashSet::new(),
            provisional_availability: HashSet::new(),
            catalog_generations: Arc::default(),
            catalog_write_order: Arc::default(),
            operation_locks: Arc::default(),
            refresh_generations: Arc::default(),
            session_resources: Arc::default(),
            modify_generation: 0,
            pending_modifications: Vec::new(),
        };
        runtime.apply_radius_config();
        runtime.rebuild_providers(false);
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

    /// The Radius gateway origin a provider signs in to: the `models.json` one, else the default.
    pub fn radius_gateway(&self, id: &str) -> String {
        let configured = self
            .config
            .get_provider(id)
            .filter(|entry| entry.oauth.is_some())
            .and_then(|entry| entry.base_url.as_deref())
            .map(|url| {
                let trimmed = url.trim_end_matches('/');
                trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned()
            });
        pixy_ai::providers::radius_config::normalize_radius_gateway_url(
            configured
                .as_deref()
                .unwrap_or(pixy_ai::providers::radius_config::DEFAULT_RADIUS_GATEWAY),
        )
    }

    /// Gives each provider that `models.json` ties to a Radius gateway the account sign-in for that
    /// gateway, adding the provider when no built-in one has its id.
    fn apply_radius_config(&mut self) {
        let configured: Vec<(String, String, String)> = self
            .config
            .get_provider_ids()
            .filter_map(|id| {
                let entry = self.config.get_provider(id)?;
                entry.oauth.as_ref()?;
                let gateway = entry.base_url.as_deref()?.trim_end_matches('/');
                let gateway = gateway.strip_suffix("/v1").unwrap_or(gateway).to_owned();
                Some((
                    id.to_owned(),
                    entry.name.clone().unwrap_or_else(|| id.to_owned()),
                    gateway,
                ))
            })
            .collect();
        for (id, name, gateway) in configured {
            let auth = radius_auth(&name, &gateway, self.auth_context.clone());
            let default_gateway = pixy_ai::providers::radius_config::normalize_radius_gateway_url(
                pixy_ai::providers::radius_config::DEFAULT_RADIUS_GATEWAY,
            );
            let custom = pixy_ai::providers::radius_config::normalize_radius_gateway_url(&gateway)
                != default_gateway;
            match self.builtins.get_mut(&id) {
                Some(provider) => {
                    provider.auth = auth;
                    if custom {
                        provider.models.clear();
                        provider.other_models.clear();
                    }
                }
                None => {
                    self.builtins
                        .insert(id.clone(), ModelProvider::new(&id, &name, auth));
                }
            }
        }
    }

    pub async fn refresh(&mut self, options: ModelsRefreshOptions<'_>) -> AuthResultValue<()> {
        let auth_options = AuthOperationOptions {
            signal: options.signal.clone(),
        };
        check_signal(auth_options.signal.as_ref())?;
        let config = ModelConfig::load(self.models_path.as_deref(), &self.environment).await;
        let mut catalog_updates = IndexMap::new();
        for (id, provider) in &self.builtins {
            if options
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
            let entry = match entry {
                Some(entry) => Some(entry),
                None if catalog_mode(&config, id) == CatalogMode::Gateway => {
                    self.import_legacy_radius_catalog(id, auth_options.signal.as_ref())
                        .await?
                }
                None => None,
            };
            let catalog = match entry {
                Some(entry) => restore_catalog(
                    id,
                    catalog_mode(&config, id),
                    &provider.models,
                    &provider.other_models,
                    entry,
                )?,
                None => None,
            };
            catalog_updates.insert(id.clone(), catalog);
        }
        check_signal(auth_options.signal.as_ref())?;
        self.config = config;
        self.apply_radius_config();
        for (id, models) in catalog_updates {
            if let Some(models) = models {
                self.local_catalogs.insert(id, models);
            } else {
                self.local_catalogs.shift_remove(&id);
            }
        }
        self.refresh_extension_models(&options).await?;
        self.rebuild_providers(false);
        self.refresh_availability(options.providers, auth_options)
            .await
    }

    async fn import_legacy_radius_catalog(
        &self,
        id: &str,
        signal: Option<&CancellationToken>,
    ) -> AuthResultValue<Option<ModelsStoreEntry>> {
        let options = || AuthOperationOptions {
            signal: signal.cloned(),
        };
        let credential = self.credentials.read_persistent(id, options()).await?;
        let Some(Credential::OAuth(credential)) = credential else {
            return Ok(None);
        };
        let legacy = pixy_ai::providers::radius_config::get_radius_models(id, Some(&credential));
        if legacy.is_empty() {
            return Ok(None);
        }
        let entry = ModelsStoreEntry {
            models: legacy.iter().map(AnyModel::to_value).collect(),
            last_modified: None,
            checked_at: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |elapsed| elapsed.as_millis() as f64),
            ),
            etag: None,
        };
        self.models_store
            .write(id, entry.clone(), options())
            .await?;
        Ok(Some(entry))
    }

    async fn refresh_extension_models(
        &mut self,
        options: &ModelsRefreshOptions<'_>,
    ) -> AuthResultValue<()> {
        for job in self.extension_refresh_jobs(options.providers) {
            let outcome =
                run_extension_refresh(job, options.allow_network, options.signal.as_ref()).await?;
            self.apply_extension_refresh(outcome);
        }
        Ok(())
    }

    pub(crate) fn extension_refresh_jobs(
        &self,
        providers: Option<&[&str]>,
    ) -> Vec<ExtensionRefreshJob> {
        self.extension_providers
            .iter()
            .filter(|(id, input)| {
                (input.refresh_models.is_some() || input.modify_models.is_some())
                    && providers.is_none_or(|ids| ids.contains(&id.as_str()))
            })
            .map(|(id, input)| ExtensionRefreshJob {
                id: id.clone(),
                input: input.clone(),
                credentials: self.credentials.clone(),
                models_store: self.models_store.clone(),
            })
            .collect()
    }

    pub(crate) fn apply_extension_refresh(&mut self, outcome: ExtensionRefreshOutcome) {
        if let Some(models) = outcome.models {
            self.refreshed_extension_models
                .insert(outcome.id.clone(), models);
        }
        match outcome.credential {
            Some(oauth) => {
                self.extension_oauth_credentials.insert(outcome.id, oauth);
            }
            None => {
                self.extension_oauth_credentials.shift_remove(&outcome.id);
            }
        }
    }

    pub fn has_pending_modifications(&self) -> bool {
        !self.pending_modifications.is_empty()
    }

    pub fn take_pending_modifications(&mut self) -> Vec<PendingModification> {
        std::mem::take(&mut self.pending_modifications)
    }

    pub fn apply_modification(
        &mut self,
        pending: &PendingModification,
        output: Result<Vec<Value>, String>,
    ) {
        if pending.generation != self.modify_generation {
            return;
        }
        let modified = output.and_then(|values| {
            values
                .into_iter()
                .map(|value| {
                    serde_json::from_value::<ConfiguredModel>(value)
                        .map(Arc::new)
                        .map_err(|error| format!("Invalid model from modifyModels: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()
        });
        match modified {
            Ok(models) => {
                if let Some(provider) = self.composed.get_mut(&pending.id) {
                    provider.models = models;
                    self.sync_provider(&pending.id);
                }
            }
            Err(error) => {
                self.composition_errors.insert(pending.id.clone(), error);
            }
        }
    }

    fn empty_provider(&self, id: &str) -> ModelProvider {
        ModelProvider::new(id, id, ProviderAuth::default())
    }

    fn base_provider(&self, id: &str) -> Option<ModelProvider> {
        let mut base = self.builtins.get(id)?.clone();
        if let Some(restored) = self.local_catalogs.get(id) {
            base.models.clone_from(&restored.models);
            base.other_models.clone_from(&restored.other);
        }
        Some(base)
    }

    fn rebuild_providers(&mut self, defer_hooks: bool) {
        self.modify_generation += 1;
        self.pending_modifications.clear();
        self.composed.clear();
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
        let virtual_ids: Vec<String> = self.virtual_models.keys().cloned().collect();
        for id in ids {
            let builtin = self
                .native_extension_providers
                .get(&id)
                .cloned()
                .or_else(|| self.base_provider(&id));
            let config = self.config.get_provider(&id);
            let refreshed = self.refreshed_extension_models.get(&id);
            let effective = self.extension_providers.get(&id).map(|extension| {
                let mut extension = extension.clone();
                if let Some(models) = refreshed {
                    extension.models = Some(models.clone());
                }
                extension
            });
            let extension = effective.as_ref();
            let provider = builtin.clone().unwrap_or_else(|| self.empty_provider(&id));
            match compose_model_provider(provider, config, extension, &self.values).and_then(
                |provider| {
                    let hook = extension.and_then(|input| input.modify_models.as_ref());
                    match (hook, self.extension_oauth_credentials.get(&id)) {
                        (Some(hook), Some(credential)) if defer_hooks => {
                            let models = provider
                                .models
                                .iter()
                                .map(|model| {
                                    serde_json::to_value(&**model)
                                        .map_err(|error| error.to_string())
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            self.pending_modifications.push(PendingModification {
                                id: id.clone(),
                                generation: self.modify_generation,
                                hook: hook.clone(),
                                credential: credential.clone(),
                                models,
                            });
                            Ok(provider)
                        }
                        (Some(hook), Some(credential)) => {
                            apply_modify_models(provider, hook, credential)
                        }
                        _ => Ok(provider),
                    }
                },
            ) {
                Ok(provider) => {
                    self.composed.insert(id, provider);
                }
                Err(error) => {
                    if let Some(builtin) = builtin {
                        self.composed.insert(id.clone(), builtin);
                    }
                    self.composition_errors.insert(id, error);
                }
            }
        }
        self.providers.clear();
        let all: indexmap::IndexSet<String> =
            self.composed.keys().cloned().chain(virtual_ids).collect();
        for id in all {
            self.sync_provider(&id);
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
            let availability = self.availability.entry(id.to_owned()).or_default();
            if availability.auth.is_none() {
                availability.auth = Some(AuthCheck {
                    source: Some("configured provider".into()),
                    auth_type: AuthType::ApiKey,
                });
                self.provisional_availability.insert(id.to_owned());
            }
        }
        self.native_extension_providers.shift_remove(id);
        self.extension_providers.insert(id.to_owned(), effective);
        self.composed.insert(id.to_owned(), provider);
        self.sync_provider(id);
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
        let configured = self.stored_providers.contains(id)
            || configured_request_auth_status(&effective, &*self.auth_context)
                .is_some_and(|status| status.configured);
        let auth_type = if effective.auth.oauth.is_some() && effective.auth.api_key.is_none() {
            AuthType::OAuth
        } else {
            AuthType::ApiKey
        };
        self.extension_providers.shift_remove(id);
        let checked = !self.provisional_availability.contains(id)
            && self
                .availability
                .get(id)
                .is_some_and(|availability| availability.auth.is_some());
        if !checked {
            self.availability.shift_remove(id);
            self.provisional_availability.remove(id);
            if configured {
                self.availability.insert(
                    id.clone(),
                    ProviderAvailability {
                        auth: Some(AuthCheck {
                            source: Some("configured provider".into()),
                            auth_type,
                        }),
                        stored: self.stored_providers.contains(id),
                        ..Default::default()
                    },
                );
                self.provisional_availability.insert(id.clone());
            }
        }
        let id = id.clone();
        self.composed.insert(id.clone(), effective);
        self.native_extension_providers.insert(id.clone(), provider);
        self.sync_provider(&id);
        Ok(())
    }

    pub fn take_provisional_providers(&mut self) -> Vec<String> {
        self.provisional_availability.drain().collect()
    }

    pub fn unregister_provider(&mut self, id: &str) {
        self.extension_providers.shift_remove(id);
        self.native_extension_providers.shift_remove(id);
        self.availability.shift_remove(id);
        self.provisional_availability.remove(id);
        self.rebuild_providers(true);
    }

    pub fn clear_extension_providers(&mut self) {
        if self.extension_providers.is_empty()
            && self.native_extension_providers.is_empty()
            && self.virtual_models.is_empty()
        {
            return;
        }
        let ids: Vec<String> = self
            .get_registered_provider_ids()
            .map(str::to_owned)
            .collect();
        self.extension_providers.clear();
        self.native_extension_providers.clear();
        self.virtual_models.clear();
        for id in &ids {
            self.availability.shift_remove(id);
            self.provisional_availability.remove(id);
        }
        self.rebuild_providers(true);
    }

    fn sync_provider(&mut self, id: &str) {
        let base = self.composed.get(id).cloned();
        let virtuals: Vec<Arc<ConfiguredModel>> = self
            .virtual_models
            .get(id)
            .map(|models| models.values().map(|entry| entry.model.clone()).collect())
            .unwrap_or_default();
        let mut provider = match (base, virtuals.is_empty()) {
            (Some(provider), true) => provider,
            (None, true) => {
                self.providers.shift_remove(id);
                return;
            }
            (base, false) => {
                let mut provider = base.unwrap_or_else(|| {
                    ModelProvider::new(
                        id,
                        id,
                        ProviderAuth {
                            api_key: Some(Arc::new(VirtualApiKey)),
                            oauth: None,
                        },
                    )
                });
                let ids: std::collections::HashSet<&str> =
                    virtuals.iter().map(|model| model.id.as_str()).collect();
                provider.models.retain(|model| {
                    !is_virtual_model(&model.api) && !ids.contains(model.id.as_str())
                });
                provider.models.extend(virtuals);
                provider
            }
        };
        if let Some(native) = self.native_model_filter(id) {
            provider.available_models = Some(native_available_models(native.clone(), &provider));
        }
        self.providers.insert(id.to_owned(), provider);
    }

    fn native_model_filter(&self, id: &str) -> Option<&Arc<dyn Provider>> {
        self.native_model_filters
            .get(id)
            .filter(|_| !self.native_extension_providers.contains_key(id))
    }

    pub fn register_virtual_model(
        &mut self,
        definition: &VirtualModelDefinition,
        route: VirtualRoute,
    ) -> Result<(), String> {
        let provider_id = definition.provider.as_str();
        let id = definition.id.as_str();
        if crate::utils::text::trim_js(provider_id).is_empty()
            || crate::utils::text::trim_js(id).is_empty()
        {
            return Err("Virtual model provider and id must not be empty.".into());
        }
        if self
            .get_model(provider_id, id)
            .is_some_and(|existing| !is_virtual_model(&existing.api))
        {
            return Err(format!(
                "Virtual model {provider_id}/{id} conflicts with a physical model."
            ));
        }
        self.virtual_models
            .entry(provider_id.to_owned())
            .or_default()
            .insert(
                id.to_owned(),
                RegisteredVirtualModel {
                    model: Arc::new(ConfiguredModel::from(create_virtual_model(definition))),
                    route,
                },
            );
        self.sync_provider(provider_id);
        if !self.composed.contains_key(provider_id) {
            self.availability
                .entry(provider_id.to_owned())
                .or_default()
                .auth
                .get_or_insert_with(|| AuthCheck {
                    source: Some("virtual".into()),
                    auth_type: AuthType::ApiKey,
                });
        }
        Ok(())
    }

    pub fn unregister_virtual_model(&mut self, provider_id: &str, id: &str) {
        let Some(models) = self.virtual_models.get_mut(provider_id) else {
            return;
        };
        if models.shift_remove(id).is_none() {
            return;
        }
        if models.is_empty() {
            self.virtual_models.shift_remove(provider_id);
        }
        self.sync_provider(provider_id);
        if !self.providers.contains_key(provider_id) {
            self.availability.shift_remove(provider_id);
        }
    }

    pub fn get_physical_model(&self, provider: &str, id: &str) -> Option<Arc<ConfiguredModel>> {
        self.get_model(provider, id)
            .filter(|model| !is_virtual_model(&model.api))
    }

    pub fn begin_route(
        &self,
        model: &Model,
        messages: Vec<CoreMessage>,
        options: ResolveModelOptions,
    ) -> Result<PendingRoute, String> {
        let name = format!("Virtual model {}/{}", model.provider, model.id);
        let registered = self
            .virtual_models
            .get(&model.provider)
            .and_then(|models| models.get(&model.id))
            .ok_or_else(|| format!("{name} is not registered."))?;
        let selection = |message: &AssistantMessage| {
            self.get_physical_model(&message.provider, &message.model)
                .map(|physical| ModelSelection {
                    model: physical.model.clone(),
                    thinking_level: message_thinking_level(message),
                })
        };
        let previous = find_latest_response(&messages).and_then(|latest| selection(&latest));
        let failed = options
            .failed
            .and_then(|message| selection(&message).map(|selection| (selection, message)));
        let request = ModelRouteRequest {
            model: registered.model.model.clone(),
            thinking_level: options.thinking_level,
            reason: options.reason,
            previous,
            failed,
            state: options.state,
            messages,
            signal: options.signal.clone(),
        };
        Ok(PendingRoute {
            name,
            future: (registered.route)(request),
            signal: options.signal,
        })
    }

    pub fn finish_route(&self, name: &str, route: ModelRoute) -> Result<ResolvedRoute, String> {
        let selection = route.selection;
        let routed = format!(
            "{name} routed to {}/{}",
            selection.model.provider, selection.model.id
        );
        let target = self
            .get_physical_model(&selection.model.provider, &selection.model.id)
            .ok_or_else(|| format!("{routed}, which is not a physical model."))?;
        if !self.has_configured_auth(&target.provider) {
            return Err(format!("{routed}, which has no credentials."));
        }
        let thinking_level = pixy_ai::models::clamp_thinking_level(
            &target,
            selection.thinking_level.unwrap_or(ThinkingLevel::Off),
        );
        Ok(ResolvedRoute {
            model: target,
            thinking_level,
            state: route.state,
        })
    }

    pub fn begin_direct_route(
        &self,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
    ) -> Result<PendingRoute, String> {
        let messages = context
            .messages
            .iter()
            .filter_map(|message| CoreMessage::from_ai(message).ok())
            .collect();
        self.begin_route(
            model,
            messages,
            ResolveModelOptions {
                reason: ModelRouteReason::Direct,
                thinking_level: options.reasoning.unwrap_or(ThinkingLevel::Off),
                failed: None,
                state: None,
                signal: options.stream.signal.clone(),
            },
        )
    }

    pub async fn resolve_model(
        &self,
        model: &Model,
        messages: Vec<CoreMessage>,
        options: ResolveModelOptions,
    ) -> Result<ResolvedRoute, String> {
        let (name, route) = self.begin_route(model, messages, options)?.wait().await?;
        self.finish_route(&name, route)
    }

    pub fn get_registered_provider_config(&self, id: &str) -> Option<&ProviderConfigInput> {
        self.extension_providers.get(id)
    }

    pub fn get_registered_native_provider(&self, id: &str) -> Option<&ModelProvider> {
        self.native_extension_providers.get(id)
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

    pub fn client_identity(&self) -> pixy_ai::utils::identity::ClientIdentity {
        super::client_identity::get_client_identity(self.environment.app_config().version())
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
        probe_availability(&self.credentials, &*self.auth_context, provider, options).await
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
            let stored = self
                .credentials
                .list(AuthOperationOptions {
                    signal: options.signal.clone(),
                })
                .await?;
            self.stored_providers = stored.into_iter().map(|info| info.provider_id).collect();
            self.availability = refreshed;
            self.provisional_availability.clear();
        } else {
            for id in refreshed.keys() {
                self.provisional_availability.remove(id);
            }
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
        Ok(self.available_chat_models(provider))
    }

    pub fn get_available_snapshot(&self) -> Vec<Arc<ConfiguredModel>> {
        self.available_chat_models(None)
    }

    fn available_chat_models(&self, provider: Option<&str>) -> Vec<Arc<ConfiguredModel>> {
        self.authenticated_providers(provider)
            .flat_map(|provider| {
                let allowed = self.allowed_models(provider, false);
                provider.models.iter().filter(move |model| {
                    model_available(allowed.as_deref(), ModelType::Chat, &model.id)
                })
            })
            .cloned()
            .collect()
    }

    fn authenticated_providers(
        &self,
        provider: Option<&str>,
    ) -> impl Iterator<Item = &ModelProvider> {
        self.providers.values().filter(move |entry| {
            provider.is_none_or(|id| entry.id == id) && self.has_configured_auth(&entry.id)
        })
    }

    fn allowed_models(
        &self,
        provider: &ModelProvider,
        all_types: bool,
    ) -> Option<Cow<'_, AvailableModelIds>> {
        let availability = self.availability.get(&provider.id)?;
        let Some(native) = self.native_model_filter(&provider.id) else {
            return availability.models.as_ref().map(Cow::Borrowed);
        };
        let credential = availability.filter_credential.as_ref();
        if all_types {
            return provider.available_models.as_ref()?(credential).map(Cow::Owned);
        }
        native.has_filter_models().then(|| {
            let models = provider
                .models
                .iter()
                .map(|model| model.model.clone())
                .collect();
            Cow::Owned(
                native
                    .filter_models(models, credential)
                    .iter()
                    .map(|model| (ModelType::Chat, model.id.clone()))
                    .collect(),
            )
        })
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

    /// Signs in with the provider's API key or OAuth flow and stores the credential.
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
            .flat_map(|entry| models_of_type(entry, model_type))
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
        self.authenticated_providers(provider)
            .flat_map(|provider| {
                let allowed = self.allowed_models(provider, true);
                models_of_type(provider, model_type).filter(move |model| {
                    model_available(allowed.as_deref(), model_type, model.id())
                })
            })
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

    pub async fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: pixy_ai::types::DeferredHandle,
        options: pixy_ai::types::DeferredFetchOptions,
        transform: Option<&TransformHeaders>,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.one_shot_access(&model.provider)
            .fetch_deferred(model, handle, options, transform)
            .await
    }

    pub async fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: pixy_ai::types::DeferredHandle,
        options: pixy_ai::types::DeferredCancelOptions,
        transform: Option<&TransformHeaders>,
    ) -> Result<(), StreamError> {
        self.one_shot_access(&model.provider)
            .cancel_deferred(model, handle, options, transform)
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
        if is_virtual_model(&model.api) {
            let routed = match self.begin_direct_route(&model, &context, &options) {
                Ok(pending) => match pending.wait().await {
                    Ok((name, route)) => self.finish_route(&name, route),
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            return match routed {
                Ok(route) => {
                    let options = direct_stream_options(&model, &route, options);
                    Box::pin(self.stream_simple(
                        route.model.clone(),
                        context,
                        options,
                        settings,
                        transform,
                    ))
                    .await
                }
                Err(error) => failed_stream(&model, StreamError::new(error), signal.as_ref()),
            };
        }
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

pub async fn resolve_shared(
    runtime: &parking_lot::Mutex<ModelRuntime>,
    model: &Model,
    messages: Vec<CoreMessage>,
    options: ResolveModelOptions,
) -> Result<ResolvedRoute, String> {
    let pending = runtime.lock().begin_route(model, messages, options)?;
    let (name, route) = pending.wait().await?;
    runtime.lock().finish_route(&name, route)
}

pub fn direct_stream_options(
    virtual_model: &Model,
    route: &ResolvedRoute,
    mut options: SimpleStreamOptions,
) -> SimpleStreamOptions {
    let limit = route.model.max_tokens;
    if let Some(max_tokens) = options.stream.max_tokens
        && limit > 0
    {
        options.stream.max_tokens = Some(max_tokens.min(limit));
    }
    options.reasoning =
        (route.thinking_level != ThinkingLevel::Off).then_some(route.thinking_level);
    if route.model.provider != virtual_model.provider {
        options.stream.api_key = None;
        options.stream.headers.clear();
        options.stream.env.clear();
        options.stream.session_env.clear();
    }
    options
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
        if is_virtual_model(&model.api) {
            return Err(StreamError::new(format!(
                "Virtual model {}/{} must be routed before streaming",
                model.provider, model.id
            )));
        }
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
        if options.stream.http.is_none() {
            options.stream.http = Some(self.auth_context.http_config()?);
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
        options
            .stream
            .apply_cache_retention_default(&*self.auth_context);
        if let Some(mut session_env) = auth.session_env {
            session_env.extend(std::mem::take(&mut options.stream.session_env));
            options.stream.session_env = session_env;
        }
        options.stream.api_key = options.stream.api_key.or(auth.auth.api_key);
        options
            .stream
            .working_dir
            .get_or_insert_with(|| self.values.cwd.clone());
        options
            .stream
            .spawn_env
            .get_or_insert_with(|| Arc::new(self.values.values.command_env()));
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
        if stream.http.is_none() {
            stream.http = Some(
                self.auth_context
                    .http_config()
                    .map_err(|error| auth_error(error.to_string()))?,
            );
        }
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
        stream
            .working_dir
            .get_or_insert_with(|| self.values.cwd.clone());
        stream
            .spawn_env
            .get_or_insert_with(|| Arc::new(self.values.values.command_env()));
        Ok(request_model)
    }

    fn provider_for(&self, model: &AnyModel) -> Result<&ModelProvider, String> {
        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| format!("Unknown provider: {}", model.provider()))?;
        if provider.id != model.provider() {
            return Err(format!(
                "Model provider {} does not match authenticated provider {}",
                model.provider(),
                provider.id
            ));
        }
        Ok(provider)
    }

    pub async fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: pixy_ai::types::DeferredHandle,
        mut options: pixy_ai::types::DeferredFetchOptions,
        transform: Option<&TransformHeaders>,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let any = AnyModel::Chat(model.clone());
        let provider = self.provider_for(&any).map_err(StreamError::new)?;
        let fetch = provider.fetch_deferred.clone().ok_or_else(|| {
            StreamError::new(format!(
                "Provider {} does not support deferred responses",
                model.provider
            ))
        })?;
        let request = self
            .apply_request_auth(provider, &any, &mut options.stream)
            .await
            .map_err(|error| StreamError::new(request_error_message(&error)))?;
        self.transform_stream_headers(&mut options.stream, transform)
            .await?;
        let AnyModel::Chat(request_model) = request else {
            return Err(StreamError::new("Deferred responses require a chat model"));
        };
        fetch(request_model, handle, options)
    }

    pub async fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: pixy_ai::types::DeferredHandle,
        mut options: pixy_ai::types::DeferredCancelOptions,
        transform: Option<&TransformHeaders>,
    ) -> Result<(), StreamError> {
        let any = AnyModel::Chat(model.clone());
        let provider = self.provider_for(&any).map_err(StreamError::new)?;
        let cancel = provider.cancel_deferred.clone().ok_or_else(|| {
            StreamError::new(format!(
                "Provider {} does not support deferred responses",
                model.provider
            ))
        })?;
        let request = self
            .apply_request_auth(provider, &any, &mut options)
            .await
            .map_err(|error| StreamError::new(request_error_message(&error)))?;
        self.transform_stream_headers(&mut options, transform)
            .await?;
        let AnyModel::Chat(request_model) = request else {
            return Err(StreamError::new("Deferred responses require a chat model"));
        };
        cancel(request_model, handle, options).await
    }

    async fn transform_stream_headers(
        &self,
        stream: &mut StreamOptions,
        transform: Option<&TransformHeaders>,
    ) -> Result<(), StreamError> {
        let Some(transform) = transform else {
            return Ok(());
        };
        let headers = std::mem::take(&mut stream.headers);
        stream.headers = transform(headers).await?;
        Ok(())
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

fn apply_modify_models(
    mut provider: ModelProvider,
    hook: &ModifyModelsHook,
    credential: &OAuthCredential,
) -> Result<ModelProvider, String> {
    let input = provider
        .models
        .iter()
        .map(|model| serde_json::to_value(&**model).map_err(|error| error.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let output = hook(input, credential)?;
    provider.models = output
        .into_iter()
        .map(|value| {
            serde_json::from_value::<ConfiguredModel>(value)
                .map(Arc::new)
                .map_err(|error| format!("Invalid model from modifyModels: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(provider)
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

struct SharedProvider {
    id: &'static str,
    name: &'static str,
    base_url: Option<String>,
    models: Vec<Arc<ConfiguredModel>>,
    other_models: Vec<AnyModel>,
}

static SHARED_CATALOG: LazyLock<Result<Vec<SharedProvider>, String>> =
    LazyLock::new(load_shared_catalog);

fn load_shared_catalog() -> Result<Vec<SharedProvider>, String> {
    let catalog = builtin_catalog()?;
    BUILTIN_PROVIDERS
        .iter()
        .map(|&(id, name)| {
            let catalog = catalog
                .get(id)
                .ok_or_else(|| format!("Missing {id} catalog"))?;
            let models: Vec<_> = catalog
                .chat_with_metadata()
                .map(|(model, metadata)| {
                    Arc::new(ConfiguredModel {
                        model: model.clone(),
                        input_limits: metadata.input_limits.clone(),
                        prompt_cache: metadata.prompt_cache.clone(),
                        wire_order: Some(metadata.wire_order.clone()),
                    })
                })
                .collect();
            Ok(SharedProvider {
                id,
                name,
                base_url: models.first().map(|model| model.base_url.clone()),
                models,
                other_models: catalog.other_models().to_vec(),
            })
        })
        .collect()
}

fn models_of_type(
    provider: &ModelProvider,
    model_type: ModelType,
) -> impl Iterator<Item = AnyModel> + '_ {
    let chat = (model_type == ModelType::Chat)
        .then(|| {
            provider
                .models
                .iter()
                .map(|model| AnyModel::Chat(model.model.clone()))
        })
        .into_iter()
        .flatten();
    let other = provider
        .other_models
        .iter()
        .filter(move |model| model.model_type() == model_type)
        .cloned();
    chat.chain(other)
}

fn model_available(allowed: Option<&AvailableModelIds>, model_type: ModelType, id: &str) -> bool {
    allowed.is_none_or(|models| models.contains(&(model_type, id.to_owned())))
}

fn native_available_models(
    native: Arc<dyn Provider>,
    provider: &ModelProvider,
) -> Arc<ProviderAvailableModels> {
    let chat: Vec<_> = provider
        .models
        .iter()
        .map(|model| model.model.clone())
        .collect();
    let other = provider.other_models.clone();
    Arc::new(move |credential| {
        let allowed: Vec<AnyModel> = if native.has_filter_all_models() {
            native
                .filter_all_models(
                    chat.iter()
                        .cloned()
                        .map(AnyModel::Chat)
                        .chain(other.iter().cloned())
                        .collect(),
                    credential,
                )
                .unwrap_or_default()
        } else {
            native
                .filter_models(chat.clone(), credential)
                .into_iter()
                .map(AnyModel::Chat)
                .chain(other.iter().cloned())
                .collect()
        };
        Some(
            allowed
                .iter()
                .map(|model| (model.model_type(), model.id().to_owned()))
                .collect(),
        )
    })
}

fn builtins(
    supplied: Option<Vec<ConfiguredModel>>,
    context: &Arc<dyn AuthContext>,
    native: &IndexMap<String, Arc<dyn Provider>>,
) -> AuthResultValue<IndexMap<String, ModelProvider>> {
    let loaders = OAuthFlowLoaders::system(context.clone(), Arc::new(is_copilot_catalog_key));
    let subscription = |id: &str, name: &str| {
        let (label_name, is_subscription, label, load): (_, _, _, fn(&OAuthFlowLoaders) -> _) =
            match id {
                "anthropic" => (
                    "Anthropic (Claude Pro/Max)",
                    true,
                    None,
                    OAuthFlowLoaders::load_anthropic_oauth,
                ),
                "openai" => (
                    "OpenAI (ChatGPT subscription)",
                    true,
                    Some("Sign in with ChatGPT"),
                    OAuthFlowLoaders::load_openai_chatgpt_oauth,
                ),
                "github-copilot" => (
                    "GitHub Copilot",
                    true,
                    None,
                    OAuthFlowLoaders::load_github_copilot_oauth,
                ),
                "openrouter" => (
                    "OpenRouter OAuth",
                    false,
                    Some("Sign in with OpenRouter"),
                    OAuthFlowLoaders::load_openrouter_oauth,
                ),
                "kimi-coding" => (
                    "Kimi Code (subscription)",
                    true,
                    Some("Sign in with Kimi Code"),
                    OAuthFlowLoaders::load_kimi_coding_oauth,
                ),
                "meta" => (
                    "Meta (Muse subscription)",
                    true,
                    Some("Sign in with Meta"),
                    OAuthFlowLoaders::load_meta_oauth,
                ),
                "xai" => (
                    "xAI (Grok/X subscription)",
                    true,
                    Some("Sign in with SuperGrok or X Premium"),
                    OAuthFlowLoaders::load_xai_oauth,
                ),
                _ => return None,
            };
        let loaders = loaders.clone();
        let _ = name;
        Some(Arc::new(LazyOAuth::new(
            label_name,
            is_subscription,
            label.map(str::to_owned),
            move || load(&loaders),
        )) as Arc<dyn OAuthAuth>)
    };
    let auth = |id: &str, name: &str| match id {
        "anthropic" => ProviderAuth {
            api_key: anthropic::provider_auth().api_key,
            oauth: subscription(id, name),
        },
        "cloudflare-ai-gateway" => ProviderAuth {
            api_key: Some(Arc::new(cloudflare_auth::cloudflare_ai_gateway_auth())),
            oauth: None,
        },
        "cloudflare-workers-ai" => ProviderAuth {
            api_key: Some(Arc::new(cloudflare_auth::cloudflare_workers_ai_auth())),
            oauth: None,
        },
        "radius" => radius_auth(
            "Radius",
            pixy_ai::providers::radius_config::DEFAULT_RADIUS_GATEWAY,
            context.clone(),
        ),
        "amazon-bedrock" => amazon_bedrock::provider_auth(),
        "google-vertex" => vertex_provider_auth(),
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
            oauth: subscription(id, name),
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
    for shared in SHARED_CATALOG.as_ref().map_err(auth_error)? {
        let mut provider = ModelProvider::new(shared.id, shared.name, auth(shared.id, shared.name));
        provider.base_url.clone_from(&shared.base_url);
        provider.models.clone_from(&shared.models);
        provider.other_models.clone_from(&shared.other_models);
        if let Some(native) = native.get(shared.id) {
            provider.images = native.images();
            provider.classifier = native.classifier();
        }
        providers.insert(shared.id.to_owned(), provider);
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

    fn has_login(&self) -> bool {
        true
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

pub(crate) fn catalog_mode(config: &ModelConfig, id: &str) -> CatalogMode {
    if id == "openrouter" {
        CatalogMode::Personalized
    } else if id == "radius"
        || config
            .get_provider(id)
            .is_some_and(|entry| entry.oauth.is_some())
    {
        CatalogMode::Gateway
    } else {
        CatalogMode::Overlay
    }
}

fn radius_auth(name: &str, gateway: &str, context: Arc<dyn AuthContext>) -> ProviderAuth {
    let (login_name, gateway) = (name.to_owned(), gateway.to_owned());
    ProviderAuth {
        api_key: Some(Arc::new(env_api_key_auth(
            "Radius API key",
            &["RADIUS_API_KEY"],
        ))),
        oauth: Some(Arc::new(LazyOAuth::new(name, false, None, move || {
            let options = RadiusOAuthOptions {
                name: login_name.clone(),
                gateway: gateway.clone(),
            };
            let context = context.clone();
            Box::pin(async move {
                RadiusOAuth::system(options, &*context)
                    .map(|auth| Arc::new(auth) as Arc<dyn OAuthAuth>)
            })
        }))),
    }
}

const BUILTIN_PROVIDERS: &[(&str, &str)] = &[
    ("amazon-bedrock", "Amazon Bedrock"),
    ("ant-ling", "Ant Ling"),
    ("anthropic", "Anthropic"),
    ("azure", "Azure"),
    ("baseten", "Baseten"),
    ("cerebras", "Cerebras"),
    ("cloudflare-ai-gateway", "Cloudflare AI Gateway"),
    ("cloudflare-workers-ai", "Cloudflare Workers AI"),
    ("deepseek", "DeepSeek"),
    ("fireworks", "Fireworks"),
    ("github-copilot", "GitHub Copilot"),
    ("google", "Google"),
    ("google-vertex", "Google Vertex AI"),
    ("groq", "Groq"),
    ("huggingface", "Hugging Face"),
    ("kimi-coding", "Kimi For Coding"),
    ("meta", "Meta"),
    ("minimax", "MiniMax"),
    ("minimax-cn", "MiniMax CN"),
    ("mistral", "Mistral"),
    ("moonshotai", "Moonshot AI"),
    ("moonshotai-cn", "Moonshot AI CN"),
    ("nvidia", "NVIDIA"),
    ("openai", "OpenAI"),
    ("openai-codex", "OpenAI Codex"),
    ("opencode", "OpenCode Zen"),
    ("opencode-go", "OpenCode Go"),
    ("openrouter", "OpenRouter"),
    ("qwen-token-plan", "Qwen Token Plan Team"),
    ("qwen-token-plan-cn", "Qwen Token Plan Team CN"),
    ("qwen-token-plan-individual", "Qwen Token Plan Individual"),
    (
        "qwen-token-plan-individual-cn",
        "Qwen Token Plan Individual CN",
    ),
    ("radius", "Radius"),
    ("together", "Together"),
    ("typesafe", "TypeSafe"),
    ("vercel-ai-gateway", "Vercel AI Gateway"),
    ("xai", "xAI"),
    ("xiaomi", "Xiaomi"),
    ("xiaomi-token-plan-ams", "Xiaomi Token Plan AMS"),
    ("xiaomi-token-plan-cn", "Xiaomi Token Plan CN"),
    ("xiaomi-token-plan-sgp", "Xiaomi Token Plan SGP"),
    ("zai", "Z.AI"),
    ("zai-coding-cn", "Z.AI Coding CN"),
];

async fn probe_availability(
    credentials: &RuntimeCredentials,
    auth_context: &dyn AuthContext,
    provider: &ModelProvider,
    options: AuthOperationOptions,
) -> AuthResultValue<ProviderAvailability> {
    check_signal(options.signal.as_ref())?;
    let default_signal = CancellationToken::new();
    let signal = options.signal.as_ref().unwrap_or(&default_signal).clone();
    let credential = credentials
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
                    .check(auth_context, Some(credential), &signal)
                    .await?
            }
            None => None,
        },
        None => match &provider.auth.api_key {
            Some(api_key) => api_key.check(auth_context, None, &signal).await?,
            None => None,
        },
    };
    Ok(ProviderAvailability {
        auth,
        stored: credential.is_some(),
        models: provider
            .available_models
            .as_ref()
            .and_then(|available| available(credential.as_ref())),
        filter_credential: provider.available_models.as_ref().and(credential),
    })
}

pub fn extension_store_key(provider: &str) -> String {
    format!("extension:{provider}")
}

pub fn run_pending_modifications(runtime: &parking_lot::Mutex<ModelRuntime>) {
    let pending = runtime.lock().take_pending_modifications();
    for item in pending {
        let output = (item.hook)(item.models.clone(), &item.credential);
        runtime.lock().apply_modification(&item, output);
    }
}

pub(crate) async fn run_pending_modifications_off_lock(
    runtime: &parking_lot::Mutex<ModelRuntime>,
    signal: &CancellationToken,
) -> AuthResultValue<()> {
    let pending = runtime.lock().take_pending_modifications();
    for item in pending {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let (hook, models, credential) = (
            item.hook.clone(),
            item.models.clone(),
            item.credential.clone(),
        );
        std::thread::spawn(move || {
            let _ = sender.send(hook(models, &credential));
        });
        let output = tokio::select! {
            biased;
            () = signal.cancelled() => return Err(AuthError::new(AuthErrorKind::Cancelled, "The operation was aborted")),
            output = receiver => output.unwrap_or_else(|_| Err("modifyModels hook did not finish".to_owned())),
        };
        runtime.lock().apply_modification(&item, output);
    }
    Ok(())
}

pub fn spawn_pending_modifications(
    runtime: &Arc<parking_lot::Mutex<ModelRuntime>>,
    then: impl FnOnce() + Send + 'static,
) {
    if !runtime.lock().has_pending_modifications() {
        return;
    }
    let runtime = runtime.clone();
    std::thread::spawn(move || {
        run_pending_modifications(&runtime);
        then();
    });
}

#[cfg(test)]
mod tests {
    use pixy_ai::utils::http::{Fetch, HttpRequest, HttpResponse, HttpResponseInfo};
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct Capture(parking_lot::Mutex<Option<Value>>);

    impl Fetch for Capture {
        fn fetch<'a>(
            &'a self,
            request: &'a HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
            *self.0.lock() = Some(request.body.clone());
            Box::pin(async {
                Ok(HttpResponse {
                    info: HttpResponseInfo {
                        status: 400,
                        headers: Default::default(),
                    },
                    body: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn raw_anthropic_stream_keeps_provider_thinking_options() {
        let model: Model = serde_json::from_value(json!({
            "id": "claude-test", "name": "Claude Test", "api": "anthropic-messages",
            "provider": "anthropic", "baseUrl": "https://anthropic.example.test",
            "input": ["text"], "reasoning": true, "contextWindow": 16000, "maxTokens": 8000,
            "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 }
        }))
        .unwrap();
        let capture = Arc::new(Capture::default());
        let request = PreparedRequest {
            api: StreamApi::AnthropicMessages,
            model: Arc::new(model),
            options: SimpleStreamOptions {
                stream: StreamOptions {
                    api_key: Some("test-key".to_owned()),
                    max_tokens: Some(4096),
                    fetch: Some(capture.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            extension_stream: None,
        };
        let transcript = serde_json::from_value(json!({
            "messages": [{"role": "user", "content": "hello", "timestamp": 1}]
        }))
        .unwrap();
        let stream = request
            .start_raw(
                transcript,
                serde_json::from_value(
                    json!({"thinkingEnabled": true, "thinkingBudgetTokens": 2048}),
                )
                .unwrap(),
            )
            .unwrap();
        stream.result().await.unwrap();
        let captured = capture.0.lock();
        let body = captured.as_ref().expect("Anthropic request");
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "display": "summarized", "budget_tokens": 2048})
        );
        assert_eq!(body["max_tokens"], 4096);
    }
}
