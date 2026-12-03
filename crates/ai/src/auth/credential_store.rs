use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use indexmap::IndexMap;
use tokio::sync::Mutex as AsyncMutex;

use super::types::{
    AuthError, AuthErrorKind, AuthFuture, AuthOperationOptions, AuthResultValue, Credential,
    CredentialInfo, CredentialStore, CredentialUpdate,
};

#[derive(Clone, Default)]
pub struct InMemoryCredentialStore {
    values: Arc<Mutex<IndexMap<String, Credential>>>,
    locks: Arc<Mutex<HashMap<String, Weak<AsyncMutex<()>>>>>,
}

impl InMemoryCredentialStore {
    pub fn new(values: IndexMap<String, Credential>) -> Self {
        Self {
            values: Arc::new(Mutex::new(values)),
            ..Self::default()
        }
    }

    fn values(&self) -> MutexGuard<'_, IndexMap<String, Credential>> {
        self.values.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_for(&self, provider_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lock) = locks.get(provider_id).and_then(Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(provider_id.into(), Arc::downgrade(&lock));
        lock
    }

    async fn enqueue<T, F, Fut>(
        &self,
        provider_id: &str,
        options: AuthOperationOptions,
        task: F,
    ) -> AuthResultValue<T>
    where
        T: Send + 'static,
        F: FnOnce(Self, String, AuthOperationOptions) -> Fut + Send + 'static,
        Fut: Future<Output = AuthResultValue<T>> + Send,
    {
        let store = self.clone();
        let id = provider_id.to_owned();
        let lock = self.lock_for(provider_id);
        let signal = options.signal.clone();
        let guard = match &signal {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => return Err(AuthError::cancelled()),
                guard = lock.lock_owned() => guard,
            },
            None => lock.lock_owned().await,
        };
        let work = tokio::spawn(async move {
            let _guard = guard;
            options.check()?;
            task(store, id, options).await
        });
        let result = match signal {
            Some(signal) => tokio::select! {
                biased;
                () = signal.cancelled() => return Err(AuthError::cancelled()),
                result = work => result,
            },
            None => work.await,
        };
        result.map_err(|error| {
            AuthError::with_cause(AuthErrorKind::Auth, "Credential operation failed", error)
        })?
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            options.check()?;
            Ok(self.values().get(provider_id).cloned())
        })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        Box::pin(async move {
            options.check()?;
            Ok(self
                .values()
                .iter()
                .map(|(provider_id, credential)| CredentialInfo {
                    provider_id: provider_id.clone(),
                    auth_type: credential.auth_type(),
                })
                .collect())
        })
    }

    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(self.enqueue(
            provider_id,
            options,
            move |store: Self, id: String, options: AuthOperationOptions| async move {
                let current = store.values().get(&id).cloned();
                let next = update(current.clone()).await?;
                options.check()?;
                if let Some(next) = next {
                    store.values().insert(id, next.clone());
                    return Ok(Some(next));
                }
                Ok(current)
            },
        ))
    }

    fn delete<'a>(
        &'a self,
        provider_id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(self.enqueue(
            provider_id,
            options,
            |store: Self, id: String, _| async move {
                store.values().shift_remove(&id);
                Ok(())
            },
        ))
    }
}
