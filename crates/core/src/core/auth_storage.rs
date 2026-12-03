mod backend;
mod data;
pub(super) mod file_lock;

#[cfg(test)]
#[path = "../../tests/internal/auth_storage.rs"]
mod tests;

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use futures::future::{FutureExt, Shared};
use parking_lot::Mutex;
use pixy_ai::auth::{
    context::EmptyAuthContext,
    types::{
        AuthContext, AuthError, AuthErrorKind, AuthFuture, AuthOperationOptions, AuthResultValue,
        Credential, CredentialInfo, CredentialStore, CredentialUpdate,
    },
};

use crate::utils::{
    abort::{check_signal, race_with_abort_signal},
    paths::{FileRevision, get_file_revision, normalize_path},
};

use super::resolve_config_value::{ConfigValues, is_command_config_value};
use super::session_environment::SessionEnvironment;
pub use backend::{
    AuthStorageBackend, FileAuthStorageBackend, InMemoryAuthStorageBackend, LockInput, LockResult,
};
use data::AuthStorageData;

type Reload = Shared<AuthFuture<'static, Arc<AuthStorageData>>>;

#[derive(Default)]
struct ReadState {
    data: Arc<AuthStorageData>,
    revision: Option<FileRevision>,
    reload: Weak<Reload>,
}

struct SharedFile {
    path: PathBuf,
    state: Arc<Mutex<ReadState>>,
}

#[derive(Clone)]
pub struct AuthStorageContext {
    config: Arc<ConfigValues>,
    shared_file: Arc<Mutex<Option<SharedFile>>>,
    home_dir: Option<PathBuf>,
    working_dir: Option<PathBuf>,
}

impl AuthStorageContext {
    pub fn new(context: Arc<dyn AuthContext>) -> Self {
        Self {
            config: Arc::new(ConfigValues::new(context)),
            shared_file: Arc::new(Mutex::new(None)),
            home_dir: None,
            working_dir: None,
        }
    }

    pub fn with_environment(mut self, environment: SessionEnvironment) -> Self {
        self.config =
            Arc::new(ConfigValues::new(self.config.context()).with_environment(environment));
        self
    }

    pub fn empty() -> Self {
        Self::new(Arc::new(EmptyAuthContext))
    }

    pub fn with_paths(mut self, home_dir: Option<PathBuf>, working_dir: Option<PathBuf>) -> Self {
        self.home_dir = home_dir;
        self.working_dir = working_dir;
        self
    }

    fn normalize(&self, path: &Path) -> io::Result<PathBuf> {
        normalize_path(path, self.home_dir.as_deref(), self.working_dir.as_deref())
    }

    fn read_state(&self, path: &Path) -> Arc<Mutex<ReadState>> {
        let mut cache = self.shared_file.lock();
        let shared = cache.get_or_insert_with(|| SharedFile {
            path: path.to_owned(),
            state: Arc::default(),
        });
        if path == shared.path {
            shared.state.clone()
        } else {
            Arc::default()
        }
    }

    async fn resolve_credential(
        &self,
        credential: Option<Credential>,
        read_only: bool,
    ) -> Option<Credential> {
        let Some(Credential::ApiKey(mut credential)) = credential else {
            return credential;
        };
        if let Some(key) = credential.key.as_deref()
            && (!read_only || (!key.is_empty() && !is_command_config_value(key)))
        {
            credential.key = self
                .config
                .resolve(key, credential.env.as_ref(), self.working_dir.as_deref())
                .await;
        }
        Some(Credential::ApiKey(credential))
    }
}

/// Credential storage backed by a JSON file or an injected storage backend.
pub struct AuthStorage<B = FileAuthStorageBackend> {
    backend: Arc<B>,
    auth_path: Option<PathBuf>,
    context: AuthStorageContext,
    state: Arc<Mutex<ReadState>>,
}

impl AuthStorage<FileAuthStorageBackend> {
    pub fn create(
        agent_dir: impl AsRef<Path>,
        context: AuthStorageContext,
    ) -> AuthResultValue<Self> {
        let path = context.normalize(agent_dir.as_ref())?.join("auth.json");
        Ok(Self::from_file_backend(
            FileAuthStorageBackend { auth_path: path },
            context,
        ))
    }

    pub fn from_path(
        auth_path: impl AsRef<Path>,
        context: AuthStorageContext,
    ) -> AuthResultValue<Self> {
        let backend = FileAuthStorageBackend::new(auth_path, &context)?;
        Ok(Self::from_file_backend(backend, context))
    }

    fn from_file_backend(backend: FileAuthStorageBackend, context: AuthStorageContext) -> Self {
        let path = backend.auth_path.clone();
        let state = context.read_state(&path);
        let storage = Self {
            backend: Arc::new(backend),
            auth_path: Some(path.clone()),
            context,
            state,
        };
        let revision = get_file_revision(&path);
        if revision.is_none() || revision != storage.state.lock().revision {
            storage.reload();
        }
        storage
    }
}

impl AuthStorage<InMemoryAuthStorageBackend> {
    pub fn in_memory(
        entries: impl IntoIterator<Item = (String, Credential)>,
        context: AuthStorageContext,
    ) -> AuthResultValue<Self> {
        let entries = entries
            .into_iter()
            .map(|(id, credential)| Ok((id, data::encode(&credential)?)))
            .collect::<AuthResultValue<AuthStorageData>>()?;
        let backend = InMemoryAuthStorageBackend::default();
        backend.with_lock(|_| {
            Ok(LockResult {
                result: (),
                next: Some(data::stringify(&entries)?),
            })
        })?;
        Ok(Self::from_storage(backend, context))
    }
}

impl<B: AuthStorageBackend> AuthStorage<B> {
    pub fn from_storage(backend: B, context: AuthStorageContext) -> Self {
        let storage = Self {
            backend: Arc::new(backend),
            auth_path: None,
            context,
            state: Arc::default(),
        };
        storage.reload();
        storage
    }

    /// Reload credentials from storage, keeping the last valid snapshot if the reload fails.
    pub fn reload(&self) {
        let snapshot = self.backend.with_lock(|input| {
            Ok(LockResult {
                result: (data::parse(input.content.as_deref())?, input.revision),
                next: None,
            })
        });
        if let Ok((data, revision)) = snapshot {
            self.update_snapshot(data, revision);
        }
    }

    fn update_snapshot(&self, data: AuthStorageData, revision: Option<FileRevision>) {
        let mut state = self.state.lock();
        state.data = Arc::new(data);
        state.revision = revision;
    }

    async fn reload_async(
        backend: Arc<B>,
        state: Arc<Mutex<ReadState>>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<Arc<AuthStorageData>> {
        let (data, revision) = backend
            .with_lock_async(options, |input| async move {
                let data = Arc::new(data::parse(input.content.as_deref())?);
                Ok(LockResult {
                    result: (data, input.revision),
                    next: None,
                })
            })
            .await?;
        {
            let mut state = state.lock();
            state.revision = revision;
            state.data = data.clone();
        }
        Ok(data)
    }

    async fn latest(&self, options: AuthOperationOptions) -> AuthResultValue<Arc<AuthStorageData>> {
        check_signal(options.signal.as_ref())?;
        let has_signal = options.signal.is_some();
        let result = if let Some(path) = &self.auth_path {
            let revision = get_file_revision(path);
            let reload = {
                let mut state = self.state.lock();
                if revision.is_some() && revision == state.revision {
                    return Ok(state.data.clone());
                }
                state.reload.upgrade().unwrap_or_else(|| {
                    let operation: AuthFuture<'static, _> = Box::pin(Self::reload_async(
                        self.backend.clone(),
                        self.state.clone(),
                        AuthOperationOptions::default(),
                    ));
                    let reload = Arc::new(operation.shared());
                    state.reload = Arc::downgrade(&reload);
                    reload
                })
            };
            let result =
                race_with_abort_signal(reload.as_ref().clone(), options.signal.as_ref()).await;
            drop(reload);
            result
        } else {
            Self::reload_async(self.backend.clone(), self.state.clone(), options).await
        };
        match result {
            Err(_) if !has_signal => Ok(self.state.lock().data.clone()),
            result => result,
        }
    }
}

impl<B: AuthStorageBackend> CredentialStore for AuthStorage<B> {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            let signal = options.signal.clone();
            let current = self.latest(options).await?;
            check_signal(signal.as_ref())?;
            Ok(self
                .context
                .resolve_credential(data::credential(&current, provider)?, false)
                .await)
        })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        Box::pin(async move {
            let signal = options.signal.clone();
            let current = self.latest(options).await?;
            check_signal(signal.as_ref())?;
            data::list(&current)
        })
    }

    fn modify<'a>(
        &'a self,
        provider: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            let provider = provider.to_owned();
            let (current, entries, written, revision) = self
                .backend
                .with_lock_async(options, move |input| async move {
                    let mut entries = data::parse(input.content.as_deref())?;
                    let current = data::credential(&entries, &provider)?;
                    let Some(next) = update(current.clone()).await? else {
                        return Ok(LockResult {
                            result: (current, entries, false, input.revision),
                            next: None,
                        });
                    };
                    entries.insert(provider, data::encode(&next)?);
                    let json = data::stringify(&entries)?;
                    Ok(LockResult {
                        result: (Some(next), entries, true, None),
                        next: Some(json),
                    })
                })
                .await?;
            self.update_snapshot(entries, revision);
            if written
                && let Some(Credential::ApiKey(key)) = &current
                && let Some(config) = &key.key
            {
                self.context.config.clear(config).await;
            }
            Ok(current)
        })
    }

    fn delete<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            let provider = provider.to_owned();
            let entries = self
                .backend
                .with_lock_async(options, move |input| async move {
                    let mut entries = data::parse(input.content.as_deref())?;
                    entries.shift_remove(&provider);
                    let json = data::stringify(&entries)?;
                    Ok(LockResult {
                        result: entries,
                        next: Some(json),
                    })
                })
                .await?;
            self.update_snapshot(entries, None);
            Ok(())
        })
    }
}

pub struct ReadOnlyAuthStorage {
    auth_path: PathBuf,
    context: AuthStorageContext,
    data: Mutex<Option<Arc<AuthStorageData>>>,
}

impl ReadOnlyAuthStorage {
    pub fn new(agent_dir: impl AsRef<Path>, context: AuthStorageContext) -> AuthResultValue<Self> {
        let path = context.normalize(agent_dir.as_ref())?.join("auth.json");
        Ok(Self {
            auth_path: path,
            context,
            data: Mutex::new(None),
        })
    }

    pub fn from_path(
        auth_path: impl AsRef<Path>,
        context: AuthStorageContext,
    ) -> AuthResultValue<Self> {
        Ok(Self {
            auth_path: context.normalize(auth_path.as_ref())?,
            context,
            data: Mutex::new(None),
        })
    }

    fn load(&self) -> AuthResultValue<Arc<AuthStorageData>> {
        let mut snapshot = self.data.lock();
        if let Some(data) = &*snapshot {
            return Ok(data.clone());
        }
        let content = backend::read_content(&self.auth_path).map_err(|error| {
            AuthError::with_cause(AuthErrorKind::Io, "Failed to read auth.json", error)
        })?;
        let data = Arc::new(data::parse_read_only(content.as_deref())?);
        *snapshot = Some(data.clone());
        Ok(data)
    }
}

impl CredentialStore for ReadOnlyAuthStorage {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            let data = self.load()?;
            check_signal(options.signal.as_ref())?;
            Ok(self
                .context
                .resolve_credential(data::credential(&data, provider)?, true)
                .await)
        })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            let data = self.load()?;
            let entries = data::list(&data)?;
            check_signal(options.signal.as_ref())?;
            Ok(entries)
        })
    }

    fn modify<'a>(
        &'a self,
        _provider: &'a str,
        _update: CredentialUpdate,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async { Err(read_only_error()) })
    }

    fn delete<'a>(
        &'a self,
        _provider: &'a str,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async { Err(read_only_error()) })
    }
}

fn read_only_error() -> AuthError {
    AuthError::new(
        AuthErrorKind::Io,
        "Read-only credential storage cannot modify auth.json",
    )
}

/// Read a stored credential without instantiating a store or resolving its key.
pub fn read_stored_credential(
    provider: &str,
    auth_path: impl AsRef<Path>,
    context: &AuthStorageContext,
) -> Option<Credential> {
    let path = context.normalize(auth_path.as_ref()).ok()?;
    let content = backend::read_content(&path).ok()?;
    let data = data::parse(content.as_deref()).ok()?;
    data::credential(&data, provider).ok().flatten()
}
