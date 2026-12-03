use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use futures::future::{FutureExt, Shared};
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::auth::types::{AuthError, AuthFuture, AuthOperationOptions, AuthResultValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::utils::{
    abort::{check_signal, race_with_abort_signal},
    paths::{FileRevision, get_file_revision, normalize_path},
    text::strip_bom,
};

use super::auth_storage::{
    AuthStorageBackend, AuthStorageContext, FileAuthStorageBackend, LockResult,
};
use super::session_environment::SessionEnvironment;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsStoreEntry {
    pub models: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

type StoredModels = IndexMap<String, ModelsStoreEntry>;
type Reload = Shared<AuthFuture<'static, Arc<StoredModels>>>;

pub trait ModelsStore: Send + Sync {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<ModelsStoreEntry>>;
    fn write<'a>(
        &'a self,
        provider: &'a str,
        entry: ModelsStoreEntry,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()>;
    fn delete<'a>(&'a self, provider: &'a str, options: AuthOperationOptions)
    -> AuthFuture<'a, ()>;
}

#[derive(Default)]
pub struct InMemoryCodingAgentModelsStore(Mutex<StoredModels>);

impl ModelsStore for InMemoryCodingAgentModelsStore {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<ModelsStoreEntry>> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            Ok(self.0.lock().get(provider).cloned())
        })
    }

    fn write<'a>(
        &'a self,
        provider: &'a str,
        entry: ModelsStoreEntry,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            self.0.lock().insert(provider.to_owned(), entry);
            Ok(())
        })
    }

    fn delete<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            self.0.lock().shift_remove(provider);
            Ok(())
        })
    }
}

#[derive(Default)]
struct ReadState {
    data: Arc<StoredModels>,
    revision: Option<FileRevision>,
    reload: Weak<Reload>,
}

struct SharedFile {
    path: PathBuf,
    state: Arc<Mutex<ReadState>>,
}

#[derive(Default, Clone)]
pub struct ModelsStoreContext(Arc<Mutex<Option<SharedFile>>>);

impl ModelsStoreContext {
    fn state(&self, path: &Path) -> Arc<Mutex<ReadState>> {
        let mut slot = self.0.lock();
        let shared = slot.get_or_insert_with(|| SharedFile {
            path: path.to_owned(),
            state: Arc::default(),
        });
        if path == shared.path {
            shared.state.clone()
        } else {
            Arc::default()
        }
    }
}

/// Locked JSON-backed storage for dynamically refreshed provider catalogs.
pub struct FileModelsStore<B = FileAuthStorageBackend> {
    path: PathBuf,
    backend: Arc<B>,
    state: Arc<Mutex<ReadState>>,
}

impl FileModelsStore {
    pub fn new(
        path: &Path,
        env: &SessionEnvironment,
        context: &ModelsStoreContext,
    ) -> AuthResultValue<Self> {
        let path = normalize_path(path, Some(env.home_dir()), Some(env.cwd()))?;
        let backend = FileAuthStorageBackend::new(&path, &AuthStorageContext::empty())?;
        Ok(Self::from_backend(path, context, Arc::new(backend)))
    }
}

impl<B: AuthStorageBackend> FileModelsStore<B> {
    fn from_backend(path: PathBuf, context: &ModelsStoreContext, backend: Arc<B>) -> Self {
        Self {
            state: context.state(&path),
            path,
            backend,
        }
    }

    async fn latest(&self, options: AuthOperationOptions) -> AuthResultValue<Arc<StoredModels>> {
        check_signal(options.signal.as_ref())?;
        let revision = get_file_revision(&self.path);
        let reload = {
            let mut state = self.state.lock();
            if revision.is_some() && revision == state.revision {
                return Ok(state.data.clone());
            }
            state.reload.upgrade().unwrap_or_else(|| {
                let backend = self.backend.clone();
                let state_ref = self.state.clone();
                let operation: AuthFuture<'static, _> = Box::pin(async move {
                    backend
                        .with_lock_async(AuthOperationOptions::default(), move |input| async move {
                            let data = Arc::new(parse(input.content.as_deref())?);
                            let mut state = state_ref.lock();
                            state.revision = input.revision;
                            state.data = data.clone();
                            Ok(LockResult {
                                result: data,
                                next: None,
                            })
                        })
                        .await
                });
                let reload = Arc::new(operation.shared());
                state.reload = Arc::downgrade(&reload);
                reload
            })
        };
        let data = race_with_abort_signal(reload.as_ref().clone(), options.signal.as_ref()).await?;
        drop(reload);
        check_signal(options.signal.as_ref())?;
        Ok(data)
    }

    async fn update(
        &self,
        provider: &str,
        entry: Option<ModelsStoreEntry>,
        options: AuthOperationOptions,
    ) -> AuthResultValue<()> {
        let provider = provider.to_owned();
        self.backend
            .with_lock_async(options, move |input| async move {
                let mut data = parse(input.content.as_deref())?;
                if let Some(entry) = entry {
                    data.insert(provider, entry);
                } else {
                    data.shift_remove(&provider);
                }
                let next = serde_json::to_string_pretty(&data).map_err(io::Error::other)?;
                Ok(LockResult {
                    result: (),
                    next: Some(next),
                })
            })
            .await
    }
}

impl<B: AuthStorageBackend> ModelsStore for FileModelsStore<B> {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<ModelsStoreEntry>> {
        Box::pin(async move { Ok(self.latest(options).await?.get(provider).cloned()) })
    }

    fn write<'a>(
        &'a self,
        provider: &'a str,
        entry: ModelsStoreEntry,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(self.update(provider, Some(entry), options))
    }

    fn delete<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(self.update(provider, None, options))
    }
}

fn parse(content: Option<&str>) -> AuthResultValue<StoredModels> {
    content.filter(|text| !text.is_empty()).map_or_else(
        || Ok(StoredModels::new()),
        |text| {
            serde_json::from_str(strip_bom(text))
                .map_err(|error| AuthError::from(io::Error::other(error)))
        },
    )
}

#[cfg(test)]
#[path = "../../tests/internal/models_store.rs"]
mod tests;
