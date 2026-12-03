use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_ai::auth::types::{
    ApiKeyAuth, ApiKeyCredential, AuthCheck, AuthContext, AuthError, AuthErrorKind, AuthEvent,
    AuthFuture, AuthInteraction, AuthOperationOptions, AuthPrompt, AuthResult, AuthType,
    Credential, CredentialInfo, CredentialStore, CredentialUpdate, LoginOptions, ModelAuth,
    ProviderAuth,
};
use pixy_core::core::{
    model_runtime::{
        CreateModelRuntimeOptions, CredentialOperation, CredentialOperationError, ModelRuntime,
        ModelsPath, SharedRefreshOptions, login_shared, logout_shared, refresh_shared,
        remove_runtime_api_key_shared, set_runtime_api_key_shared,
    },
    provider_composer::{ModelProvider, ProviderRefreshContext, ProviderRefreshModels},
};
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::support::{environment, model, model_value, storage};

type Hook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
type CheckHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

struct Key {
    id: String,
    login: Option<Hook>,
    before_check: Option<CheckHook>,
}

impl ApiKeyAuth for Key {
    fn name(&self) -> &str {
        "API key"
    }

    fn login<'a>(
        &'a self,
        _interaction: &'a dyn AuthInteraction,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            if let Some(login) = &self.login {
                login().await;
            }
            Ok(ApiKeyCredential {
                key: Some(format!("{}-key", self.id)),
                env: None,
            })
        })
    }

    fn check<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthCheck>> {
        Box::pin(async move {
            if let Some(before) = &self.before_check {
                before().await;
            }
            Ok(credential.map(|_| AuthCheck {
                source: Some("stored".into()),
                auth_type: AuthType::ApiKey,
            }))
        })
    }

    fn resolve<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        _signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            Ok(credential
                .and_then(|credential| credential.key.clone())
                .map(|key| AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(key),
                        ..Default::default()
                    },
                    env: None,
                    source: Some("stored".into()),
                }))
        })
    }
}

#[derive(Default)]
struct Options {
    login: Option<Hook>,
    before_check: Option<CheckHook>,
    refresh: Option<Arc<ProviderRefreshModels>>,
}

fn provider(id: &str, options: Options) -> ModelProvider {
    let mut provider = ModelProvider::new(
        id,
        id,
        ProviderAuth {
            api_key: Some(Arc::new(Key {
                id: id.to_owned(),
                login: options.login,
                before_check: options.before_check,
            })),
            oauth: None,
        },
    );
    provider.models = vec![Arc::new(model(model_value(id, "dynamic")))];
    if let Some(refresh) = options.refresh {
        provider = provider.with_refresh_models(refresh);
    }
    provider
}

struct Secret;

impl AuthInteraction for Secret {
    fn prompt(&self, _prompt: AuthPrompt, _signal: CancellationToken) -> AuthFuture<'_, String> {
        Box::pin(async { Ok("unused".to_owned()) })
    }

    fn notify(&self, _event: AuthEvent) {}
}

type Shared = Arc<Mutex<ModelRuntime>>;

async fn runtime_with(
    providers: Vec<ModelProvider>,
    credentials: Arc<dyn CredentialStore>,
) -> (Shared, TempDir) {
    let dir = TempDir::new().unwrap();
    let mut runtime = ModelRuntime::create(
        &environment(dir.path(), []),
        CreateModelRuntimeOptions {
            credentials: Some(credentials),
            models_path: ModelsPath::Disabled,
            builtin_models: Some(Vec::new()),
            allow_model_network: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ids: Vec<String> = providers
        .iter()
        .map(|provider| provider.id.clone())
        .collect();
    for provider in providers {
        runtime.register_native_provider(provider).unwrap();
    }
    let runtime = Arc::new(Mutex::new(runtime));
    let result = refresh_shared(
        &runtime,
        SharedRefreshOptions {
            providers: Some(ids),
            ..Default::default()
        },
    )
    .await;
    assert!(result.errors.is_empty());
    (runtime, dir)
}

async fn login(
    runtime: &Shared,
    id: &str,
    signal: &CancellationToken,
) -> Result<Credential, CredentialOperationError> {
    login_shared(
        runtime,
        id,
        AuthType::ApiKey,
        &Secret,
        LoginOptions::default(),
        signal,
    )
    .await
}

async fn timed<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .expect("operation finished without a deadlock")
}

async fn pause(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

fn key_of(credential: &Option<Credential>) -> Option<String> {
    match credential {
        Some(Credential::ApiKey(credential)) => credential.key.clone(),
        _ => None,
    }
}

async fn stored(credentials: &Arc<dyn CredentialStore>, id: &str) -> Option<Credential> {
    credentials
        .read(id, AuthOperationOptions::default())
        .await
        .unwrap()
}

fn never() -> BoxFuture<'static, ()> {
    Box::pin(futures::future::pending())
}

#[tokio::test]
async fn publishes_locally_consistent_availability_before_login_and_logout_resolve() {
    timed(async {
        let credentials = storage([]);
        let (runtime, _dir) = runtime_with(
            vec![provider("dynamic", Options::default())],
            credentials.clone(),
        )
        .await;
        let token = CancellationToken::new();

        login(&runtime, "dynamic", &token).await.unwrap();
        assert!(runtime.lock().has_configured_auth("dynamic"));
        assert!(
            runtime
                .lock()
                .get_available_snapshot()
                .iter()
                .any(|entry| entry.id == "dynamic")
        );
        assert_eq!(
            key_of(&stored(&credentials, "dynamic").await).as_deref(),
            Some("dynamic-key")
        );

        logout_shared(&runtime, "dynamic", &token).await.unwrap();
        assert!(!runtime.lock().has_configured_auth("dynamic"));
        assert!(
            !runtime
                .lock()
                .get_available_snapshot()
                .iter()
                .any(|entry| entry.provider == "dynamic")
        );
        assert!(stored(&credentials, "dynamic").await.is_none());
    })
    .await;
}

#[tokio::test]
async fn orders_same_provider_credential_operations_through_local_synchronization() {
    timed(async {
        let started = Arc::new(Notify::new());
        let blocked = Arc::new(Notify::new());
        let (signal_started, wait_blocked) = (started.clone(), blocked.clone());
        let credentials = storage([]);
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "ordered",
                Options {
                    login: Some(Arc::new(move || {
                        let (started, blocked) = (signal_started.clone(), wait_blocked.clone());
                        Box::pin(async move {
                            started.notify_one();
                            blocked.notified().await;
                        })
                    })),
                    ..Default::default()
                },
            )],
            credentials.clone(),
        )
        .await;
        let token = CancellationToken::new();

        let mut first = Box::pin(login(&runtime, "ordered", &token));
        tokio::select! {
            _ = &mut first => panic!("login must wait for its callback"),
            () = started.notified() => {}
        }
        let mut second = Box::pin(logout_shared(&runtime, "ordered", &token));
        tokio::select! {
            _ = &mut second => panic!("logout must wait for the login"),
            () = pause(20) => {}
        }
        assert!(stored(&credentials, "ordered").await.is_none());

        blocked.notify_one();
        let (login_result, logout_result) = tokio::join!(first, second);
        login_result.unwrap();
        logout_result.unwrap();
        assert!(stored(&credentials, "ordered").await.is_none());
        assert!(!runtime.lock().has_configured_auth("ordered"));
    })
    .await;
}

#[tokio::test]
async fn allows_different_providers_to_run_credential_flows_concurrently() {
    timed(async {
        let started = Arc::new(Semaphore::new(0));
        let blocked = Arc::new(Semaphore::new(0));
        let hook = |started: Arc<Semaphore>, blocked: Arc<Semaphore>| -> Hook {
            Arc::new(move || {
                let (started, blocked) = (started.clone(), blocked.clone());
                Box::pin(async move {
                    started.add_permits(1);
                    blocked.acquire().await.unwrap().forget();
                })
            })
        };
        let (runtime, _dir) = runtime_with(
            vec![
                provider(
                    "one",
                    Options {
                        login: Some(hook(started.clone(), blocked.clone())),
                        ..Default::default()
                    },
                ),
                provider(
                    "two",
                    Options {
                        login: Some(hook(started.clone(), blocked.clone())),
                        ..Default::default()
                    },
                ),
            ],
            storage([]),
        )
        .await;
        let token = CancellationToken::new();

        let one = login(&runtime, "one", &token);
        let two = login(&runtime, "two", &token);
        let driver = async {
            started.acquire_many(2).await.unwrap().forget();
            blocked.add_permits(2);
        };
        let (one, two, ()) = tokio::join!(one, two, driver);
        one.unwrap();
        two.unwrap();
    })
    .await;
}

#[tokio::test]
async fn does_not_wait_for_unrelated_provider_availability_during_local_synchronization() {
    timed(async {
        let stall = Arc::new(AtomicBool::new(false));
        let flag = stall.clone();
        let (runtime, _dir) = runtime_with(
            vec![
                provider("target", Options::default()),
                provider(
                    "unrelated",
                    Options {
                        before_check: Some(Arc::new(move || {
                            if flag.load(Ordering::SeqCst) {
                                never()
                            } else {
                                Box::pin(async {})
                            }
                        })),
                        ..Default::default()
                    },
                ),
            ],
            storage([]),
        )
        .await;
        stall.store(true, Ordering::SeqCst);
        let token = CancellationToken::new();

        login(&runtime, "target", &token).await.unwrap();

        assert!(runtime.lock().has_configured_auth("target"));
        let result = refresh_shared(
            &runtime,
            SharedRefreshOptions {
                providers: Some(vec!["target".into()]),
                ..Default::default()
            },
        )
        .await;
        assert!(!result.aborted);
        assert!(result.errors.is_empty());
    })
    .await;
}

#[tokio::test]
async fn reports_cancellation_that_occurs_during_provider_scoped_availability() {
    timed(async {
        let block = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Notify::new());
        let (flag, signal_started) = (block.clone(), started.clone());
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "cancelled-availability",
                Options {
                    before_check: Some(Arc::new(move || {
                        if flag.load(Ordering::SeqCst) {
                            signal_started.notify_one();
                            never()
                        } else {
                            Box::pin(async {})
                        }
                    })),
                    ..Default::default()
                },
            )],
            storage([]),
        )
        .await;
        set_runtime_api_key_shared(
            &runtime,
            "cancelled-availability",
            "key",
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        block.store(true, Ordering::SeqCst);
        let token = CancellationToken::new();

        let refresh = refresh_shared(
            &runtime,
            SharedRefreshOptions {
                providers: Some(vec!["cancelled-availability".into()]),
                signal: token.clone(),
                ..Default::default()
            },
        );
        let driver = async {
            started.notified().await;
            token.cancel();
        };
        let (result, ()) = tokio::join!(refresh, driver);

        assert!(result.aborted);
    })
    .await;
}

#[tokio::test]
async fn does_not_run_network_refresh_inside_the_credential_operation_chain() {
    timed(async {
        let network_calls = Arc::new(AtomicBool::new(false));
        let seen = network_calls.clone();
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "local-only",
                Options {
                    refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                        let seen = seen.clone();
                        Box::pin(async move {
                            if context.allow_network {
                                seen.store(true, Ordering::SeqCst);
                                never().await;
                            }
                            Ok(())
                        })
                    })),
                    ..Default::default()
                },
            )],
            storage([]),
        )
        .await;

        login(&runtime, "local-only", &CancellationToken::new())
            .await
            .unwrap();

        assert!(!network_calls.load(Ordering::SeqCst));
        assert!(runtime.lock().has_configured_auth("local-only"));
    })
    .await;
}

#[tokio::test]
async fn keeps_provider_scoped_refreshes_from_superseding_unrelated_providers() {
    timed(async {
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let first_signal: Arc<Mutex<Option<CancellationToken>>> = Arc::default();
        let (signal_started, wait_finish, slot) =
            (started.clone(), finish.clone(), first_signal.clone());
        let (runtime, _dir) = runtime_with(
            vec![
                provider(
                    "one",
                    Options {
                        refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                            let (started, finish, slot) =
                                (signal_started.clone(), wait_finish.clone(), slot.clone());
                            Box::pin(async move {
                                if !context.allow_network {
                                    return Ok(());
                                }
                                *slot.lock() = Some(context.signal.clone());
                                started.notify_one();
                                finish.notified().await;
                                Ok(())
                            })
                        })),
                        ..Default::default()
                    },
                ),
                provider("two", Options::default()),
            ],
            storage([]),
        )
        .await;
        let token = CancellationToken::new();
        set_runtime_api_key_shared(&runtime, "one", "one-key", &token)
            .await
            .unwrap();
        set_runtime_api_key_shared(&runtime, "two", "two-key", &token)
            .await
            .unwrap();
        let network = |id: &str| SharedRefreshOptions {
            providers: Some(vec![id.to_owned()]),
            allow_network: true,
            ..Default::default()
        };

        let first = refresh_shared(&runtime, network("one"));
        let driver = async {
            started.notified().await;
            refresh_shared(&runtime, network("two")).await;
            assert!(!first_signal.lock().as_ref().unwrap().is_cancelled());
            finish.notify_one();
        };
        let (_, ()) = tokio::join!(first, driver);
    })
    .await;
}

struct DelayedCommit {
    stored: Mutex<Option<Credential>>,
    committed: Arc<Notify>,
    finish: Arc<Notify>,
}

impl CredentialStore for DelayedCommit {
    fn read<'a>(
        &'a self,
        _provider_id: &'a str,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move { Ok(self.stored.lock().clone()) })
    }

    fn list(&self, _options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        Box::pin(async move {
            Ok(self
                .stored
                .lock()
                .as_ref()
                .map(|credential| {
                    vec![CredentialInfo {
                        provider_id: "delayed-commit".into(),
                        auth_type: match credential {
                            Credential::ApiKey(_) => AuthType::ApiKey,
                            Credential::OAuth(_) => AuthType::OAuth,
                        },
                    }]
                })
                .unwrap_or_default())
        })
    }

    fn modify<'a>(
        &'a self,
        _provider_id: &'a str,
        update: CredentialUpdate,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        Box::pin(async move {
            let current = self.stored.lock().clone();
            if let Some(next) = update(current).await? {
                *self.stored.lock() = Some(next);
            }
            self.committed.notify_one();
            self.finish.notified().await;
            Ok(self.stored.lock().clone())
        })
    }

    fn delete<'a>(
        &'a self,
        _provider_id: &'a str,
        _options: AuthOperationOptions,
    ) -> AuthFuture<'a, ()> {
        Box::pin(async move {
            *self.stored.lock() = None;
            Ok(())
        })
    }
}

#[tokio::test]
async fn waits_for_a_committed_credential_mutation_to_settle_before_reporting_cancellation() {
    timed(async {
        let committed = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let store = Arc::new(DelayedCommit {
            stored: Mutex::new(None),
            committed: committed.clone(),
            finish: finish.clone(),
        });
        let credentials: Arc<dyn CredentialStore> = store.clone();
        let (runtime, _dir) = runtime_with(
            vec![provider("delayed-commit", Options::default())],
            credentials,
        )
        .await;
        let token = CancellationToken::new();

        let mut attempt = Box::pin(login(&runtime, "delayed-commit", &token));
        tokio::select! {
            _ = &mut attempt => panic!("login must wait for the commit"),
            () = committed.notified() => {}
        }
        token.cancel();
        tokio::select! {
            _ = &mut attempt => panic!("login settled before the committed mutation finished"),
            () = pause(30) => {}
        }

        finish.notify_one();
        match attempt.await {
            Err(CredentialOperationError::Synchronization(error)) => {
                assert_eq!(error.provider_id(), "delayed-commit");
                assert_eq!(error.operation(), CredentialOperation::Login);
                assert_eq!(
                    key_of(&error.credential().cloned()).as_deref(),
                    Some("delayed-commit-key")
                );
            }
            other => panic!(
                "expected a synchronization error, got {:?}",
                other.map(|_| ()).map_err(|error| error.to_string())
            ),
        }
        assert_eq!(
            key_of(&store.stored.lock().clone()).as_deref(),
            Some("delayed-commit-key")
        );
    })
    .await;
}

#[tokio::test]
async fn reports_a_typed_error_when_cancellation_interrupts_post_commit_synchronization() {
    timed(async {
        let block = Arc::new(AtomicBool::new(false));
        let started = Arc::new(Notify::new());
        let (flag, signal_started) = (block.clone(), started.clone());
        let credentials = storage([]);
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "cancelled-sync",
                Options {
                    refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                        let (flag, started) = (flag.clone(), signal_started.clone());
                        Box::pin(async move {
                            if !context.allow_network && flag.load(Ordering::SeqCst) {
                                started.notify_one();
                                never().await;
                            }
                            Ok(())
                        })
                    })),
                    ..Default::default()
                },
            )],
            credentials.clone(),
        )
        .await;
        block.store(true, Ordering::SeqCst);
        let token = CancellationToken::new();

        let attempt = login(&runtime, "cancelled-sync", &token);
        let driver = async {
            started.notified().await;
            token.cancel();
        };
        let (result, ()) = tokio::join!(attempt, driver);

        match result {
            Err(CredentialOperationError::Synchronization(error)) => {
                assert_eq!(error.provider_id(), "cancelled-sync");
                assert_eq!(error.operation(), CredentialOperation::Login);
                assert_eq!(
                    key_of(&error.credential().cloned()).as_deref(),
                    Some("cancelled-sync-key")
                );
            }
            other => panic!(
                "expected a synchronization error, got {:?}",
                other.map(|_| ()).map_err(|error| error.to_string())
            ),
        }
        assert_eq!(
            key_of(&stored(&credentials, "cancelled-sync").await).as_deref(),
            Some("cancelled-sync-key")
        );
    })
    .await;
}

#[tokio::test]
async fn reports_committed_credentials_when_local_synchronization_fails() {
    timed(async {
        let fail = Arc::new(AtomicBool::new(false));
        let flag = fail.clone();
        let credentials = storage([]);
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "broken-sync",
                Options {
                    refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                        let flag = flag.clone();
                        Box::pin(async move {
                            if !context.allow_network && flag.load(Ordering::SeqCst) {
                                return Err(AuthError::new(
                                    AuthErrorKind::ModelSource,
                                    "cache restore failed",
                                ));
                            }
                            Ok(())
                        })
                    })),
                    ..Default::default()
                },
            )],
            credentials.clone(),
        )
        .await;
        fail.store(true, Ordering::SeqCst);

        let result = login(&runtime, "broken-sync", &CancellationToken::new()).await;

        match result {
            Err(CredentialOperationError::Synchronization(error)) => {
                assert_eq!(error.provider_id(), "broken-sync");
                assert_eq!(error.operation(), CredentialOperation::Login);
                assert_eq!(
                    key_of(&error.credential().cloned()).as_deref(),
                    Some("broken-sync-key")
                );
                assert_eq!(error.cause().message, "cache restore failed");
                let shown = format!("{error} {error:?}");
                assert!(!shown.contains("broken-sync-key"), "{shown}");
            }
            other => panic!(
                "expected a synchronization error, got {:?}",
                other.map(|_| ()).map_err(|error| error.to_string())
            ),
        }
        assert_eq!(
            key_of(&stored(&credentials, "broken-sync").await).as_deref(),
            Some("broken-sync-key")
        );
        remove_runtime_api_key_shared(&runtime, "broken-sync", &CancellationToken::new())
            .await
            .unwrap_err();
    })
    .await;
}

#[tokio::test]
async fn keeps_a_refresh_that_read_the_key_before_logout_from_republishing_the_provider() {
    timed(async {
        let armed = Arc::new(AtomicBool::new(false));
        let reached = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (gate, signal, wait) = (armed.clone(), reached.clone(), release.clone());
        let credentials = storage([]);
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "dynamic",
                Options {
                    before_check: Some(Arc::new(move || {
                        let (gate, signal, wait) = (gate.clone(), signal.clone(), wait.clone());
                        Box::pin(async move {
                            if gate.swap(false, Ordering::SeqCst) {
                                signal.notify_one();
                                wait.notified().await;
                            }
                        })
                    })),
                    ..Default::default()
                },
            )],
            credentials.clone(),
        )
        .await;
        let token = CancellationToken::new();
        login(&runtime, "dynamic", &token).await.unwrap();
        assert!(runtime.lock().has_configured_auth("dynamic"));
        armed.store(true, Ordering::SeqCst);

        let refreshing = refresh_shared(
            &runtime,
            SharedRefreshOptions {
                providers: Some(vec!["dynamic".to_owned()]),
                ..Default::default()
            },
        );
        let driver = async {
            reached.notified().await;
            logout_shared(&runtime, "dynamic", &token).await.unwrap();
            assert!(!runtime.lock().has_configured_auth("dynamic"));
            release.notify_one();
        };
        let (result, ()) = tokio::join!(refreshing, driver);

        assert!(result.errors.is_empty());
        assert!(stored(&credentials, "dynamic").await.is_none());
        assert!(!runtime.lock().has_configured_auth("dynamic"));
    })
    .await;
}

#[tokio::test]
async fn keeps_provider_messages_with_keys_out_of_synchronization_debug_output() {
    timed(async {
        let fail = Arc::new(AtomicBool::new(false));
        let flag = fail.clone();
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "leaky",
                Options {
                    refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                        let flag = flag.clone();
                        Box::pin(async move {
                            if !context.allow_network && flag.load(Ordering::SeqCst) {
                                return Err(AuthError::new(
                                    AuthErrorKind::Auth,
                                    "rejected key sk-secret-value",
                                ));
                            }
                            Ok(())
                        })
                    })),
                    ..Default::default()
                },
            )],
            storage([]),
        )
        .await;
        fail.store(true, Ordering::SeqCst);

        let Err(CredentialOperationError::Synchronization(error)) =
            login(&runtime, "leaky", &CancellationToken::new()).await
        else {
            panic!("expected a synchronization error");
        };

        assert!(error.cause().message.contains("sk-secret-value"));
        let shown = format!("{error} {error:?} {error:#?}");
        let wrapped = CredentialOperationError::Synchronization(error);
        let shown = format!("{shown} {wrapped} {wrapped:?}");
        assert!(!shown.contains("sk-secret-value"), "{shown}");
    })
    .await;
}

#[tokio::test]
async fn reports_a_committed_logout_whose_synchronization_failed_without_provider_secrets() {
    timed(async {
        let fail = Arc::new(AtomicBool::new(false));
        let flag = fail.clone();
        let (runtime, _dir) = runtime_with(
            vec![provider(
                "leaky-logout",
                Options {
                    refresh: Some(Arc::new(move |context: ProviderRefreshContext| {
                        let flag = flag.clone();
                        Box::pin(async move {
                            if !context.allow_network && flag.load(Ordering::SeqCst) {
                                return Err(AuthError::new(
                                    AuthErrorKind::Auth,
                                    "rejected key sk-secret-value",
                                ));
                            }
                            Ok(())
                        })
                    })),
                    ..Default::default()
                },
            )],
            storage([]),
        )
        .await;
        let token = CancellationToken::new();
        login(&runtime, "leaky-logout", &token).await.unwrap();
        fail.store(true, Ordering::SeqCst);

        let error = logout_shared(&runtime, "leaky-logout", &token)
            .await
            .unwrap_err();

        let message = pixy_core::main::commands::auth::logout_failure_message("Leaky", &error);
        assert_eq!(
            message,
            "Credentials removed for Leaky, but local model state could not be synchronized: Credential logout committed for leaky-logout, but local synchronization failed"
        );
        assert!(!message.contains("sk-secret-value"));
    })
    .await;
}
