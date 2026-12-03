use std::{sync::Arc, time::Duration};

use pixy_ai::auth::types::{AuthError, AuthErrorKind};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::auth_storage::{AuthStorage, AuthStorageContext};

fn api_key(key: &str) -> Credential {
    Credential::ApiKey(ApiKeyCredential {
        key: Some(key.to_owned()),
        env: None,
    })
}

fn storage_with(entries: Vec<(&str, Credential)>) -> Arc<dyn CredentialStore> {
    Arc::new(
        AuthStorage::in_memory(
            entries
                .into_iter()
                .map(|(provider, credential)| (provider.to_owned(), credential)),
            AuthStorageContext::empty(),
        )
        .expect("storage"),
    )
}

fn key_of(credential: Option<Credential>) -> Option<String> {
    match credential {
        Some(Credential::ApiKey(credential)) => credential.key,
        _ => None,
    }
}

fn options_with(signal: &CancellationToken) -> AuthOperationOptions {
    AuthOperationOptions {
        signal: Some(signal.clone()),
    }
}

#[tokio::test]
async fn runtime_overrides_mask_stored_credentials_without_persisting() {
    let storage = storage_with(vec![("anthropic", api_key("stored-key"))]);
    let credentials = RuntimeCredentials::new(storage.clone());

    credentials.set_runtime_api_key("anthropic", "runtime-key".into());
    let read = credentials
        .read("anthropic", Default::default())
        .await
        .expect("read");
    assert_eq!(key_of(read).as_deref(), Some("runtime-key"));
    let stored = storage
        .read("anthropic", Default::default())
        .await
        .expect("stored");
    assert_eq!(key_of(stored).as_deref(), Some("stored-key"));

    credentials.remove_runtime_api_key("anthropic");
    let read = credentials
        .read("anthropic", Default::default())
        .await
        .expect("read");
    assert_eq!(key_of(read).as_deref(), Some("stored-key"));
}

#[tokio::test]
async fn enumeration_merges_overrides_without_exposing_keys() {
    let expires = pixy_ai::utils::event_stream::now_ms() as f64 + 60_000.0;
    let oauth = Credential::OAuth(pixy_ai::auth::types::OAuthCredential {
        access: "access".into(),
        refresh: "refresh".into(),
        expires,
        extra: Default::default(),
    });
    let credentials = RuntimeCredentials::new(storage_with(vec![("anthropic", oauth)]));
    credentials.set_runtime_api_key("anthropic", "runtime-key".into());
    credentials.set_runtime_api_key("openai", "other-runtime-key".into());

    let listed = credentials.list(Default::default()).await.expect("list");

    let summary: Vec<(String, AuthType)> = listed
        .into_iter()
        .map(|info| (info.provider_id, info.auth_type))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("anthropic".to_owned(), AuthType::ApiKey),
            ("openai".to_owned(), AuthType::ApiKey)
        ]
    );
}

struct SignalRecorder {
    received: Arc<Mutex<Vec<Option<CancellationToken>>>>,
}

impl CredentialStore for SignalRecorder {
    fn read<'a>(
        &'a self,
        _provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.received.lock().push(options.signal);
        Box::pin(async { Ok(None) })
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        self.received.lock().push(options.signal);
        Box::pin(async { Ok(Vec::new()) })
    }

    fn modify<'a>(
        &'a self,
        _provider: &'a str,
        _update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.received.lock().push(options.signal);
        Box::pin(async { Ok(None) })
    }

    fn delete<'a>(
        &'a self,
        _provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        self.received.lock().push(options.signal);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn forwards_operation_signals_to_the_persistent_store() {
    let controller = CancellationToken::new();
    let received = Arc::new(Mutex::new(Vec::new()));
    let credentials = RuntimeCredentials::new(Arc::new(SignalRecorder {
        received: received.clone(),
    }));

    credentials
        .read("anthropic", options_with(&controller))
        .await
        .expect("read");
    credentials
        .list(options_with(&controller))
        .await
        .expect("list");
    credentials
        .modify(
            "anthropic",
            Box::new(|_| Box::pin(async { Ok(None) })),
            options_with(&controller),
        )
        .await
        .expect("modify");
    credentials
        .delete("anthropic", options_with(&controller))
        .await
        .expect("delete");

    controller.cancel();
    let received = received.lock();
    assert_eq!(received.len(), 4);
    assert!(
        received
            .iter()
            .all(|signal| signal.as_ref().is_some_and(CancellationToken::is_cancelled))
    );
}

struct CancelledDelete {
    inner: Arc<dyn CredentialStore>,
    deletes: Arc<Mutex<usize>>,
}

impl CredentialStore for CancelledDelete {
    fn read<'a>(
        &'a self,
        provider: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.inner.read(provider, options)
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        self.inner.list(options)
    }

    fn modify<'a>(
        &'a self,
        provider: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.inner.modify(provider, update, options)
    }

    fn delete<'a>(
        &'a self,
        _provider: &'a str,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        *self.deletes.lock() += 1;
        Box::pin(async { Err(AuthError::new(AuthErrorKind::Cancelled, "cancelled")) })
    }
}

#[tokio::test]
async fn keeps_a_runtime_override_when_persistent_deletion_is_cancelled() {
    let deletes = Arc::new(Mutex::new(0));
    let storage = Arc::new(CancelledDelete {
        inner: storage_with(vec![("anthropic", api_key("stored-key"))]),
        deletes: deletes.clone(),
    });
    let credentials = RuntimeCredentials::new(storage);
    credentials.set_runtime_api_key("anthropic", "runtime-key".into());

    let error = credentials
        .delete("anthropic", options_with(&CancellationToken::new()))
        .await
        .expect_err("cancelled");

    assert_eq!(error.kind, AuthErrorKind::Cancelled);
    assert_eq!(error.message, "cancelled");
    assert_eq!(*deletes.lock(), 1);
    let read = credentials
        .read("anthropic", Default::default())
        .await
        .expect("read");
    assert_eq!(key_of(read).as_deref(), Some("runtime-key"));
}

#[tokio::test]
async fn settled_waits_until_pending_modifications_are_written() {
    let storage = storage_with(vec![("anthropic", api_key("old"))]);
    let credentials = Arc::new(RuntimeCredentials::new(storage.clone()));
    let (respond, response) = oneshot::channel::<()>();
    let modification = {
        let credentials = credentials.clone();
        tokio::spawn(async move {
            credentials
                .modify(
                    "anthropic",
                    Box::new(move |_| {
                        Box::pin(async move {
                            let _ = response.await;
                            Ok(Some(api_key("rotated")))
                        })
                    }),
                    Default::default(),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;

    let settled = Arc::new(Mutex::new(false));
    let settling = {
        let credentials = credentials.clone();
        let settled = settled.clone();
        tokio::spawn(async move {
            credentials.settled().await;
            *settled.lock() = true;
        })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!*settled.lock());

    respond.send(()).expect("respond");
    settling.await.expect("settling");
    let stored = storage
        .read("anthropic", Default::default())
        .await
        .expect("stored");
    assert_eq!(key_of(stored).as_deref(), Some("rotated"));
    modification.await.expect("join").expect("modify");
}

#[tokio::test]
async fn settled_resolves_after_a_pending_modification_fails() {
    let credentials = Arc::new(RuntimeCredentials::new(storage_with(vec![])));
    let failed = {
        let credentials = credentials.clone();
        tokio::spawn(async move {
            credentials
                .modify(
                    "anthropic",
                    Box::new(|_| {
                        Box::pin(async {
                            Err(AuthError::new(AuthErrorKind::OAuth, "invalid_grant"))
                        })
                    }),
                    Default::default(),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;

    credentials.settled().await;

    let error = failed.await.expect("join").err().expect("failed");
    assert!(error.message.contains("invalid_grant"));
}

#[tokio::test]
async fn delete_clears_both_the_override_and_persisted_credential() {
    let credentials =
        RuntimeCredentials::new(storage_with(vec![("anthropic", api_key("stored-key"))]));
    credentials.set_runtime_api_key("anthropic", "runtime-key".into());

    credentials
        .delete("anthropic", Default::default())
        .await
        .expect("delete");

    assert!(
        credentials
            .read("anthropic", Default::default())
            .await
            .expect("read")
            .is_none()
    );
    assert!(
        credentials
            .list(Default::default())
            .await
            .expect("list")
            .is_empty()
    );
}
