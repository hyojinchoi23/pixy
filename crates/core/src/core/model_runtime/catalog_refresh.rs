use std::{collections::HashMap, sync::Arc, time::Duration};

use chrono::DateTime;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::{
    auth::{
        resolve::{AuthResolutionOverrides, resolve_provider_auth},
        types::{
            ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind,
            AuthOperationOptions, AuthResultValue, AuthType, Credential, CredentialStore,
        },
    },
    env_api_keys::get_env_api_key,
    models::{ModelsPublication, PublishFn, RefreshModelsContext},
    providers::{
        openrouter::personalize_openrouter_catalog,
        radius_config::{
            DEFAULT_RADIUS_GATEWAY, get_radius_all_models_from_config, load_radius_gateway_config,
            normalize_radius_gateway_url,
        },
    },
    types::AnyModel,
    utils::http::{Fetch, ReqwestFetch},
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::ModelRuntime;
use crate::{
    core::{
        model_config::ConfiguredModel,
        models_store::{ModelsStore, ModelsStoreEntry},
        provider_composer::ModelProvider,
        remote_catalog_provider::{CatalogMode, RestoredCatalog, restore_catalog},
        runtime_credentials::RuntimeCredentials,
    },
    utils::{
        management_http::{
            FetchError, FetchRequest, FetchResponse, FetchRetryOptions, Fetcher, ReqwestFetcher,
            fetch_with_retry,
        },
        pi_user_agent::get_pi_user_agent,
    },
};

pub const DEFAULT_CATALOG_BASE_URL: &str = "https://pi.dev";
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(4);
const REFRESH_INTERVAL_MS: f64 = 4.0 * 60.0 * 60.0 * 1000.0;
const MODEL_TYPES: &str = "chat,image,classifier";

#[derive(Clone, Default)]
pub struct CatalogRefreshOptions {
    pub force: bool,
    pub signal: CancellationToken,
    pub catalog_base_url: Option<String>,
    pub fetcher: Option<Arc<dyn Fetcher>>,
    pub provider_fetch: Option<Arc<dyn Fetch>>,
    pub providers: Option<Vec<String>>,
}

enum Update {
    Entry(ModelsStoreEntry),
    Unchanged,
}

pub struct CatalogOutcome {
    pub aborted: bool,
    pub errors: Vec<(String, AuthError)>,
    updates: Vec<(String, u64, Update)>,
}

struct Job {
    provider: ModelProvider,
    gateway: Option<String>,
    base_url: Option<String>,
    mode: CatalogMode,
}

pub struct CatalogRefresher {
    store: Arc<dyn ModelsStore>,
    credentials: Arc<RuntimeCredentials>,
    auth_context: Arc<dyn AuthContext>,
    jobs: Vec<Job>,
    version: String,
    local_generated_at: Option<f64>,
    generations: Arc<Mutex<HashMap<String, u64>>>,
    write_order: Arc<tokio::sync::Mutex<()>>,
    mine: HashMap<String, u64>,
}

impl ModelRuntime {
    pub fn catalog_refresher(&self) -> CatalogRefresher {
        CatalogRefresher {
            store: self.models_store.clone(),
            credentials: self.credentials.clone(),
            auth_context: self.auth_context.clone(),
            jobs: self.catalog_jobs(),
            version: self.environment.app_config().version().to_owned(),
            local_generated_at: crate::core::remote_catalog_provider::generated_at(),
            generations: self.catalog_generations.clone(),
            write_order: self.catalog_write_order.clone(),
            mine: HashMap::new(),
        }
    }

    fn config_base_url(&self, id: &str) -> Option<String> {
        self.config
            .get_provider(id)
            .and_then(|entry| entry.base_url.clone())
    }

    fn catalog_jobs(&self) -> Vec<Job> {
        let radius_gateway = |id: &str| {
            let config = self.config.get_provider(id)?;
            (config.oauth.is_some())
                .then(|| config.base_url.clone())
                .flatten()
                .map(|url| {
                    let trimmed = url.trim_end_matches('/');
                    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned()
                })
        };
        let mut jobs: Vec<Job> = self
            .builtins
            .values()
            .map(|provider| Job {
                gateway: radius_gateway(&provider.id),
                base_url: self.config_base_url(&provider.id),
                mode: super::catalog_mode(&self.config, &provider.id),
                provider: provider.clone(),
            })
            .collect();
        for id in self.config.get_provider_ids() {
            if self.builtins.contains_key(id) {
                continue;
            }
            let Some(gateway) = radius_gateway(id) else {
                continue;
            };
            if let Some(provider) = self.providers.get(id) {
                jobs.push(Job {
                    provider: provider.clone(),
                    gateway: Some(gateway),
                    base_url: self.config_base_url(id),
                    mode: super::catalog_mode(&self.config, id),
                });
            }
        }
        jobs
    }

    pub fn apply_catalog_refresh(&mut self, outcome: CatalogOutcome) {
        if self.merge_catalog_refresh(outcome) {
            self.rebuild_providers(false);
        }
    }

    pub(crate) fn apply_catalog_refresh_deferred(&mut self, outcome: CatalogOutcome) {
        if self.merge_catalog_refresh(outcome) {
            self.rebuild_providers(true);
        }
    }

    fn merge_catalog_refresh(&mut self, outcome: CatalogOutcome) -> bool {
        let mut changed = false;
        for (id, generation, update) in outcome.updates {
            let Update::Entry(entry) = update else {
                continue;
            };
            if self.catalog_generations.lock().get(&id) != Some(&generation) {
                continue;
            }
            let (baseline, baseline_other) = self
                .builtins
                .get(&id)
                .map(|provider| (provider.models.clone(), provider.other_models.clone()))
                .unwrap_or_default();
            let mode = super::catalog_mode(&self.config, &id);
            match restore_catalog(&id, mode, &baseline, &baseline_other, entry) {
                Ok(Some(restored)) => {
                    self.local_catalogs.insert(id, restored);
                }
                Ok(None) => {
                    self.local_catalogs.shift_remove(&id);
                }
                Err(_) => continue,
            }
            changed = true;
        }
        changed
    }

    /// Reads the local catalogs, then asks pi.dev (and OpenRouter, Radius) for newer ones and
    /// applies what came back. Per-provider failures are returned, not raised.
    pub async fn refresh_catalogs(
        &mut self,
        options: CatalogRefreshOptions,
    ) -> CatalogOutcomeSummary {
        let signal = options.signal.clone();
        let local = self
            .refresh(super::ModelsRefreshOptions {
                allow_network: false,
                providers: None,
                signal: Some(signal.clone()),
            })
            .await;
        if let Err(error) = local {
            return CatalogOutcomeSummary {
                aborted: signal.is_cancelled(),
                errors: if signal.is_cancelled() {
                    Vec::new()
                } else {
                    vec![("models".to_owned(), error)]
                },
            };
        }
        let outcome = self.catalog_refresher().run(options).await;
        let summary = CatalogOutcomeSummary {
            aborted: outcome.aborted,
            errors: outcome.errors.clone(),
        };
        self.apply_catalog_refresh(outcome);
        summary
    }
}

pub(super) struct LocalCatalog {
    restored: Option<RestoredCatalog>,
    generation: u64,
}

impl ModelRuntime {
    pub(super) fn apply_local_catalog(&mut self, id: &str, local: LocalCatalog) -> bool {
        if self
            .catalog_generations
            .lock()
            .get(id)
            .copied()
            .unwrap_or(0)
            != local.generation
        {
            return false;
        }
        match local.restored {
            Some(restored) => {
                self.local_catalogs.insert(id.to_owned(), restored);
            }
            None => {
                self.local_catalogs.shift_remove(id);
            }
        }
        true
    }
}

pub(super) async fn read_local_catalog(
    runtime: &Mutex<ModelRuntime>,
    id: &str,
    signal: &CancellationToken,
) -> AuthResultValue<Option<LocalCatalog>> {
    let (store, baseline, baseline_other, mode, generation) = {
        let runtime = runtime.lock();
        let Some(builtin) = runtime.builtins.get(id) else {
            return Ok(None);
        };
        (
            runtime.models_store.clone(),
            builtin.models.clone(),
            builtin.other_models.clone(),
            super::catalog_mode(&runtime.config, id),
            runtime
                .catalog_generations
                .lock()
                .get(id)
                .copied()
                .unwrap_or(0),
        )
    };
    let entry = store
        .read(
            id,
            AuthOperationOptions {
                signal: Some(signal.clone()),
            },
        )
        .await?;
    let restored = match entry {
        Some(entry) => restore_catalog(id, mode, &baseline, &baseline_other, entry)?,
        None => None,
    };
    Ok(Some(LocalCatalog {
        restored,
        generation,
    }))
}

pub struct CatalogOutcomeSummary {
    pub aborted: bool,
    pub errors: Vec<(String, AuthError)>,
}

/// Refreshes a runtime shared behind a lock without holding the lock across the network.
pub async fn refresh_shared_catalogs(
    runtime: &Mutex<ModelRuntime>,
    options: CatalogRefreshOptions,
) -> CatalogOutcomeSummary {
    let refresher = runtime.lock().catalog_refresher();
    let signal = options.signal.clone();
    let outcome = refresher.run(options).await;
    let summary = CatalogOutcomeSummary {
        aborted: outcome.aborted,
        errors: outcome.errors.clone(),
    };
    runtime.lock().apply_catalog_refresh_deferred(outcome);
    let _ = super::run_pending_modifications_off_lock(runtime, &signal).await;
    summary
}

fn source_error(message: impl Into<String>) -> AuthError {
    AuthError::new(AuthErrorKind::ModelSource, message)
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn io_error(error: FetchError) -> AuthError {
    source_error(error.message)
}

fn parse_catalog(provider_id: &str, value: &Value) -> Result<Vec<Value>, AuthError> {
    let entries: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => match map.get("models") {
            Some(Value::Array(items)) => items.iter().collect(),
            _ => map.values().collect(),
        },
        _ => {
            return Err(source_error(format!(
                "Invalid model catalog for provider \"{provider_id}\""
            )));
        }
    };
    Ok(entries
        .into_iter()
        .filter_map(Value::as_object)
        .filter(|entry| entry.contains_key("id"))
        .filter(|entry| match entry.get("type") {
            None => true,
            Some(Value::String(kind)) => MODEL_TYPES.split(',').any(|known| known == kind),
            Some(_) => false,
        })
        .map(|entry| {
            let mut entry = entry.clone();
            entry.insert("provider".into(), Value::String(provider_id.to_owned()));
            Value::Object(entry)
        })
        .collect())
}

async fn read_catalog(
    provider_id: &str,
    response: FetchResponse,
) -> Result<(Vec<Value>, f64, Option<String>), AuthError> {
    let last_modified = response
        .header("last-modified")
        .and_then(|value| DateTime::parse_from_rfc2822(value).ok())
        .map_or(0.0, |date| date.timestamp_millis() as f64);
    let etag = response.header("etag").map(str::to_owned);
    let body = response.json().await.map_err(io_error)?;
    Ok((parse_catalog(provider_id, &body)?, last_modified, etag))
}

fn is_newer(last_modified: Option<f64>, local: Option<f64>) -> bool {
    match local {
        None => true,
        Some(local) => last_modified.is_some_and(|remote| remote > local),
    }
}

fn model_key(value: &Value) -> String {
    format!(
        "{}\0{}",
        value.get("type").and_then(Value::as_str).unwrap_or("chat"),
        value.get("id").and_then(Value::as_str).unwrap_or_default()
    )
}

fn merge_models(baseline: Vec<Value>, dynamic: Vec<Value>) -> Vec<Value> {
    let mut merged: IndexMap<String, Value> = IndexMap::new();
    for model in baseline.into_iter().chain(dynamic) {
        merged.insert(model_key(&model), model);
    }
    merged.into_values().collect()
}

fn catalog_url(base: &str, provider_id: &str) -> Result<String, AuthError> {
    let mut url = reqwest::Url::parse(base).map_err(|error| source_error(error.to_string()))?;
    url.set_path("/");
    url.path_segments_mut()
        .map_err(|()| source_error("Invalid catalog URL"))?
        .clear()
        .extend(["api", "models", "providers", provider_id]);
    url.query_pairs_mut().append_pair("types", MODEL_TYPES);
    Ok(url.to_string())
}

fn no_publisher() -> PublishFn {
    Arc::new(
        |_publication: ModelsPublication| -> BoxFuture<'static, AuthResultValue<bool>> {
            Box::pin(async { Ok(true) })
        },
    )
}

fn chat_values(models: &[Arc<ConfiguredModel>]) -> Vec<Value> {
    models
        .iter()
        .filter_map(|model| serde_json::to_value(model.as_ref()).ok())
        .collect()
}

impl CatalogRefresher {
    async fn checked_auth(
        &self,
        provider: &ModelProvider,
        signal: &CancellationToken,
    ) -> AuthResultValue<Option<AuthCheck>> {
        let credential = self
            .credentials
            .read_persistent(
                &provider.id,
                AuthOperationOptions {
                    signal: Some(signal.clone()),
                },
            )
            .await?;
        Ok(match &credential {
            Some(Credential::OAuth(_)) => provider.auth.oauth.as_ref().map(|_| AuthCheck {
                auth_type: AuthType::OAuth,
                source: Some("OAuth".into()),
            }),
            Some(Credential::ApiKey(stored)) => match &provider.auth.api_key {
                Some(api_key) => {
                    api_key
                        .check(&*self.auth_context, Some(stored), signal)
                        .await?
                }
                None => None,
            },
            None => match &provider.auth.api_key {
                Some(api_key) => api_key.check(&*self.auth_context, None, signal).await?,
                None => None,
            },
        })
    }

    async fn refresh_credential(
        &self,
        provider: &ModelProvider,
        signal: &CancellationToken,
    ) -> AuthResultValue<Option<Credential>> {
        let resolved = resolve_provider_auth(
            &provider.id,
            &provider.auth,
            self.credentials.clone() as Arc<dyn CredentialStore>,
            &*self.auth_context,
            AuthResolutionOverrides {
                signal: Some(signal),
                ..Default::default()
            },
        )
        .await?;
        let key = resolved
            .and_then(|result| result.auth.api_key)
            .or_else(|| get_env_api_key(&provider.id, &*self.auth_context, &Default::default()));
        Ok(key.map(|key| {
            Credential::ApiKey(ApiKeyCredential {
                key: Some(key),
                env: None,
            })
        }))
    }

    async fn request_catalog(
        &self,
        fetcher: &dyn Fetcher,
        provider_id: &str,
        base: &str,
        signal: &CancellationToken,
        validator: Option<&str>,
    ) -> AuthResultValue<FetchResponse> {
        let mut request = FetchRequest::new(catalog_url(base, provider_id)?);
        request.headers = vec![
            ("accept".into(), "application/json".into()),
            ("User-Agent".into(), get_pi_user_agent(&self.version)),
        ];
        if let Some(validator) = validator {
            request
                .headers
                .push(("if-none-match".into(), validator.to_owned()));
        }
        fetch_with_retry(
            fetcher,
            request,
            Some(signal),
            &FetchRetryOptions {
                attempt_timeout: Some(ATTEMPT_TIMEOUT),
                ..Default::default()
            },
        )
        .await
        .map_err(io_error)
    }

    fn validate(
        &self,
        provider: &ModelProvider,
        mode: CatalogMode,
        entry: &ModelsStoreEntry,
    ) -> AuthResultValue<()> {
        restore_catalog(
            &provider.id,
            mode,
            &provider.models,
            &provider.other_models,
            entry.clone(),
        )
        .map(|_| ())
    }

    fn superseded(&self, id: &str) -> bool {
        self.mine
            .get(id)
            .is_some_and(|mine| self.generations.lock().get(id) != Some(mine))
    }

    async fn write(
        &self,
        id: &str,
        entry: &ModelsStoreEntry,
        signal: &CancellationToken,
    ) -> AuthResultValue<()> {
        let _order = self.write_order.lock().await;
        if self.superseded(id) {
            return Ok(());
        }
        self.store
            .write(
                id,
                entry.clone(),
                AuthOperationOptions {
                    signal: Some(signal.clone()),
                },
            )
            .await
    }

    async fn refresh_remote(
        &self,
        provider: &ModelProvider,
        stored: Option<ModelsStoreEntry>,
        options: &CatalogRefreshOptions,
        fetcher: &dyn Fetcher,
        base: &str,
    ) -> AuthResultValue<Update> {
        let id = provider.id.as_str();
        let signal = &options.signal;
        if !options.force
            && let Some(stored) = &stored
            && let (Some(checked), Some(_)) = (stored.checked_at, stored.last_modified)
            && now_ms() - checked < REFRESH_INTERVAL_MS
        {
            return Ok(Update::Unchanged);
        }
        let validator = stored
            .as_ref()
            .filter(|entry| !entry.models.is_empty())
            .and_then(|entry| entry.etag.clone());
        let response = self
            .request_catalog(fetcher, id, base, signal, validator.as_deref())
            .await?;
        if signal.is_cancelled() {
            return Ok(Update::Unchanged);
        }
        let checked_at = now_ms();
        if response.status == 304
            && let Some(stored) = &stored
        {
            let entry = ModelsStoreEntry {
                checked_at: Some(checked_at),
                ..stored.clone()
            };
            self.write(id, &entry, signal).await?;
            return Ok(Update::Entry(entry));
        }
        if matches!(response.status, 404 | 501) {
            let mut entry = stored.clone().unwrap_or(ModelsStoreEntry {
                models: Vec::new(),
                last_modified: None,
                checked_at: None,
                etag: None,
            });
            entry.checked_at = Some(checked_at);
            entry.last_modified = Some(0.0);
            entry.etag = None;
            self.write(id, &entry, signal).await?;
            return Ok(Update::Entry(entry));
        }
        if !response.ok() {
            let status = response.status;
            let mut entry = stored.clone().unwrap_or(ModelsStoreEntry {
                models: Vec::new(),
                last_modified: None,
                checked_at: None,
                etag: None,
            });
            entry.checked_at = Some(checked_at);
            self.write(id, &entry, signal).await?;
            return Err(source_error(format!(
                "Model catalog request failed for {id}: {status}"
            )));
        }
        let (models, last_modified, etag) = read_catalog(id, response).await?;
        if signal.is_cancelled() {
            return Ok(Update::Unchanged);
        }
        let entry = ModelsStoreEntry {
            models,
            last_modified: Some(last_modified),
            checked_at: Some(checked_at),
            etag,
        };
        self.validate(provider, CatalogMode::Overlay, &entry)?;
        self.write(id, &entry, signal).await?;
        Ok(Update::Entry(entry))
    }

    async fn refresh_openrouter(
        &self,
        provider: &ModelProvider,
        options: &CatalogRefreshOptions,
        fetcher: &dyn Fetcher,
        provider_fetch: &dyn Fetch,
        base: &str,
        provider_base_url: Option<String>,
    ) -> AuthResultValue<Update> {
        let id = provider.id.as_str();
        let signal = &options.signal;
        let Some(credential) = self.refresh_credential(provider, signal).await? else {
            return Ok(Update::Unchanged);
        };
        let response = self
            .request_catalog(fetcher, id, base, signal, None)
            .await?;
        if signal.is_cancelled() {
            return Ok(Update::Unchanged);
        }
        let mut remote = Vec::new();
        if !matches!(response.status, 404 | 501) {
            if !response.ok() {
                return Err(source_error(format!(
                    "Model catalog request failed for {id}: {}",
                    response.status
                )));
            }
            let (models, last_modified, _) = read_catalog(id, response).await?;
            if is_newer(Some(last_modified), self.local_generated_at) {
                remote =
                    crate::core::remote_catalog_provider::migrate_openrouter_chat_image_api(models);
            }
        }
        let mut builtin = chat_values(&provider.models);
        builtin.extend(
            provider
                .other_models
                .iter()
                .filter_map(|model| serde_json::to_value(model).ok()),
        );
        let merged: Vec<AnyModel> = merge_models(builtin, remote)
            .into_iter()
            .filter_map(AnyModel::from_value)
            .collect();
        let mut context = RefreshModelsContext::new(signal.clone(), no_publisher());
        context.credential = Some(credential);
        context.base_url = provider_base_url;
        let personalized = personalize_openrouter_catalog(merged, &context, provider_fetch).await?;
        if signal.is_cancelled() {
            return Ok(Update::Unchanged);
        }
        let entry = ModelsStoreEntry {
            models: personalized
                .iter()
                .filter_map(|model| serde_json::to_value(model).ok())
                .collect(),
            last_modified: None,
            checked_at: Some(now_ms()),
            etag: None,
        };
        self.validate(provider, CatalogMode::Personalized, &entry)?;
        self.write(id, &entry, signal).await?;
        Ok(Update::Entry(entry))
    }

    async fn refresh_radius(
        &self,
        provider: &ModelProvider,
        gateway: Option<&str>,
        options: &CatalogRefreshOptions,
        provider_fetch: &dyn Fetch,
    ) -> AuthResultValue<Update> {
        let id = provider.id.as_str();
        let signal = &options.signal;
        let Some(credential) = self.refresh_credential(provider, signal).await? else {
            return Ok(Update::Unchanged);
        };
        let api_key = match &credential {
            Credential::ApiKey(key) => key.key.clone(),
            Credential::OAuth(oauth) => Some(oauth.access.clone()),
        };
        let gateway = normalize_radius_gateway_url(gateway.unwrap_or(DEFAULT_RADIUS_GATEWAY));
        let config =
            load_radius_gateway_config(&gateway, api_key.as_deref(), signal, provider_fetch)
                .await
                .map_err(source_error)?;
        if signal.is_cancelled() {
            return Ok(Update::Unchanged);
        }
        let entry = ModelsStoreEntry {
            models: get_radius_all_models_from_config(id, &config)
                .iter()
                .filter_map(|model| serde_json::to_value(model).ok())
                .collect(),
            last_modified: None,
            checked_at: Some(now_ms()),
            etag: None,
        };
        self.validate(provider, CatalogMode::Gateway, &entry)?;
        self.write(id, &entry, signal).await?;
        Ok(Update::Entry(entry))
    }

    pub async fn run(mut self, options: CatalogRefreshOptions) -> CatalogOutcome {
        let default_fetcher: Arc<dyn Fetcher>;
        let fetcher: &dyn Fetcher = match &options.fetcher {
            Some(fetcher) => fetcher.as_ref(),
            None => match self
                .auth_context
                .http_config()
                .map_err(|error| FetchError::new(error.message))
                .and_then(|config| ReqwestFetcher::with_config(&config))
            {
                Ok(fetcher) => {
                    default_fetcher = Arc::new(fetcher);
                    default_fetcher.as_ref()
                }
                Err(error) => {
                    return CatalogOutcome {
                        aborted: false,
                        errors: vec![("models".to_owned(), io_error(error))],
                        updates: Vec::new(),
                    };
                }
            },
        };
        let default_provider_fetch: Arc<dyn Fetch>;
        let provider_fetch: &dyn Fetch = match &options.provider_fetch {
            Some(fetch) => fetch.as_ref(),
            None => match self
                .auth_context
                .http_config()
                .and_then(|config| ReqwestFetch::with_config(&config))
            {
                Ok(fetch) => {
                    default_provider_fetch = Arc::new(fetch);
                    default_provider_fetch.as_ref()
                }
                Err(error) => {
                    return CatalogOutcome {
                        aborted: false,
                        errors: vec![("models".to_owned(), source_error(error.message))],
                        updates: Vec::new(),
                    };
                }
            },
        };
        let base = options
            .catalog_base_url
            .clone()
            .unwrap_or_else(|| DEFAULT_CATALOG_BASE_URL.to_owned());
        let mut outcome = CatalogOutcome {
            aborted: false,
            errors: Vec::new(),
            updates: Vec::new(),
        };
        {
            let mut generations = self.generations.lock();
            for job in &self.jobs {
                if options
                    .providers
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&job.provider.id))
                {
                    continue;
                }
                let next = generations.get(&job.provider.id).copied().unwrap_or(0) + 1;
                generations.insert(job.provider.id.clone(), next);
                self.mine.insert(job.provider.id.clone(), next);
            }
        }
        for job in &self.jobs {
            let provider = &job.provider;
            if options
                .providers
                .as_ref()
                .is_some_and(|ids| !ids.contains(&provider.id))
            {
                continue;
            }
            if options.signal.is_cancelled() {
                outcome.aborted = true;
                break;
            }
            let signal = &options.signal;
            let stored = match self
                .store
                .read(
                    &provider.id,
                    AuthOperationOptions {
                        signal: Some(signal.clone()),
                    },
                )
                .await
            {
                Ok(stored) => stored,
                Err(error) => {
                    outcome.errors.push((provider.id.clone(), error));
                    continue;
                }
            };
            let result = async {
                if job.mode == CatalogMode::Gateway {
                    return self
                        .refresh_radius(provider, job.gateway.as_deref(), &options, provider_fetch)
                        .await;
                }
                if job.mode == CatalogMode::Personalized {
                    return self
                        .refresh_openrouter(
                            provider,
                            &options,
                            fetcher,
                            provider_fetch,
                            &base,
                            job.base_url.clone(),
                        )
                        .await;
                }
                if self.checked_auth(provider, signal).await?.is_none() {
                    return Ok(Update::Unchanged);
                }
                self.refresh_remote(provider, stored, &options, fetcher, &base)
                    .await
            };
            let result = tokio::select! {
                biased;
                () = signal.cancelled() => {
                    outcome.aborted = true;
                    break;
                }
                result = result => result,
            };
            if self.superseded(&provider.id) {
                continue;
            }
            let generation = self.mine.get(&provider.id).copied().unwrap_or(0);
            match result {
                Ok(update) => outcome
                    .updates
                    .push((provider.id.clone(), generation, update)),
                Err(error) => outcome.errors.push((provider.id.clone(), error)),
            }
        }
        outcome
    }
}
