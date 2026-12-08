use std::{fmt, future::Future, sync::Arc};

use futures::future::join_all;
use parking_lot::Mutex;
use pixy_ai::auth::types::{
    ApiKeyCredential, AuthError, AuthErrorKind, AuthInteraction, AuthOperationOptions,
    AuthResultValue, AuthType, Credential, CredentialStore, LoginOptions,
};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::{
    CatalogRefreshOptions, ModelRuntime, ProviderAvailability, catalog_refresh::read_local_catalog,
    probe_availability, run_extension_refresh, run_pending_modifications_off_lock,
};
use crate::utils::abort::check_signal;
use crate::{core::provider_composer::ProviderRefreshContext, utils::management_http::Fetcher};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialOperation {
    Login,
    Logout,
    SetRuntimeApiKey,
    RemoveRuntimeApiKey,
}

impl CredentialOperation {
    fn name(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Logout => "logout",
            Self::SetRuntimeApiKey => "setRuntimeApiKey",
            Self::RemoveRuntimeApiKey => "removeRuntimeApiKey",
        }
    }
}

/// A credential change was committed, but updating the local model state failed afterwards.
/// The committed value is readable only through `credential()`; Debug and Display never show it.
pub struct CredentialSynchronizationError {
    provider_id: String,
    operation: CredentialOperation,
    credential: Option<Credential>,
    cause: AuthError,
}

impl CredentialSynchronizationError {
    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn operation(&self) -> CredentialOperation {
        self.operation
    }

    pub fn credential(&self) -> Option<&Credential> {
        self.credential.as_ref()
    }

    pub fn cause(&self) -> &AuthError {
        &self.cause
    }
}

impl fmt::Debug for CredentialSynchronizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialSynchronizationError")
            .field("provider_id", &self.provider_id)
            .field("operation", &self.operation)
            .field("has_credential", &self.credential.is_some())
            .field("cause_kind", &self.cause.kind)
            .finish()
    }
}

impl fmt::Display for CredentialSynchronizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Credential {} committed for {}, but local synchronization failed",
            self.operation.name(),
            self.provider_id
        )
    }
}

impl std::error::Error for CredentialSynchronizationError {}

#[derive(Debug)]
pub enum CredentialOperationError {
    Auth(AuthError),
    Synchronization(Box<CredentialSynchronizationError>),
}

impl fmt::Display for CredentialOperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(error) => write!(formatter, "{}", error.message),
            Self::Synchronization(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for CredentialOperationError {}

impl From<AuthError> for CredentialOperationError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

fn aborted() -> AuthError {
    AuthError::new(AuthErrorKind::Cancelled, "The operation was aborted")
}

async fn race<T>(
    signal: &CancellationToken,
    work: impl Future<Output = AuthResultValue<T>>,
) -> AuthResultValue<T> {
    tokio::select! {
        biased;
        () = signal.cancelled() => Err(aborted()),
        result = work => result,
    }
}

async fn acquire(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    signal: &CancellationToken,
) -> AuthResultValue<OwnedMutexGuard<()>> {
    let lock = runtime.lock().operation_lock(provider_id);
    let guard = tokio::select! {
        biased;
        () = signal.cancelled() => return Err(aborted()),
        guard = lock.lock_owned() => guard,
    };
    check_signal(Some(signal))?;
    Ok(guard)
}

impl ModelRuntime {
    fn operation_lock(&self, provider_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.operation_locks
            .lock()
            .entry(provider_id.to_owned())
            .or_default()
            .clone()
    }
}

fn bump(table: &Mutex<std::collections::HashMap<String, u64>>, provider_id: &str) -> u64 {
    let mut table = table.lock();
    let next = table.get(provider_id).copied().unwrap_or(0) + 1;
    table.insert(provider_id.to_owned(), next);
    next
}

fn next_generation(runtime: &Mutex<ModelRuntime>, provider_id: &str) -> u64 {
    let (refreshes, catalogs) = {
        let runtime = runtime.lock();
        (
            runtime.refresh_generations.clone(),
            runtime.catalog_generations.clone(),
        )
    };
    bump(&catalogs, provider_id);
    bump(&refreshes, provider_id)
}

fn supersede_catalogs(runtime: &Mutex<ModelRuntime>, provider_id: &str) {
    let catalogs = runtime.lock().catalog_generations.clone();
    bump(&catalogs, provider_id);
}

impl ModelRuntime {
    fn publish_availability(&mut self, provider_id: &str, availability: ProviderAvailability) {
        if availability.stored {
            self.stored_providers.insert(provider_id.to_owned());
        } else {
            self.stored_providers.remove(provider_id);
        }
        self.provisional_availability.remove(provider_id);
        self.availability
            .insert(provider_id.to_owned(), availability);
    }

    fn generation_is_current(&self, provider_id: &str, generation: u64) -> bool {
        self.refresh_generations.lock().get(provider_id) == Some(&generation)
    }
}

async fn synchronize(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    operation: CredentialOperation,
    credential: Option<Credential>,
    signal: &CancellationToken,
) -> Result<(), CredentialOperationError> {
    let generation = next_generation(runtime, provider_id);
    let local = async {
        check_signal(Some(signal))?;
        let jobs = runtime.lock().extension_refresh_jobs(Some(&[provider_id]));
        for job in jobs {
            let outcome = race(signal, run_extension_refresh(job, false, Some(signal))).await?;
            let mut runtime = runtime.lock();
            if runtime.generation_is_current(provider_id, generation) {
                runtime.apply_extension_refresh(outcome);
            }
        }
        runtime.lock().rebuild_providers(true);
        run_pending_modifications_off_lock(runtime, signal).await?;
        let (provider, credentials, auth_context) = {
            let runtime = runtime.lock();
            if let Some(error) = runtime.composition_errors.get(provider_id) {
                return Err(AuthError::new(AuthErrorKind::Auth, error.clone()));
            }
            (
                runtime.providers.get(provider_id).cloned(),
                runtime.credentials.clone(),
                runtime.auth_context.clone(),
            )
        };
        let availability = match provider {
            Some(provider) => {
                if let Some(refresh) = provider.refresh_models.clone() {
                    race(
                        signal,
                        refresh(ProviderRefreshContext {
                            allow_network: false,
                            force: false,
                            signal: signal.clone(),
                        }),
                    )
                    .await?;
                }
                Some(
                    race(
                        signal,
                        probe_availability(
                            &credentials,
                            &*auth_context,
                            &provider,
                            AuthOperationOptions {
                                signal: Some(signal.clone()),
                            },
                        ),
                    )
                    .await?,
                )
            }
            None => None,
        };
        let mut runtime = runtime.lock();
        if !runtime.generation_is_current(provider_id, generation) {
            return Ok(());
        }
        match availability {
            Some(availability) => runtime.publish_availability(provider_id, availability),
            None => {
                runtime.availability.shift_remove(provider_id);
                runtime.provisional_availability.remove(provider_id);
            }
        }
        Ok(())
    };
    local.await.map_err(|cause| {
        CredentialOperationError::Synchronization(Box::new(CredentialSynchronizationError {
            provider_id: provider_id.to_owned(),
            operation,
            credential,
            cause,
        }))
    })
}

pub async fn login_shared(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    auth_type: AuthType,
    interaction: &dyn AuthInteraction,
    options: LoginOptions<'_>,
    signal: &CancellationToken,
) -> Result<Credential, CredentialOperationError> {
    let _guard = acquire(runtime, provider_id, signal).await?;
    let (auth, credentials) = {
        let runtime = runtime.lock();
        let provider = runtime.providers.get(provider_id).ok_or_else(|| {
            AuthError::new(
                AuthErrorKind::Auth,
                format!("Unknown provider: {provider_id}"),
            )
        })?;
        (provider.auth.clone(), runtime.credentials.clone())
    };
    let credential = race(signal, async {
        match auth_type {
            AuthType::ApiKey => {
                if let Some(auth) = &auth.api_key {
                    return auth
                        .login(interaction, signal)
                        .await
                        .map(Credential::ApiKey);
                }
            }
            AuthType::OAuth => {
                if let Some(auth) = &auth.oauth {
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
    supersede_catalogs(runtime, provider_id);
    let stored = credential.clone();
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mark_started = started.clone();
    let modify = credentials.modify(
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
                    return Err(aborted().into());
                }
            }
        }
    };
    modified.map_err(|error| {
        if signal.is_cancelled() && !started.load(std::sync::atomic::Ordering::SeqCst) {
            aborted()
        } else {
            AuthError::with_cause(
                AuthErrorKind::Auth,
                format!("Credential store modify failed for {provider_id}"),
                error,
            )
        }
    })?;
    synchronize(
        runtime,
        provider_id,
        CredentialOperation::Login,
        Some(credential.clone()),
        signal,
    )
    .await?;
    Ok(credential)
}

pub async fn list_credentials_shared(
    runtime: &Mutex<ModelRuntime>,
    options: AuthOperationOptions,
) -> AuthResultValue<Vec<pixy_ai::auth::types::CredentialInfo>> {
    let credentials = runtime.lock().credentials.clone();
    credentials.list(options).await
}

pub async fn logout_shared(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    signal: &CancellationToken,
) -> Result<(), CredentialOperationError> {
    let _guard = acquire(runtime, provider_id, signal).await?;
    let credentials = runtime.lock().credentials.clone();
    supersede_catalogs(runtime, provider_id);
    credentials
        .delete(
            provider_id,
            AuthOperationOptions {
                signal: Some(signal.clone()),
            },
        )
        .await?;
    synchronize(
        runtime,
        provider_id,
        CredentialOperation::Logout,
        None,
        signal,
    )
    .await
}

pub async fn set_runtime_api_key_shared(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    api_key: &str,
    signal: &CancellationToken,
) -> Result<(), CredentialOperationError> {
    let _guard = acquire(runtime, provider_id, signal).await?;
    runtime
        .lock()
        .credentials
        .set_runtime_api_key(provider_id, api_key.to_owned());
    synchronize(
        runtime,
        provider_id,
        CredentialOperation::SetRuntimeApiKey,
        Some(Credential::ApiKey(ApiKeyCredential {
            key: Some(api_key.to_owned()),
            env: None,
        })),
        signal,
    )
    .await
}

pub async fn remove_runtime_api_key_shared(
    runtime: &Mutex<ModelRuntime>,
    provider_id: &str,
    signal: &CancellationToken,
) -> Result<(), CredentialOperationError> {
    let _guard = acquire(runtime, provider_id, signal).await?;
    runtime
        .lock()
        .credentials
        .remove_runtime_api_key(provider_id);
    synchronize(
        runtime,
        provider_id,
        CredentialOperation::RemoveRuntimeApiKey,
        None,
        signal,
    )
    .await
}

#[derive(Clone, Default)]
pub struct SharedRefreshOptions {
    pub providers: Option<Vec<String>>,
    pub allow_network: bool,
    pub force: bool,
    pub signal: CancellationToken,
    pub catalog_base_url: Option<String>,
    pub catalog_fetcher: Option<Arc<dyn Fetcher>>,
}

pub struct SharedRefreshResult {
    pub aborted: bool,
    pub errors: Vec<(String, AuthError)>,
}

/// Refreshes the named providers (all when none are named) without holding the runtime lock across
/// provider code. A newer refresh of the same provider supersedes the older result.
pub async fn refresh_shared(
    runtime: &Mutex<ModelRuntime>,
    options: SharedRefreshOptions,
) -> SharedRefreshResult {
    refresh_shared_with_notification(runtime, options, |_| || {}).await
}

pub(crate) async fn refresh_shared_with_notification<Notify: FnOnce() + Send>(
    runtime: &Mutex<ModelRuntime>,
    options: SharedRefreshOptions,
    prepare_notification: impl Fn(&ModelRuntime) -> Notify + Send + Sync,
) -> SharedRefreshResult {
    let signal = &options.signal;
    let ids: Vec<String> = match &options.providers {
        Some(ids) => ids.clone(),
        None => runtime.lock().providers.keys().cloned().collect(),
    };
    let mine: Vec<(String, u64)> = ids
        .iter()
        .map(|id| (id.clone(), next_generation(runtime, id)))
        .collect();
    let shared = &options;
    let work = mine.into_iter().map(|(id, generation)| {
        let options = shared;
        let prepare_notification = &prepare_notification;
        async move {
            let outcome: AuthResultValue<()> = async {
                check_signal(Some(signal))?;
                let (provider, credentials, auth_context, network) = {
                    let runtime = runtime.lock();
                    (
                        runtime.providers.get(&id).cloned(),
                        runtime.credentials.clone(),
                        runtime.auth_context.clone(),
                        options.allow_network && runtime.allow_model_network,
                    )
                };
                let Some(provider) = provider else {
                    return Ok(());
                };
                let local = race(signal, read_local_catalog(runtime, &id, signal)).await?;
                let extension_jobs = runtime.lock().extension_refresh_jobs(Some(&[id.as_str()]));
                let mut extension_outcomes = Vec::new();
                for job in extension_jobs {
                    extension_outcomes.push(
                        race(signal, run_extension_refresh(job, network, Some(signal))).await?,
                    );
                }
                if let Some(refresh) = provider.refresh_models.clone() {
                    race(
                        signal,
                        refresh(ProviderRefreshContext {
                            allow_network: network,
                            force: options.force,
                            signal: signal.clone(),
                        }),
                    )
                    .await?;
                }
                let remote = if network {
                    let refresher = runtime.lock().catalog_refresher();
                    let outcome = refresher.run(catalog_options(options, &id)).await;
                    if let Some((_, error)) = outcome.errors.iter().find(|(scope, _)| match scope {
                        super::CatalogErrorScope::Global => true,
                        super::CatalogErrorScope::Provider(provider) => provider == &id,
                    }) {
                        return Err(error.clone());
                    }
                    if outcome.aborted {
                        return Err(aborted());
                    }
                    Some(outcome)
                } else {
                    None
                };
                let availability = race(
                    signal,
                    probe_availability(
                        &credentials,
                        &*auth_context,
                        &provider,
                        AuthOperationOptions {
                            signal: Some(signal.clone()),
                        },
                    ),
                )
                .await?;
                let notify = {
                    let mut runtime = runtime.lock();
                    if !runtime.generation_is_current(&id, generation) {
                        return Ok(());
                    }
                    let notify = prepare_notification(&runtime);
                    if let Some(local) = local {
                        runtime.apply_local_catalog(&id, local);
                    }
                    for outcome in extension_outcomes {
                        runtime.apply_extension_refresh(outcome);
                    }
                    if let Some(remote) = remote {
                        runtime.apply_catalog_refresh_deferred(remote);
                    }
                    runtime.rebuild_providers(true);
                    runtime.publish_availability(&id, availability);
                    notify
                };
                let modifications = run_pending_modifications_off_lock(runtime, signal).await;
                notify();
                modifications
            }
            .await;
            (id, outcome)
        }
    });
    let outcomes = join_all(work).await;
    let mut errors = Vec::new();
    for (id, outcome) in outcomes {
        if let Err(error) = outcome
            && !signal.is_cancelled()
        {
            errors.push((id, error));
        }
    }
    SharedRefreshResult {
        aborted: signal.is_cancelled(),
        errors,
    }
}

fn catalog_options(options: &SharedRefreshOptions, id: &str) -> CatalogRefreshOptions {
    CatalogRefreshOptions {
        force: options.force,
        signal: options.signal.clone(),
        catalog_base_url: options.catalog_base_url.clone(),
        fetcher: options.catalog_fetcher.clone(),
        provider_fetch: None,
        providers: Some(vec![id.to_owned()]),
    }
}
