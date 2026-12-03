use std::sync::Arc;

use futures::future::join_all;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_ai::auth::types::{
    ApiKeyCredential, AuthFuture, AuthOperationOptions, AuthType, Credential, CredentialInfo,
    CredentialStore, CredentialUpdate,
};
use tokio::sync::watch;

use crate::utils::abort::check_signal;

/// Async credential store overlay for non-persistent runtime API keys.
pub(super) struct RuntimeCredentials {
    store: Arc<dyn CredentialStore>,
    overrides: Mutex<IndexMap<String, String>>,
    modifications: Mutex<Vec<watch::Receiver<()>>>,
}

impl RuntimeCredentials {
    pub fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self {
            store,
            overrides: Mutex::default(),
            modifications: Mutex::default(),
        }
    }

    pub fn set_runtime_api_key(&self, provider: &str, api_key: String) {
        self.overrides.lock().insert(provider.to_owned(), api_key);
    }

    pub fn remove_runtime_api_key(&self, provider: &str) {
        self.overrides.lock().shift_remove(provider);
    }

    pub fn has_runtime_api_key(&self, provider: &str) -> bool {
        self.overrides.lock().contains_key(provider)
    }

    pub fn read_persistent<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.store.read(provider, options)
    }

    pub async fn settled(&self) {
        let pending = self.modifications.lock().clone();
        join_all(pending.into_iter().map(|mut receiver| async move {
            let _ = receiver.changed().await;
        }))
        .await;
    }
}

impl CredentialStore for RuntimeCredentials {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            let key = self
                .overrides
                .lock()
                .get(provider)
                .filter(|key| !key.is_empty())
                .cloned();
            if let Some(key) = key {
                return Ok(Some(Credential::ApiKey(ApiKeyCredential {
                    key: Some(key),
                    env: None,
                })));
            }
            self.store.read(provider, options).await
        })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        Box::pin(async move {
            let signal = options.signal.clone();
            let stored = self.store.list(options).await?;
            check_signal(signal.as_ref())?;
            let mut entries: IndexMap<_, _> = stored
                .into_iter()
                .map(|info| (info.provider_id.clone(), info))
                .collect();
            for provider in self.overrides.lock().keys() {
                entries.insert(
                    provider.clone(),
                    CredentialInfo {
                        provider_id: provider.clone(),
                        auth_type: AuthType::ApiKey,
                    },
                );
            }
            Ok(entries.into_values().collect())
        })
    }

    fn modify<'a>(
        &'a self,
        provider: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            let (finished, pending) = watch::channel(());
            {
                let mut modifications = self.modifications.lock();
                modifications.retain(|receiver| receiver.has_changed().is_ok());
                modifications.push(pending);
            }
            let result = self.store.modify(provider, update, options).await;
            drop(finished);
            result
        })
    }

    fn delete<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            check_signal(options.signal.as_ref())?;
            self.store.delete(provider, options).await?;
            self.remove_runtime_api_key(provider);
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "../../tests/internal/runtime_credentials.rs"]
mod tests;
