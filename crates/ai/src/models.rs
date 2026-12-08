use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures::future::{BoxFuture, join_all};
use indexmap::IndexMap;
use tokio_util::sync::CancellationToken;

mod lazy;
mod provider;

pub use crate::telemetry::ai_telemetry_schema;
pub use lazy::{
    LazyApi, LazyApiCapabilities, LazyApiLoad, LazyStreamObserver, lazy_api, lazy_stream,
};
pub use provider::{
    ApiStreamOptions, ConfiguredProvider, CreateProviderOptions, FetchModels, FetchModelsFuture,
    FilterAllModels, FilterModels, ModelsPersistence, ModelsPublication, Provider, ProviderApis,
    ProviderClassifier, ProviderImages, ProviderStreams, PublishFn, PublishFuture, RefreshFuture,
    RefreshModelsAuth, RefreshModelsContext, create_provider,
};

use crate::{
    auth::{context::EmptyAuthContext, credential_store::InMemoryCredentialStore},
    auth::{
        helpers::{LazyOAuth, cancelable, env_api_key_auth},
        oauth::openai_codex::OpenAICodexOAuth,
        resolve::{
            AuthResolutionOverrides, refresh_stored_oauth_credential, resolve_provider_auth,
        },
        types::{
            AuthCheck, AuthContext, AuthError, AuthErrorKind, AuthInteraction,
            AuthOperationOptions, AuthResult, AuthResultValue, AuthType, Credential,
            CredentialStore, LoginOptions, OAuthAuth, ProviderAuth, check_cancelled,
        },
    },
    env_api_keys::api_key_env_vars,
    models_store::{InMemoryModelsStore, ModelsStore},
    types::{
        AnyModel, AssistantImages, AssistantMessageEventStream, ClassifierContext, ClassifierModel,
        ClassifierOptions, ClassifierResult, Context, ImageModel, ImagesContext, ImagesOptions,
        InputModality, Model, ModelCost, ModelType, OneShotStopReason, ProviderHeaders,
        RequestAuthErrorKind, SharedAssistantMessage, SimpleStreamOptions, StreamError,
        StreamErrorInfo, StreamOptions, ThinkingLevel, Usage, UsageCost,
    },
    utils::{
        event_stream::now_ms,
        identity::{
            ClientIdentity, get_open_code_session_headers, get_open_code_session_headers_for,
            merge_client_identity,
        },
        transcript::normalize_context,
    },
};
use lazy::lazy_stream_with_error;
use provider::AuthOnlyProvider;

pub fn clamp_thinking_level(model: &Model, level: ThinkingLevel) -> ThinkingLevel {
    use ThinkingLevel::{High, Low, Max, Medium, Minimal, Off, Xhigh};
    const LEVELS: [ThinkingLevel; 7] = [Off, Minimal, Low, Medium, High, Xhigh, Max];

    if !model.reasoning {
        return Off;
    }
    let index = LEVELS
        .iter()
        .position(|&candidate| candidate == level)
        .unwrap_or_default();
    LEVELS[index..]
        .iter()
        .chain(LEVELS[..index].iter().rev())
        .copied()
        .find(|candidate| match model.thinking_level_map.get(candidate) {
            Some(mapped) => mapped.is_some(),
            None => !matches!(candidate, Xhigh | Max),
        })
        .unwrap_or(Off)
}

pub fn calculate_cost(model: &Model, usage: &Usage) -> UsageCost {
    calculate_cost_with(&model.cost, usage)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponsesServiceTier {
    Flex,
    Priority,
}

impl ResponsesServiceTier {
    pub(crate) fn cost_multiplier(self, model: &Model) -> f64 {
        const OVERRIDES: &[(&str, ResponsesServiceTier, f64)] =
            &[("gpt-5.5", ResponsesServiceTier::Priority, 2.5)];

        OVERRIDES
            .iter()
            .find(|&&(id, tier, _)| id == model.id && tier == self)
            .map_or(
                match self {
                    Self::Flex => 0.5,
                    Self::Priority => 2.0,
                },
                |&(_, _, multiplier)| multiplier,
            )
    }
}

pub fn calculate_cost_with(cost: &ModelCost, usage: &Usage) -> UsageCost {
    let input_tokens = usage.input + usage.cache_read + usage.cache_write;
    let mut rates = &cost.rates;
    let mut threshold = -1;
    for tier in &cost.tiers {
        if input_tokens > tier.input_tokens_above && tier.input_tokens_above > threshold {
            rates = &tier.rates;
            threshold = tier.input_tokens_above;
        }
    }

    let long_write = usage.cache_write_1h.unwrap_or(0);
    let short_write = usage.cache_write - long_write;
    let image_tokens = cost.image_output.map_or(0, |_| {
        usage.output.min(usage.image_output.unwrap_or(usage.output))
    });
    let input = (rates.input / 1_000_000.0) * usage.input as f64;
    let output = (rates.output * (usage.output - image_tokens) as f64
        + cost.image_output.unwrap_or(0.0) * image_tokens as f64)
        / 1_000_000.0;
    let cache_read = (rates.cache_read / 1_000_000.0) * usage.cache_read as f64;
    let cache_write = (rates.cache_write * short_write as f64
        + rates.input * 2.0 * long_write as f64)
        / 1_000_000.0;
    UsageCost {
        input,
        output,
        cache_read,
        cache_write,
        total: input + output + cache_read + cache_write,
        total_from_provider: Some(false),
    }
}

const THINKING_LEVELS: [ThinkingLevel; 7] = [
    ThinkingLevel::Off,
    ThinkingLevel::Minimal,
    ThinkingLevel::Low,
    ThinkingLevel::Medium,
    ThinkingLevel::High,
    ThinkingLevel::Xhigh,
    ThinkingLevel::Max,
];

pub fn get_supported_thinking_levels(model: &Model) -> Vec<ThinkingLevel> {
    if !model.reasoning {
        return vec![ThinkingLevel::Off];
    }
    THINKING_LEVELS
        .into_iter()
        .filter(|level| match model.thinking_level_map.get(level) {
            Some(None) => false,
            Some(Some(_)) => true,
            None => !matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max),
        })
        .collect()
}

pub fn has_api(model: &AnyModel, api: &str) -> bool {
    matches!(model, AnyModel::Chat(chat) if chat.api == api)
}

pub fn models_are_equal(a: Option<&AnyModel>, b: Option<&AnyModel>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.model_type() == b.model_type() && a.id() == b.id() && a.provider() == b.provider()
        }
        _ => false,
    }
}

pub fn get_model_type(model: &AnyModel) -> ModelType {
    model.model_type()
}

pub fn is_model_type(model: &AnyModel, model_type: ModelType) -> bool {
    model.model_type() == model_type
}

pub type TransformHeaders =
    Arc<dyn Fn(ProviderHeaders) -> BoxFuture<'static, ProviderHeaders> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ModelsRequestTransforms {
    pub transform_headers: Option<TransformHeaders>,
}

#[derive(Default)]
pub struct CreateModelsOptions {
    pub credentials: Option<Arc<dyn CredentialStore>>,
    pub models_store: Option<Arc<dyn ModelsStore>>,
    pub auth_context: Option<Arc<dyn AuthContext>>,
    pub identity: Option<ClientIdentity>,
}

#[derive(Default)]
pub struct ModelsRefreshOptions {
    pub allow_network: Option<bool>,
    pub providers: Option<Vec<String>>,
    pub force: Option<bool>,
    pub signal: Option<CancellationToken>,
}

#[derive(Default)]
pub struct ModelsRefreshResult {
    pub aborted: bool,
    pub errors: IndexMap<String, AuthError>,
}

#[derive(Default)]
struct RefreshState {
    generations: HashMap<String, u64>,
    controllers: HashMap<String, (u64, CancellationToken)>,
    chains: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

struct RefreshShared {
    store: Arc<dyn ModelsStore>,
    state: Mutex<RefreshState>,
}

impl RefreshShared {
    fn state(&self) -> MutexGuard<'_, RefreshState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn supersede_locked(state: &mut RefreshState, provider_id: &str) -> u64 {
        let generation = state.generations.get(provider_id).copied().unwrap_or(0) + 1;
        state.generations.insert(provider_id.into(), generation);
        if let Some((_, previous)) = state.controllers.remove(provider_id) {
            previous.cancel();
        }
        generation
    }

    fn supersede(&self, provider_id: &str) -> u64 {
        Self::supersede_locked(&mut self.state(), provider_id)
    }

    fn begin(&self, provider_id: &str, parent: &CancellationToken) -> (u64, CancellationToken) {
        let mut state = self.state();
        let generation = Self::supersede_locked(&mut state, provider_id);
        let controller = parent.child_token();
        state
            .controllers
            .insert(provider_id.into(), (generation, controller.clone()));
        (generation, controller)
    }

    fn finish(&self, provider_id: &str, generation: u64) {
        let mut state = self.state();
        if state
            .controllers
            .get(provider_id)
            .is_some_and(|(current, _)| *current == generation)
        {
            state.controllers.remove(provider_id);
        }
    }

    fn is_current(&self, provider_id: &str, generation: u64) -> bool {
        self.state().generations.get(provider_id).copied() == Some(generation)
    }

    fn chain(&self, provider_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.state()
            .chains
            .entry(provider_id.into())
            .or_default()
            .clone()
    }

    async fn publish(
        self: Arc<Self>,
        provider_id: String,
        generation: u64,
        signal: CancellationToken,
        publication: ModelsPublication,
    ) -> AuthResultValue<bool> {
        let chain = self.chain(&provider_id);
        let _turn = tokio::select! {
            biased;
            () = signal.cancelled() => return Ok(false),
            turn = chain.lock_owned() => turn,
        };
        if signal.is_cancelled() || !self.is_current(&provider_id, generation) {
            return Ok(false);
        }
        let options = || AuthOperationOptions {
            signal: Some(signal.clone()),
        };
        match publication.persist {
            ModelsPersistence::Keep => {}
            ModelsPersistence::Delete => self.store.delete(&provider_id, options()).await?,
            ModelsPersistence::Write(entry) => {
                self.store.write(&provider_id, entry, options()).await?;
            }
        }
        if signal.is_cancelled() || !self.is_current(&provider_id, generation) {
            return Ok(false);
        }
        if let Some(update) = publication.update {
            update();
        }
        Ok(true)
    }
}

#[derive(Clone)]
struct Runtime {
    credentials: Arc<dyn CredentialStore>,
    auth_context: Arc<dyn AuthContext>,
    shared: Arc<RefreshShared>,
}

fn merge_header_set(base: &mut ProviderHeaders, overrides: &ProviderHeaders) {
    for (name, value) in overrides {
        base.retain(|existing, _| !existing.eq_ignore_ascii_case(name));
        base.insert(name.clone(), value.clone());
    }
}

pub fn image_error_result(
    model: &ImageModel,
    message: &str,
    stream: &StreamOptions,
) -> AssistantImages {
    AssistantImages {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        output: Vec::new(),
        response_id: None,
        usage: None,
        stop_reason: if stream
            .signal
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            OneShotStopReason::Aborted
        } else {
            OneShotStopReason::Error
        },
        error_message: Some(message.to_owned()),
        timestamp: now_ms(),
    }
}

pub fn classifier_error_result(
    model: &ClassifierModel,
    message: &str,
    options: &ClassifierOptions,
) -> ClassifierResult {
    ClassifierResult {
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        answers: Default::default(),
        usage: None,
        response_id: None,
        stop_reason: if options
            .stream
            .signal
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            OneShotStopReason::Aborted
        } else {
            OneShotStopReason::Error
        },
        error_message: Some(message.to_owned()),
        timestamp: now_ms(),
    }
}

fn aborted() -> AuthError {
    AuthError::cancelled()
}

impl Runtime {
    async fn read_credential(
        &self,
        provider_id: &str,
        signal: &CancellationToken,
    ) -> AuthResultValue<Option<Credential>> {
        self.credentials
            .read(
                provider_id,
                AuthOperationOptions {
                    signal: Some(signal.clone()),
                },
            )
            .await
            .map_err(|error| {
                AuthError::with_cause(
                    AuthErrorKind::Auth,
                    format!("Credential store read failed for {provider_id}"),
                    error,
                )
            })
    }

    async fn check_provider_auth(
        &self,
        provider: &dyn Provider,
        credential: Option<&Credential>,
        signal: &CancellationToken,
    ) -> AuthResultValue<Option<AuthCheck>> {
        if let Some(Credential::OAuth(_)) = credential {
            return Ok(provider.auth().oauth.as_ref().map(|_| AuthCheck {
                source: Some("OAuth".into()),
                auth_type: AuthType::OAuth,
            }));
        }
        let Some(api_key) = provider.auth().api_key.as_deref() else {
            return Ok(None);
        };
        let stored = match credential {
            Some(Credential::ApiKey(stored)) => Some(stored),
            _ => None,
        };
        api_key
            .check(&*self.auth_context, stored, signal)
            .await
            .map_err(|error| {
                AuthError::with_cause(
                    AuthErrorKind::Auth,
                    format!("API key auth check failed for provider {}", provider.id()),
                    error,
                )
            })
    }

    async fn resolve_refresh_credential(
        &self,
        provider: &dyn Provider,
        stored: Option<&Credential>,
        signal: &CancellationToken,
    ) -> AuthResultValue<Option<Credential>> {
        if let Some(Credential::OAuth(stored)) = stored {
            let Some(oauth) = provider.auth().oauth.clone() else {
                return Ok(None);
            };
            if (now_ms() as f64) < stored.expires {
                return Ok(Some(Credential::OAuth(stored.clone())));
            }
            if signal.is_cancelled() {
                return Ok(None);
            }
            let refreshed = refresh_stored_oauth_credential(
                self.credentials.clone(),
                provider.id(),
                oauth,
                |current| (now_ms() as f64) >= current.expires,
                signal,
            )
            .await?;
            return Ok(refreshed.map(Credential::OAuth));
        }
        let Some(api_key) = provider.auth().api_key.as_deref() else {
            return Ok(None);
        };
        let stored = match stored {
            Some(Credential::ApiKey(stored)) => Some(stored),
            _ => None,
        };
        let Some(result) = api_key.resolve(&*self.auth_context, stored, signal).await? else {
            return Ok(None);
        };
        Ok(Some(Credential::ApiKey(
            crate::auth::types::ApiKeyCredential {
                key: result.auth.api_key,
                env: result.env,
            },
        )))
    }

    async fn run_refresh_phase(
        &self,
        provider: &dyn Provider,
        credential: Option<Credential>,
        allow_network: bool,
        force: Option<bool>,
        generation: u64,
        signal: &CancellationToken,
    ) -> AuthResultValue<()> {
        let stored = self
            .shared
            .store
            .read(
                provider.id(),
                AuthOperationOptions {
                    signal: Some(signal.clone()),
                },
            )
            .await?
            .map(|mut entry| {
                entry
                    .models
                    .retain(|model| AnyModel::from_value(model.clone()).is_some());
                entry
            });
        let shared = self.shared.clone();
        let provider_id = provider.id().to_owned();
        let publish_signal = signal.clone();
        let publisher: PublishFn = Arc::new(move |publication| {
            Box::pin(shared.clone().publish(
                provider_id.clone(),
                generation,
                publish_signal.clone(),
                publication,
            ))
        });
        let mut context = RefreshModelsContext::new(signal.clone(), publisher);
        context.credential = credential;
        context.stored = stored;
        context.allow_network = allow_network;
        context.force = if allow_network { force } else { None };
        context.base_url = provider.base_url().map(str::to_owned);
        context.http = self.auth_context.http_config();
        provider.refresh_models(context).await
    }

    async fn refresh_provider(
        self,
        provider: Arc<dyn Provider>,
        allow_network: bool,
        force: Option<bool>,
        caller_signal: CancellationToken,
    ) -> Option<(String, AuthError)> {
        let provider_id = provider.id().to_owned();
        let (generation, signal) = self.shared.begin(&provider_id, &caller_signal);
        let operation = async {
            let (stored_credential, credential_error) =
                match self.read_credential(&provider_id, &signal).await {
                    Ok(credential) => (credential, None),
                    Err(error) => (None, Some(error)),
                };
            self.run_refresh_phase(
                &*provider,
                stored_credential.clone(),
                false,
                None,
                generation,
                &signal,
            )
            .await?;
            if let Some(error) = credential_error {
                return Err(error);
            }
            if !allow_network || signal.is_cancelled() {
                return Ok(());
            }
            let network = if provider.refresh_models_auth() == RefreshModelsAuth::Configured {
                self.check_provider_auth(&*provider, stored_credential.as_ref(), &signal)
                    .await?
                    .map(|_| None)
            } else {
                self.resolve_refresh_credential(&*provider, stored_credential.as_ref(), &signal)
                    .await?
                    .map(Some)
            };
            let Some(credential) = network else {
                return Ok(());
            };
            self.run_refresh_phase(&*provider, credential, true, force, generation, &signal)
                .await
        };
        let outcome = tokio::select! {
            biased;
            () = signal.cancelled() => Err(aborted()),
            result = operation => result,
        };
        self.shared.finish(&provider_id, generation);
        match outcome {
            Err(error) if !signal.is_cancelled() => Some((provider_id, error)),
            _ => None,
        }
    }
}

pub struct Models {
    runtime: Runtime,
    providers: IndexMap<String, Arc<dyn Provider>>,
    session_resources: Arc<crate::session_resources::SessionResources>,
    identity: Option<ClientIdentity>,
    telemetry_instruments: crate::telemetry::TelemetryInstruments,
}

pub fn create_models(options: CreateModelsOptions) -> Models {
    let store = options
        .models_store
        .unwrap_or_else(|| Arc::new(InMemoryModelsStore::default()));
    Models {
        runtime: Runtime {
            credentials: options
                .credentials
                .unwrap_or_else(|| Arc::new(InMemoryCredentialStore::default())),
            auth_context: options
                .auth_context
                .unwrap_or_else(|| Arc::new(EmptyAuthContext)),
            shared: Arc::new(RefreshShared {
                store,
                state: Mutex::default(),
            }),
        },
        providers: IndexMap::new(),
        session_resources: Arc::default(),
        identity: options.identity,
        telemetry_instruments: Default::default(),
    }
}

impl Models {
    pub fn new(credentials: Arc<dyn CredentialStore>, auth_context: Arc<dyn AuthContext>) -> Self {
        let codex_context = auth_context.clone();
        let codex = LazyOAuth::new("OpenAI (ChatGPT Plus/Pro)", true, None, move || {
            let context = codex_context.clone();
            Box::pin(async move {
                OpenAICodexOAuth::system(context).map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
            })
        });
        let mut models = create_models(CreateModelsOptions {
            credentials: Some(credentials),
            auth_context: Some(auth_context),
            ..Default::default()
        });
        models.set_provider_auth("anthropic", crate::providers::anthropic::provider_auth());
        models.set_provider_auth(
            "openai",
            ProviderAuth {
                api_key: Some(Arc::new(env_api_key_auth(
                    "OpenAI API key",
                    api_key_env_vars("openai"),
                ))),
                oauth: None,
            },
        );
        models.set_provider_auth(
            "openai-codex",
            ProviderAuth {
                api_key: None,
                oauth: Some(Arc::new(codex)),
            },
        );
        models
    }

    pub fn session_resources(&self) -> &Arc<crate::session_resources::SessionResources> {
        &self.session_resources
    }

    pub fn set_provider_auth(&mut self, provider_id: impl Into<String>, auth: ProviderAuth) {
        let provider_id = provider_id.into();
        self.set_provider(Arc::new(AuthOnlyProvider::new(provider_id, auth)));
    }

    pub fn set_provider(&mut self, provider: Arc<dyn Provider>) {
        let id = provider.id().to_owned();
        self.runtime.shared.supersede(&id);
        self.providers.insert(id, provider);
    }

    pub fn delete_provider(&mut self, id: &str) {
        self.runtime.shared.supersede(id);
        self.providers.shift_remove(id);
    }

    pub fn clear_providers(&mut self) {
        let controller_ids: Vec<String> = self
            .runtime
            .shared
            .state()
            .controllers
            .keys()
            .cloned()
            .collect();
        let ids: Vec<String> = self
            .providers
            .keys()
            .cloned()
            .chain(controller_ids)
            .collect();
        for id in ids {
            self.runtime.shared.supersede(&id);
        }
        self.providers.clear();
    }

    pub fn get_providers(&self) -> Vec<Arc<dyn Provider>> {
        self.providers.values().cloned().collect()
    }

    pub fn get_provider(&self, id: &str) -> Option<Arc<dyn Provider>> {
        self.providers.get(id).cloned()
    }

    pub fn get_models(&self, provider: Option<&str>) -> Vec<Arc<Model>> {
        match provider {
            Some(id) => self
                .providers
                .get(id)
                .and_then(|entry| entry.get_models().ok())
                .unwrap_or_default(),
            None => self
                .providers
                .values()
                .filter_map(|entry| entry.get_models().ok())
                .flatten()
                .collect(),
        }
    }

    pub fn get_all_models(&self, provider: Option<&str>) -> Vec<AnyModel> {
        match provider {
            Some(id) => self
                .providers
                .get(id)
                .and_then(|entry| entry.get_all_models().ok())
                .unwrap_or_default(),
            None => self
                .providers
                .values()
                .filter_map(|entry| entry.get_all_models().ok())
                .flatten()
                .collect(),
        }
    }

    pub fn get_models_of_type(
        &self,
        model_type: ModelType,
        provider: Option<&str>,
    ) -> Vec<AnyModel> {
        self.get_all_models(provider)
            .into_iter()
            .filter(|model| model.model_type() == model_type)
            .collect()
    }

    pub fn get_model(&self, provider: &str, id: &str) -> Option<Arc<Model>> {
        self.get_models(Some(provider))
            .into_iter()
            .find(|model| model.id == id)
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

    pub async fn refresh(&self, options: ModelsRefreshOptions) -> ModelsRefreshResult {
        let allow_network = options.allow_network.unwrap_or(true);
        let caller_signal = options.signal.unwrap_or_default();
        if caller_signal.is_cancelled() {
            return ModelsRefreshResult {
                aborted: true,
                errors: IndexMap::new(),
            };
        }
        let refreshable: Vec<Arc<dyn Provider>> = self
            .providers
            .values()
            .filter(|provider| {
                provider.refreshes_models()
                    && options
                        .providers
                        .as_ref()
                        .is_none_or(|selected| selected.iter().any(|id| id == provider.id()))
            })
            .cloned()
            .collect();
        let results = join_all(refreshable.into_iter().map(|provider| {
            self.runtime.clone().refresh_provider(
                provider,
                allow_network,
                options.force,
                caller_signal.clone(),
            )
        }))
        .await;
        ModelsRefreshResult {
            aborted: caller_signal.is_cancelled(),
            errors: results.into_iter().flatten().collect(),
        }
    }

    pub async fn check_auth(
        &self,
        provider_id: &str,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Option<AuthCheck>> {
        let signal = options.signal.unwrap_or_default();
        check_cancelled(&signal)?;
        let Some(provider) = self.providers.get(provider_id) else {
            return Ok(None);
        };
        let credential = self.runtime.read_credential(provider_id, &signal).await?;
        cancelable(
            &signal,
            self.runtime
                .check_provider_auth(&**provider, credential.as_ref(), &signal),
        )
        .await
    }

    async fn authenticated_providers(
        &self,
        provider_id: Option<&str>,
        signal: &CancellationToken,
    ) -> AuthResultValue<Vec<(Arc<dyn Provider>, Option<Credential>)>> {
        check_cancelled(signal)?;
        let providers: Vec<Arc<dyn Provider>> = match provider_id {
            Some(id) => self.providers.get(id).cloned().into_iter().collect(),
            None => self.get_providers(),
        };
        let checks = join_all(providers.into_iter().map(|provider| async move {
            let credential = self.runtime.read_credential(provider.id(), signal).await?;
            let auth = self
                .runtime
                .check_provider_auth(&*provider, credential.as_ref(), signal)
                .await?;
            Ok::<_, AuthError>((provider, credential, auth))
        }))
        .await;
        let mut authenticated = Vec::new();
        for check in checks {
            let (provider, credential, auth) = check?;
            if auth.is_some() {
                authenticated.push((provider, credential));
            }
        }
        Ok(authenticated)
    }

    pub async fn get_available(
        &self,
        provider_id: Option<&str>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Vec<Arc<Model>>> {
        let signal = options.signal.unwrap_or_default();
        cancelable(&signal, async {
            let mut available = Vec::new();
            for (provider, credential) in self.authenticated_providers(provider_id, &signal).await?
            {
                let models = provider.get_models()?;
                available.extend(provider.filter_models(models, credential.as_ref()));
            }
            Ok(available)
        })
        .await
    }

    pub async fn get_available_of_type(
        &self,
        model_type: ModelType,
        provider_id: Option<&str>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Vec<AnyModel>> {
        Ok(self
            .get_all_available(provider_id, options)
            .await?
            .into_iter()
            .filter(|model| model.model_type() == model_type)
            .collect())
    }

    pub async fn get_all_available(
        &self,
        provider_id: Option<&str>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Vec<AnyModel>> {
        let signal = options.signal.unwrap_or_default();
        cancelable(&signal, async {
            let mut available = Vec::new();
            for (provider, credential) in self.authenticated_providers(provider_id, &signal).await?
            {
                let models = provider.get_all_models()?;
                if provider.has_filter_all_models() {
                    available.extend(
                        provider
                            .filter_all_models(models, credential.as_ref())
                            .unwrap_or_default(),
                    );
                } else if provider.has_filter_models() {
                    let allowed: Vec<String> = provider
                        .filter_models(provider.get_models()?, credential.as_ref())
                        .iter()
                        .map(|model| model.id.clone())
                        .collect();
                    available.extend(models.into_iter().filter(|model| {
                        model.model_type() != ModelType::Chat
                            || allowed.iter().any(|id| id == model.id())
                    }));
                } else {
                    available.extend(models);
                }
            }
            Ok(available)
        })
        .await
    }

    pub async fn get_auth(
        &self,
        provider_id: &str,
        overrides: AuthResolutionOverrides<'_>,
    ) -> AuthResultValue<Option<AuthResult>> {
        let Some(provider) = self.providers.get(provider_id) else {
            return Ok(None);
        };
        resolve_provider_auth(
            provider_id,
            provider.auth(),
            self.runtime.credentials.clone(),
            &*self.runtime.auth_context,
            overrides,
        )
        .await
    }

    pub async fn get_model_auth(
        &self,
        model: &AnyModel,
        overrides: AuthResolutionOverrides<'_>,
    ) -> AuthResultValue<Option<AuthResult>> {
        let Some(mut result) = self.get_auth(model.provider(), overrides).await? else {
            return Ok(None);
        };
        if !model.headers().is_empty() {
            merge_header_set(&mut result.auth.headers, model.headers());
        }
        Ok(Some(result))
    }

    pub async fn login(
        &self,
        provider_id: &str,
        auth_type: AuthType,
        interaction: &dyn AuthInteraction,
        options: LoginOptions<'_>,
        signal: &CancellationToken,
    ) -> AuthResultValue<Credential> {
        check_cancelled(signal)?;
        let provider = self.providers.get(provider_id).ok_or_else(|| {
            AuthError::new(
                AuthErrorKind::Auth,
                format!("Unknown provider: {provider_id}"),
            )
        })?;
        let credential = cancelable(signal, async {
            match auth_type {
                AuthType::ApiKey => {
                    if let Some(auth) = &provider.auth().api_key {
                        return auth
                            .login(interaction, signal)
                            .await
                            .map(Credential::ApiKey);
                    }
                }
                AuthType::OAuth => {
                    if let Some(auth) = &provider.auth().oauth {
                        return auth
                            .login(interaction, options, signal)
                            .await
                            .map(Credential::OAuth);
                    }
                }
            }
            Err(AuthError::new(
                AuthErrorKind::Auth,
                format!("{provider_id} does not support {auth_type:?} login"),
            ))
        })
        .await?;
        let stored = credential.clone();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark_started = started.clone();
        let modify = self.runtime.credentials.modify(
            provider_id,
            Box::new(move |_| {
                mark_started.store(true, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Ok(Some(stored)) })
            }),
            AuthOperationOptions {
                signal: Some(signal.clone()),
            },
        );
        tokio::pin!(modify);
        let modified = loop {
            tokio::select! {
                biased;
                result = &mut modify => break result,
                () = signal.cancelled(), if !started.load(std::sync::atomic::Ordering::SeqCst) => {
                    if !started.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(AuthError::cancelled());
                    }
                }
            }
        };
        modified.map_err(|error| {
            if signal.is_cancelled() {
                AuthError::cancelled()
            } else {
                AuthError::with_cause(
                    AuthErrorKind::Auth,
                    format!("Credential store modify failed for {provider_id}"),
                    error,
                )
            }
        })?;
        Ok(credential)
    }

    pub async fn logout(
        &self,
        provider_id: &str,
        options: AuthOperationOptions,
    ) -> AuthResultValue<()> {
        options.check()?;
        let signal = options.signal.clone();
        self.runtime
            .credentials
            .delete(provider_id, options)
            .await
            .map_err(|error| {
                if signal.is_some_and(|signal| signal.is_cancelled()) {
                    AuthError::cancelled()
                } else {
                    AuthError::with_cause(
                        AuthErrorKind::Auth,
                        format!("Credential store delete failed for {provider_id}"),
                        error,
                    )
                }
            })
    }

    fn request_provider(&self, model: &Arc<Model>) -> Result<Arc<dyn Provider>, AuthError> {
        self.providers.get(&model.provider).cloned().ok_or_else(|| {
            AuthError::for_request(RequestAuthErrorKind::UnknownProvider, &model.provider)
        })
    }

    async fn apply_auth(
        &self,
        model: &Arc<Model>,
        stream: &mut StreamOptions,
        transforms: &ModelsRequestTransforms,
    ) -> AuthResultValue<Arc<Model>> {
        let resolution = self
            .get_model_auth(
                &AnyModel::Chat(model.clone()),
                AuthResolutionOverrides {
                    api_key: stream.api_key.as_deref(),
                    env: (!stream.env.is_empty()).then_some(&stream.env),
                    signal: stream.signal.as_ref(),
                    ..Default::default()
                },
            )
            .await?
            .ok_or_else(|| {
                AuthError::for_request(RequestAuthErrorKind::ProviderNotConfigured, &model.provider)
            })?;
        let AuthResult {
            auth,
            env,
            session_env,
            ..
        } = resolution;
        let request_model = match auth.base_url.as_deref().filter(|url| !url.is_empty()) {
            Some(base_url) => {
                let mut request_model = (**model).clone();
                request_model.base_url = base_url.into();
                Arc::new(request_model)
            }
            None => model.clone(),
        };
        if stream.api_key.is_none() {
            stream.api_key = auth.api_key;
        }
        let mut headers =
            get_open_code_session_headers(&request_model, stream.session_id.as_deref());
        merge_header_set(&mut headers, &auth.headers);
        merge_header_set(&mut headers, &stream.headers);
        if let Some(transform) = &transforms.transform_headers {
            headers = transform(headers).await;
        }
        stream.headers = headers;
        if let Some(mut merged) = env {
            merged.extend(std::mem::take(&mut stream.env));
            stream.env = merged;
        }
        stream.apply_cache_retention_default(&*self.runtime.auth_context);
        if let Some(mut merged) = session_env {
            merged.extend(std::mem::take(&mut stream.session_env));
            stream.session_env = merged;
        }
        if let Some(identity) = &self.identity {
            stream.identity = merge_client_identity(identity, &stream.identity);
        }
        stream.auth = None;
        if stream.session_resources.is_none() {
            stream.session_resources = Some(self.session_resources.clone());
        }
        Ok(request_model)
    }

    async fn apply_request_auth(
        &self,
        model: &AnyModel,
        stream: &mut StreamOptions,
        transforms: &ModelsRequestTransforms,
    ) -> AuthResultValue<AnyModel> {
        let resolution = self
            .get_model_auth(
                model,
                AuthResolutionOverrides {
                    api_key: stream.api_key.as_deref(),
                    env: (!stream.env.is_empty()).then_some(&stream.env),
                    signal: stream.signal.as_ref(),
                    ..Default::default()
                },
            )
            .await?
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Auth,
                    format!("Provider is not configured: {}", model.provider()),
                )
            })?;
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
        merge_header_set(&mut headers, &auth.headers);
        merge_header_set(&mut headers, &stream.headers);
        if let Some(transform) = &transforms.transform_headers {
            headers = transform(headers).await;
        }
        stream.headers = headers;
        if let Some(mut merged) = env {
            merged.extend(std::mem::take(&mut stream.env));
            stream.env = merged;
        }
        if let Some(mut merged) = session_env {
            merged.extend(std::mem::take(&mut stream.session_env));
            stream.session_env = merged;
        }
        if let Some(identity) = &self.identity {
            stream.identity = merge_client_identity(identity, &stream.identity);
        }
        stream.auth = None;
        if stream.session_resources.is_none() {
            stream.session_resources = Some(self.session_resources.clone());
        }
        Ok(request_model)
    }

    pub async fn generate_images(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        options: ImagesOptions,
    ) -> AssistantImages {
        self.generate_images_with(model, context, options, ModelsRequestTransforms::default())
            .await
    }

    pub async fn generate_images_with(
        &self,
        model: Arc<ImageModel>,
        context: ImagesContext,
        mut options: ImagesOptions,
        transforms: ModelsRequestTransforms,
    ) -> AssistantImages {
        let prepared = async {
            let provider = self
                .providers
                .get(&model.provider)
                .cloned()
                .ok_or_else(|| {
                    AuthError::new(
                        AuthErrorKind::Provider,
                        format!("Unknown provider: {}", model.provider),
                    )
                })?;
            let images = provider.images().ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Provider,
                    format!(
                        "Provider {} does not support image generation",
                        model.provider
                    ),
                )
            })?;
            let request_model = self
                .apply_request_auth(
                    &AnyModel::Image(model.clone()),
                    &mut options.stream,
                    &transforms,
                )
                .await?;
            Ok::<_, AuthError>((images, request_model))
        }
        .await;
        match prepared {
            Ok((images, AnyModel::Image(request_model))) => {
                images
                    .generate_images(request_model, context, options)
                    .await
            }
            Ok(_) => image_error_result(&model, "Model is not an image model", &options.stream),
            Err(error) => image_error_result(&model, &error.message, &options.stream),
        }
    }

    pub async fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> ClassifierResult {
        self.classify_with(model, context, options, ModelsRequestTransforms::default())
            .await
    }

    pub async fn classify_with(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        mut options: ClassifierOptions,
        transforms: ModelsRequestTransforms,
    ) -> ClassifierResult {
        let prepared = async {
            if context
                .images
                .as_ref()
                .is_some_and(|images| !images.is_empty())
                && !model.input.contains(&InputModality::Image)
            {
                return Err(AuthError::new(
                    AuthErrorKind::Provider,
                    format!(
                        "Model {}/{} does not accept image input",
                        model.provider, model.id
                    ),
                ));
            }
            let provider = self
                .providers
                .get(&model.provider)
                .cloned()
                .ok_or_else(|| {
                    AuthError::new(
                        AuthErrorKind::Provider,
                        format!("Unknown provider: {}", model.provider),
                    )
                })?;
            let classifier = provider.classifier().ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Provider,
                    format!(
                        "Provider {} does not support classification",
                        model.provider
                    ),
                )
            })?;
            let request_model = self
                .apply_request_auth(
                    &AnyModel::Classifier(model.clone()),
                    &mut options.stream,
                    &transforms,
                )
                .await?;
            Ok::<_, AuthError>((classifier, request_model))
        }
        .await;
        match prepared {
            Ok((classifier, AnyModel::Classifier(request_model))) => {
                classifier.classify(request_model, context, options).await
            }
            Ok(_) => classifier_error_result(&model, "Model is not a classifier model", &options),
            Err(error) => classifier_error_result(&model, &error.message, &options),
        }
    }

    pub fn stream(
        self: &Arc<Self>,
        model: Arc<Model>,
        context: Context,
        options: ApiStreamOptions,
        transforms: ModelsRequestTransforms,
    ) -> AssistantMessageEventStream {
        let transcript = normalize_context(context);
        let signal = options.stream.signal.clone();
        let observer = crate::telemetry::observe_model_request(
            &self.telemetry_instruments,
            &model,
            options.stream.telemetry.as_ref(),
            options
                .api
                .get("reasoning")
                .and_then(serde_json::Value::as_str),
            false,
        );
        let models = self.clone();
        let setup_model = model.clone();
        lazy_stream_with_error(
            model,
            async move {
                let provider = models.request_provider(&setup_model)?;
                let mut options = options;
                let request_model = models
                    .apply_auth(&setup_model, &mut options.stream, &transforms)
                    .await?;
                provider
                    .stream(request_model, transcript, options)
                    .map_err(stream_setup_error)
            },
            Some(observer),
            signal,
            request_stream_error,
        )
    }

    pub async fn complete(
        self: &Arc<Self>,
        model: Arc<Model>,
        context: Context,
        options: ApiStreamOptions,
        transforms: ModelsRequestTransforms,
    ) -> Result<SharedAssistantMessage, StreamError> {
        self.stream(model, context, options, transforms)
            .result()
            .await
    }

    pub fn stream_simple(
        self: &Arc<Self>,
        model: Arc<Model>,
        context: Context,
        options: SimpleStreamOptions,
        transforms: ModelsRequestTransforms,
    ) -> AssistantMessageEventStream {
        let transcript = normalize_context(context);
        let signal = options.stream.signal.clone();
        let reasoning = options
            .reasoning
            .and_then(|level| serde_json::to_value(level).ok())
            .and_then(|value| value.as_str().map(str::to_owned));
        let observer = crate::telemetry::observe_model_request(
            &self.telemetry_instruments,
            &model,
            options.stream.telemetry.as_ref(),
            reasoning.as_deref(),
            false,
        );
        let models = self.clone();
        let setup_model = model.clone();
        lazy_stream_with_error(
            model,
            async move {
                let provider = models.request_provider(&setup_model)?;
                let mut options = options;
                let request_model = models
                    .apply_auth(&setup_model, &mut options.stream, &transforms)
                    .await?;
                provider
                    .stream_simple(request_model, transcript, options)
                    .map_err(stream_setup_error)
            },
            Some(observer),
            signal,
            request_stream_error,
        )
    }

    pub async fn complete_simple(
        self: &Arc<Self>,
        model: Arc<Model>,
        context: Context,
        options: SimpleStreamOptions,
        transforms: ModelsRequestTransforms,
    ) -> Result<SharedAssistantMessage, StreamError> {
        self.stream_simple(model, context, options, transforms)
            .result()
            .await
    }

    pub fn stream_deferred(
        self: &Arc<Self>,
        model: Arc<Model>,
        handle: crate::types::DeferredHandle,
        options: crate::types::DeferredFetchOptions,
        transforms: ModelsRequestTransforms,
    ) -> AssistantMessageEventStream {
        let signal = options.stream.signal.clone();
        let observer = crate::telemetry::observe_model_request(
            &self.telemetry_instruments,
            &model,
            options.stream.telemetry.as_ref(),
            None,
            true,
        );
        let models = self.clone();
        let setup_model = model.clone();
        lazy_stream_with_error(
            model,
            async move {
                let provider = models.request_provider(&setup_model)?;
                let mut options = options;
                let request_model = models
                    .apply_auth(&setup_model, &mut options.stream, &transforms)
                    .await?;
                provider
                    .fetch_deferred(request_model, handle, options)
                    .ok_or_else(|| {
                        AuthError::new(
                            AuthErrorKind::Provider,
                            format!(
                                "Provider {} does not support deferred responses",
                                setup_model.provider
                            ),
                        )
                    })?
                    .map_err(stream_setup_error)
            },
            Some(observer),
            signal,
            request_stream_error,
        )
    }

    pub async fn fetch_deferred(
        self: &Arc<Self>,
        model: Arc<Model>,
        handle: crate::types::DeferredHandle,
        options: crate::types::DeferredFetchOptions,
        transforms: ModelsRequestTransforms,
    ) -> Result<SharedAssistantMessage, StreamError> {
        self.stream_deferred(model, handle, options, transforms)
            .result()
            .await
    }

    pub async fn cancel_deferred(
        self: &Arc<Self>,
        model: Arc<Model>,
        handle: crate::types::DeferredHandle,
        mut options: crate::types::DeferredCancelOptions,
        transforms: ModelsRequestTransforms,
    ) -> AuthResultValue<()> {
        let provider = self.request_provider(&model)?;
        let request_model = self.apply_auth(&model, &mut options, &transforms).await?;
        provider
            .cancel_deferred(request_model, handle, options)
            .ok_or_else(|| {
                AuthError::new(
                    AuthErrorKind::Provider,
                    format!(
                        "Provider {} does not support deferred responses",
                        model.provider
                    ),
                )
            })?
            .await
            .map_err(|error| AuthError::new(AuthErrorKind::Stream, error.message))
    }
}

fn stream_setup_error(error: StreamError) -> AuthError {
    let kind = error
        .error_info
        .and_then(|info| info.request_auth_error)
        .map_or(AuthErrorKind::Stream, AuthErrorKind::Request);
    AuthError::new(kind, error.message)
}

fn request_stream_error(error: AuthError) -> StreamError {
    if let AuthErrorKind::Request(kind) = error.kind {
        let info = StreamErrorInfo {
            detail: Some(error.message.clone()),
            request_auth_error: Some(kind),
            ..Default::default()
        };
        StreamError::new(error.message).with_info(info)
    } else {
        StreamError::new(error.message)
    }
}

pub(crate) async fn apply_stream_auth(
    model: &mut Arc<Model>,
    options: &mut StreamOptions,
) -> Result<(), StreamError> {
    let Some(models) = options.auth.take() else {
        return Ok(());
    };
    if !models.providers.contains_key(&model.provider) {
        return Err(request_stream_error(AuthError::for_request(
            RequestAuthErrorKind::UnknownProvider,
            &model.provider,
        )));
    }
    let resolved = models
        .get_auth(
            &model.provider,
            AuthResolutionOverrides {
                api_key: options.api_key.as_deref(),
                env: Some(&options.env),
                signal: options.signal.as_ref(),
                ..Default::default()
            },
        )
        .await
        .map_err(request_stream_error)?
        .ok_or_else(|| {
            request_stream_error(AuthError::for_request(
                RequestAuthErrorKind::ProviderNotConfigured,
                &model.provider,
            ))
        })?;
    if options.api_key.is_none() {
        options.api_key = resolved.auth.api_key;
    }
    if let Some(base_url) = resolved.auth.base_url.filter(|url| !url.is_empty()) {
        Arc::make_mut(model).base_url = base_url;
    }
    let mut headers = resolved.auth.headers;
    merge_headers(&mut headers, model.headers.clone());
    merge_headers(&mut headers, std::mem::take(&mut options.headers));
    options.headers = headers;
    if let Some(mut env) = resolved.env {
        env.extend(std::mem::take(&mut options.env));
        options.env = env;
    }
    options.apply_cache_retention_default(&*models.runtime.auth_context);
    if let Some(mut env) = resolved.session_env {
        env.extend(std::mem::take(&mut options.session_env));
        options.session_env = env;
    }
    Ok(())
}

fn merge_headers(base: &mut ProviderHeaders, overrides: ProviderHeaders) {
    for (name, value) in overrides {
        base.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        base.insert(name, value);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;
    use crate::models_store::InMemoryModelsStore;

    #[test]
    fn concurrent_refresh_begins_cancel_the_superseded_controller() {
        for _ in 0..500 {
            let shared = Arc::new(RefreshShared {
                store: Arc::new(InMemoryModelsStore::default()),
                state: Mutex::new(RefreshState::default()),
            });
            let parent = CancellationToken::new();
            let barrier = Arc::new(Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let (shared, parent, barrier) =
                        (shared.clone(), parent.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        shared.begin("provider", &parent)
                    })
                })
                .collect();
            let mut begun: Vec<_> = handles
                .into_iter()
                .map(|handle| handle.join().expect("begin thread"))
                .collect();
            begun.sort_by_key(|(generation, _)| *generation);
            assert!(begun[0].1.is_cancelled());
            assert!(!begun[1].1.is_cancelled());
        }
    }
}
