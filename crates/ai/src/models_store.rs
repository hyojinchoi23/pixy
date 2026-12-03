use std::sync::{Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::types::{AuthFuture, AuthOperationOptions};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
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

pub trait ModelsStore: Send + Sync {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<ModelsStoreEntry>>;
    fn write<'a>(
        &'a self,
        provider_id: &'a str,
        entry: ModelsStoreEntry,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()>;
    fn delete<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()>;
}

#[derive(Default)]
pub struct InMemoryModelsStore {
    entries: Mutex<IndexMap<String, ModelsStoreEntry>>,
}

impl InMemoryModelsStore {
    fn entries(&self) -> MutexGuard<'_, IndexMap<String, ModelsStoreEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ModelsStore for InMemoryModelsStore {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<ModelsStoreEntry>> {
        Box::pin(async move {
            options.check()?;
            Ok(self.entries().get(provider_id).cloned())
        })
    }

    fn write<'a>(
        &'a self,
        provider_id: &'a str,
        entry: ModelsStoreEntry,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            options.check()?;
            self.entries().insert(provider_id.into(), entry);
            Ok(())
        })
    }

    fn delete<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            options.check()?;
            self.entries().shift_remove(provider_id);
            Ok(())
        })
    }
}
