use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use futures::poll;
use pixy_ai::{
    auth::{
        context::{EmptyAuthContext, EnvContext},
        types::{
            ApiKeyCredential, AuthError, AuthErrorKind, AuthFuture, AuthInteraction,
            AuthOperationOptions, AuthType, Credential, CredentialInfo, CredentialStore,
            CredentialUpdate, LoginOptions, ModelAuth, OAuthAuth, OAuthCredential, ProviderAuth,
        },
    },
    models::Models,
};
use pixy_core::core::auth_storage::{
    AuthStorage, AuthStorageBackend, AuthStorageContext, FileAuthStorageBackend,
    InMemoryAuthStorageBackend, LockResult, ReadOnlyAuthStorage, read_stored_credential,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("temporary agent directory"))
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("auth.json")
    }

    fn lock_dir(&self) -> PathBuf {
        self.0.path().join("auth.json.lock")
    }

    fn write(&self, value: Value) {
        fs::write(self.path(), value.to_string()).expect("write auth fixture");
    }

    fn json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.path()).expect("read auth fixture"))
            .expect("parse auth fixture")
    }

    fn storage(&self) -> AuthStorage {
        AuthStorage::create(self.0.path(), AuthStorageContext::empty()).expect("open auth storage")
    }

    fn backend(&self) -> FileAuthStorageBackend {
        FileAuthStorageBackend::new(self.path(), &AuthStorageContext::empty())
            .expect("file backend")
    }
}

fn options(signal: &CancellationToken) -> AuthOperationOptions {
    AuthOperationOptions {
        signal: Some(signal.clone()),
    }
}

fn api(key: &str) -> Credential {
    Credential::ApiKey(ApiKeyCredential {
        key: Some(key.into()),
        env: None,
    })
}

fn api_json(key: &str) -> Value {
    json!({"type": "api_key", "key": key})
}

fn oauth(access: &str, expires: f64) -> Credential {
    Credential::OAuth(OAuthCredential {
        access: access.into(),
        refresh: "refresh-token".into(),
        expires,
        extra: json!({"accountId": "test-account"})
            .as_object()
            .expect("OAuth extras")
            .clone(),
    })
}

fn replacement(credential: Credential) -> CredentialUpdate {
    Box::new(move |_| Box::pin(async move { Ok(Some(credential)) }))
}

async fn read(storage: &dyn CredentialStore, provider: &str) -> Value {
    json!(
        storage
            .read(provider, Default::default())
            .await
            .expect("read credential")
    )
}

fn info(provider_id: &str) -> CredentialInfo {
    CredentialInfo {
        provider_id: provider_id.into(),
        auth_type: AuthType::ApiKey,
    }
}

#[tokio::test]
async fn reads_and_resolves_stored_api_key_credentials() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("$TEST_AUTH_STORAGE_KEY")}));
    let context = AuthStorageContext::new(Arc::new(EnvContext::new(
        |name: &str| (name == "TEST_AUTH_STORAGE_KEY").then(|| "environment-key".into()),
        None,
    )));
    let storage = AuthStorage::create(fixture.0.path(), context)?;
    assert_eq!(
        read(&storage, "anthropic").await,
        api_json("environment-key")
    );
    Ok(())
}

#[tokio::test]
async fn resolves_command_backed_api_key_credentials() {
    let fixture = Fixture::new();
    let command = if cfg!(windows) {
        "!echo command-key"
    } else {
        "!printf 'command-key'"
    };
    fixture.write(json!({"anthropic": api_json(command)}));
    assert_eq!(
        read(&fixture.storage(), "anthropic").await,
        api_json("command-key")
    );
}

#[tokio::test]
async fn runs_a_command_backed_key_again_after_it_is_saved() -> TestResult {
    let fixture = Fixture::new();
    let command = "!cat auth-command-output";
    fixture.write(json!({"anthropic": api_json(command)}));
    let context = AuthStorageContext::empty()
        .with_paths(None, Some(fixture.0.path().to_owned()))
        .with_environment(crate::host_support::host_session_environment(
            fixture.0.path(),
            fixture.0.path(),
        ));
    let storage = AuthStorage::create(fixture.0.path(), context)?;
    assert_eq!(
        read(&storage, "anthropic").await,
        json!({"type": "api_key"})
    );

    fs::write(
        fixture.0.path().join("auth-command-output"),
        "command-key\n",
    )?;
    assert_eq!(
        read(&storage, "anthropic").await,
        json!({"type": "api_key"})
    );

    storage
        .modify("anthropic", replacement(api(command)), Default::default())
        .await?;
    assert_eq!(read(&storage, "anthropic").await, api_json("command-key"));
    Ok(())
}

#[tokio::test]
async fn returns_oauth_credentials_unchanged() -> TestResult {
    let credential = oauth("access-token", 60_000.0);
    let storage = AuthStorage::in_memory(
        [("anthropic".into(), credential.clone())],
        AuthStorageContext::empty(),
    )?;
    assert!(storage.read("anthropic", Default::default()).await? == Some(credential));
    Ok(())
}

#[tokio::test]
async fn credential_scoped_env_takes_precedence_and_remains_inspectable() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": {
        "type": "api_key", "key": "$SCOPED_KEY", "env": {"SCOPED_KEY": "scoped-value", "REGION": "test-region"}
    }}));
    let context = AuthStorageContext::new(Arc::new(EnvContext::new(
        |name: &str| (name == "SCOPED_KEY").then(|| "session-value".into()),
        None,
    )));
    let storage = AuthStorage::create(fixture.0.path(), context)?;
    assert_eq!(
        read(&storage, "anthropic").await,
        json!({
            "type": "api_key", "key": "scoped-value", "env": {"SCOPED_KEY": "scoped-value", "REGION": "test-region"}
        })
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn creates_new_auth_files_with_owner_only_permissions() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fixture.storage();
    assert_eq!(
        fs::metadata(fixture.path())?.permissions().mode() & 0o777,
        0o600
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn preserves_the_mode_of_an_existing_auth_file() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("old")}));
    fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o660))?;
    fixture
        .storage()
        .modify("anthropic", replacement(api("new")), Default::default())
        .await?;
    assert_eq!(
        fs::metadata(fixture.path())?.permissions().mode() & 0o777,
        0o660
    );
    Ok(())
}

#[tokio::test]
async fn modify_preserves_unrelated_external_edits() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("old")}));
    let storage = fixture.storage();
    fixture.write(json!({"anthropic": api_json("old"), "openai": api_json("external")}));
    storage
        .modify("anthropic", replacement(api("new")), Default::default())
        .await?;
    assert_eq!(
        fixture.json(),
        json!({"anthropic": api_json("new"), "openai": api_json("external")})
    );
    assert_eq!(
        fs::read_to_string(fixture.path())?,
        concat!(
            "{\n",
            "  \"anthropic\": {\n",
            "    \"type\": \"api_key\",\n",
            "    \"key\": \"new\"\n",
            "  },\n",
            "  \"openai\": {\n",
            "    \"type\": \"api_key\",\n",
            "    \"key\": \"external\"\n",
            "  }\n",
            "}\n",
        )
    );
    Ok(())
}

#[tokio::test]
async fn modify_with_none_leaves_the_current_credential_unchanged() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    let storage = fixture.storage();
    let result = storage
        .modify(
            "anthropic",
            Box::new(|_| Box::pin(async { Ok(None) })),
            Default::default(),
        )
        .await?;
    assert_eq!(json!(result), api_json("stored"));
    assert_eq!(read(&storage, "anthropic").await, api_json("stored"));
    Ok(())
}

#[tokio::test]
async fn serializes_concurrent_modifications() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({}));
    let first = fixture.storage();
    let second = fixture.storage();
    tokio::try_join!(
        first.modify(
            "anthropic",
            replacement(api("anthropic-key")),
            Default::default()
        ),
        second.modify("openai", replacement(api("openai-key")), Default::default())
    )?;
    assert_eq!(
        fixture.json(),
        json!({
            "anthropic": api_json("anthropic-key"), "openai": api_json("openai-key")
        })
    );
    Ok(())
}

#[tokio::test]
async fn delete_removes_one_credential_while_preserving_others() -> TestResult {
    let fixture = Fixture::new();
    fixture
        .write(json!({"anthropic": api_json("anthropic-key"), "openai": api_json("openai-key")}));
    let storage = fixture.storage();
    fixture.write(json!({
        "anthropic": api_json("anthropic-key"), "openai": api_json("openai-key"), "google": api_json("external-key")
    }));
    storage.delete("anthropic", Default::default()).await?;
    assert_eq!(
        storage.list(Default::default()).await?,
        [info("openai"), info("google")]
    );
    assert_eq!(read(&storage, "anthropic").await, Value::Null);
    assert_eq!(read(&storage, "openai").await, api_json("openai-key"));
    assert_eq!(read(&storage, "google").await, api_json("external-key"));
    Ok(())
}

fn in_memory() -> AuthStorage<InMemoryAuthStorageBackend> {
    AuthStorage::in_memory([], AuthStorageContext::empty()).expect("in-memory storage")
}

#[tokio::test]
async fn in_memory_implements_the_same_credential_store_behavior() -> TestResult {
    let storage = AuthStorage::in_memory(
        [("anthropic".into(), api("initial"))],
        AuthStorageContext::empty(),
    )?;
    assert_eq!(read(&storage, "anthropic").await, api_json("initial"));
    storage
        .modify("anthropic", replacement(api("updated")), Default::default())
        .await?;
    assert_eq!(read(&storage, "anthropic").await, api_json("updated"));
    storage.delete("anthropic", Default::default()).await?;
    assert!(storage.list(Default::default()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn does_not_write_after_lock_acquisition_failure_and_recovers_on_retry() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    let storage = fixture.storage();
    fs::create_dir(fixture.lock_dir())?;
    fs::write(fixture.lock_dir().join("not-empty"), "")?;
    let stale = SystemTime::now() - Duration::from_secs(31);
    fs::set_times(fixture.lock_dir(), fs::FileTimes::new().set_modified(stale))?;

    let error = storage
        .modify("openai", replacement(api("new")), Default::default())
        .await
        .err()
        .expect("a stale lock directory with contents cannot be reclaimed");
    assert_eq!(error.kind, AuthErrorKind::Io);
    assert_eq!(fixture.json(), json!({"anthropic": api_json("stored")}));

    fs::remove_dir_all(fixture.lock_dir())?;
    storage
        .modify("openai", replacement(api("new")), Default::default())
        .await?;
    assert_eq!(
        fixture.json(),
        json!({"anthropic": api_json("stored"), "openai": api_json("new")})
    );
    Ok(())
}

#[tokio::test]
async fn retries_a_briefly_contended_file_lock() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    fs::create_dir(fixture.lock_dir())?;
    let backend = fixture.backend();
    let (started, mut callback) = oneshot::channel();
    let mut pending = std::pin::pin!(backend.with_lock_async(
        Default::default(),
        move |_| async move {
            started.send(()).expect("callback receiver");
            Ok(LockResult {
                result: (),
                next: None,
            })
        }
    ));
    assert!(poll!(&mut pending).is_pending());
    assert!(callback.try_recv().is_err());

    fs::remove_dir(fixture.lock_dir())?;
    pending.await?;
    callback.await?;
    assert!(!fixture.lock_dir().exists());
    Ok(())
}

#[tokio::test]
async fn pre_aborted_file_operations_do_not_create_the_backing_file_or_run_the_mutation() {
    let fixture = Fixture::new();
    let backend = fixture.backend();
    let signal = CancellationToken::new();
    signal.cancel();
    let error = backend
        .with_lock_async::<(), _, _>(options(&signal), |_| async {
            unreachable!("pre-cancelled mutation must not run")
        })
        .await
        .expect_err("cancelled");
    assert_eq!(error.kind, AuthErrorKind::Cancelled);
    assert!(!fixture.path().exists());
}

fn file_symlink(path: &Path, alias: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(path, alias);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(path, alias);
}

#[tokio::test]
async fn symlinked_auth_json_waits_for_the_lock_at_the_real_path() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    let alias = fixture.0.path().join("alias.json");
    file_symlink(&fixture.path(), &alias)?;
    fs::create_dir(fixture.lock_dir())?;
    let backend = FileAuthStorageBackend::new(alias, &AuthStorageContext::empty())?;
    let signal = CancellationToken::new();
    let mut pending = std::pin::pin!(
        backend.with_lock_async::<(), _, _>(options(&signal), |_| async {
            unreachable!("aliased async mutation must not acquire another lock")
        })
    );
    assert!(poll!(&mut pending).is_pending());
    tokio::time::sleep(Duration::from_millis(200)).await;
    signal.cancel();
    assert_eq!(
        pending.await.expect_err("cancelled").kind,
        AuthErrorKind::Cancelled
    );
    let error = backend
        .with_lock::<()>(|_| unreachable!("aliased sync mutation must be blocked"))
        .expect_err("lock is held");
    assert!(error.message.contains("ELOCKED"));
    fs::remove_dir(fixture.lock_dir())?;
    assert_eq!(fixture.json(), json!({"anthropic": api_json("stored")}));
    Ok(())
}

#[tokio::test]
async fn aborts_while_waiting_for_a_held_file_lock_without_running_the_mutation_later() -> TestResult
{
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    fs::create_dir(fixture.lock_dir())?;
    let backend = fixture.backend();
    let signal = CancellationToken::new();
    let mut pending = std::pin::pin!(
        backend.with_lock_async::<(), _, _>(options(&signal), |_| async {
            unreachable!("cancelled mutation must not run")
        })
    );
    assert!(poll!(&mut pending).is_pending());
    tokio::time::sleep(Duration::from_millis(10)).await;
    signal.cancel();
    assert_eq!(
        pending.await.expect_err("cancelled").kind,
        AuthErrorKind::Cancelled
    );
    fs::remove_dir(fixture.lock_dir())?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fixture.json(), json!({"anthropic": api_json("stored")}));
    Ok(())
}

#[tokio::test]
async fn holds_the_file_lock_until_a_cancelled_active_callback_settles_without_committing_it()
-> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    let backend = fixture.backend();
    let signal = CancellationToken::new();
    let (finish, blocked) = oneshot::channel();
    let mut first = std::pin::pin!(backend.with_lock_async(options(&signal), |_| async {
        blocked.await.expect("finish file callback");
        Ok(LockResult {
            result: (),
            next: Some(json!({"openai": api_json("cancelled")}).to_string()),
        })
    }));
    assert!(poll!(&mut first).is_pending());
    assert!(fixture.lock_dir().is_dir());
    signal.cancel();

    let mut competing = std::pin::pin!(backend.with_lock_async(
        Default::default(),
        |current| async move {
            assert_eq!(
                current.content.as_deref(),
                Some("{\"anthropic\":{\"type\":\"api_key\",\"key\":\"stored\"}}")
            );
            Ok(LockResult {
                result: (),
                next: Some(json!({"google": api_json("committed")}).to_string()),
            })
        }
    ));
    assert!(poll!(&mut competing).is_pending());
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(poll!(&mut competing).is_pending());

    finish.send(()).expect("active file callback");
    assert_eq!(
        first.await.expect_err("cancelled").kind,
        AuthErrorKind::Cancelled
    );
    competing.await?;
    assert_eq!(fixture.json(), json!({"google": api_json("committed")}));
    Ok(())
}

fn blocked_update(
    credential: Credential,
) -> (CredentialUpdate, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (started, active) = oneshot::channel();
    let (finish, blocked) = oneshot::channel();
    let update: CredentialUpdate = Box::new(move |_| {
        Box::pin(async move {
            started.send(()).expect("start credential callback");
            blocked.await.expect("finish credential callback");
            Ok(Some(credential))
        })
    });
    (update, active, finish)
}

fn queued_update(credential: Credential) -> (CredentialUpdate, oneshot::Receiver<()>) {
    let (called, active) = oneshot::channel();
    let update: CredentialUpdate = Box::new(move |_| {
        Box::pin(async move {
            called.send(()).expect("signal credential callback");
            Ok(Some(credential))
        })
    });
    (update, active)
}

#[tokio::test]
async fn serializes_in_memory_mutations_across_providers() -> TestResult {
    let storage = in_memory();
    let (update, active, finish) = blocked_update(api("anthropic-key"));
    let mut first = storage.modify("anthropic", update, Default::default());
    assert!(poll!(&mut first).is_pending());
    active.await?;

    let (update, mut called) = queued_update(api("openai-key"));
    let mut second = storage.modify("openai", update, Default::default());
    assert!(poll!(&mut second).is_pending());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut called)
            .await
            .is_err()
    );

    finish.send(()).expect("finish first in-memory mutation");
    tokio::try_join!(first, second)?;
    called.await?;
    assert_eq!(read(&storage, "anthropic").await, api_json("anthropic-key"));
    assert_eq!(read(&storage, "openai").await, api_json("openai-key"));
    Ok(())
}

#[tokio::test]
async fn cancels_a_queued_in_memory_mutation_without_running_it_later() -> TestResult {
    let storage = in_memory();
    let (update, active, finish) = blocked_update(api("anthropic-key"));
    let mut first = storage.modify("anthropic", update, Default::default());
    assert!(poll!(&mut first).is_pending());
    active.await?;

    let signal = CancellationToken::new();
    let (update, mut called) = queued_update(api("openai-key"));
    let mut second = storage.modify("openai", update, options(&signal));
    assert!(poll!(&mut second).is_pending());
    signal.cancel();
    assert_eq!(
        second.await.err().expect("cancelled").kind,
        AuthErrorKind::Cancelled
    );
    assert!(matches!(
        called.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    finish.send(()).expect("finish first in-memory mutation");
    first.await?;
    assert!(called.await.is_err());
    assert_eq!(read(&storage, "openai").await, Value::Null);
    Ok(())
}

#[tokio::test]
async fn preserves_the_stored_credential_after_cancelling_an_active_refresh_mutation() -> TestResult
{
    let previous = oauth("expired", 0.0);
    let storage = AuthStorage::in_memory(
        [("oauth".into(), previous.clone())],
        AuthStorageContext::empty(),
    )?;
    let signal = CancellationToken::new();
    let (update, active, finish) = blocked_update(oauth("refreshed", 60_000.0));
    let mut pending = storage.modify("oauth", update, options(&signal));
    assert!(poll!(&mut pending).is_pending());
    active.await?;

    signal.cancel();
    assert_eq!(
        pending.await.err().expect("cancelled").kind,
        AuthErrorKind::Cancelled
    );
    let (update, mut called) = queued_update(api("other"));
    let mut competing = storage.modify("other", update, Default::default());
    assert!(poll!(&mut competing).is_pending());
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut called)
            .await
            .is_err()
    );

    finish.send(()).expect("finish refresh");
    competing.await?;
    called.await?;
    assert!(storage.read("oauth", Default::default()).await? == Some(previous));
    Ok(())
}

struct FailNextModify {
    base: AuthStorage<InMemoryAuthStorageBackend>,
    fail: std::sync::atomic::AtomicBool,
}

impl CredentialStore for FailNextModify {
    fn read<'a>(
        &'a self,
        id: &'a str,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        self.base.read(id, options)
    }

    fn list(&self, options: AuthOperationOptions) -> AuthFuture<'_, Vec<CredentialInfo>> {
        self.base.list(options)
    }

    fn modify<'a>(
        &'a self,
        id: &'a str,
        update: CredentialUpdate,
        options: AuthOperationOptions,
    ) -> AuthFuture<'a, Option<Credential>> {
        if self.fail.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Box::pin(async {
                Err(AuthError::new(
                    AuthErrorKind::Io,
                    "credential store unavailable",
                ))
            });
        }
        self.base.modify(id, update, options)
    }

    fn delete<'a>(&'a self, id: &'a str, options: AuthOperationOptions) -> AuthFuture<'a, ()> {
        self.base.delete(id, options)
    }
}

struct TestOAuth;

impl OAuthAuth for TestOAuth {
    fn name(&self) -> &str {
        "OAuth"
    }

    fn login<'a>(
        &'a self,
        _: &'a dyn AuthInteraction,
        _: LoginOptions<'a>,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async {
            let Credential::OAuth(credential) = oauth("login-access", 4_102_444_800_000.0) else {
                unreachable!()
            };
            Ok(credential)
        })
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        _: &'a CancellationToken,
    ) -> AuthFuture<'a, OAuthCredential> {
        Box::pin(async {
            Ok(OAuthCredential {
                access: "refreshed-access".into(),
                expires: pixy_ai::utils::event_stream::now_ms() as f64 + 60_000.0,
                ..credential.clone()
            })
        })
    }

    fn to_auth<'a>(&'a self, credential: &'a OAuthCredential) -> AuthFuture<'a, ModelAuth> {
        Box::pin(async {
            Ok(ModelAuth {
                api_key: Some(credential.access.clone()),
                ..Default::default()
            })
        })
    }
}

#[tokio::test]
async fn ai_cli_login_is_readable_by_core_storage_and_ai_auth() -> TestResult {
    use pixy_ai::cli::{CliContext, run};

    let fixture = Fixture::new();
    let provider = "oauth-login";
    let mut models = Models::new(Arc::new(fixture.storage()), Arc::new(EmptyAuthContext));
    models.set_provider_auth(
        provider,
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(TestOAuth)),
        },
    );
    run(
        &["login".to_owned(), provider.to_owned()],
        CliContext {
            providers: models.get_providers(),
            input: Box::new(std::io::empty()),
            output: Box::new(std::io::sink()),
            auth_file: fixture.path(),
        },
    )
    .await?;

    let credential = read_stored_credential(provider, fixture.path(), &AuthStorageContext::empty());
    let Some(Credential::OAuth(credential)) = credential else {
        panic!("core storage did not recognize the CLI login");
    };
    assert_eq!(credential.access, "login-access");
    let auth = models
        .check_auth(provider, AuthOperationOptions::default())
        .await?
        .expect("AI auth recognizes the stored OAuth credential");
    assert_eq!(auth.auth_type, AuthType::OAuth);
    Ok(())
}

#[tokio::test]
async fn translates_a_credential_store_refresh_failure_and_allows_a_later_retry() -> TestResult {
    const ID: &str = "oauth-provider";
    let base = AuthStorage::in_memory(
        [(ID.into(), oauth("expired-access", 0.0))],
        AuthStorageContext::empty(),
    )?;
    let store = Arc::new(FailNextModify {
        base,
        fail: true.into(),
    });
    let mut models = Models::new(store, Arc::new(EmptyAuthContext));
    models.set_provider_auth(
        ID,
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(TestOAuth)),
        },
    );

    let first = models
        .get_auth(ID, Default::default())
        .await
        .err()
        .expect("first write fails");
    assert_eq!(first.kind, AuthErrorKind::Auth);
    let second = models
        .get_auth(ID, Default::default())
        .await?
        .expect("retry resolves OAuth");
    assert_eq!(second.auth.api_key.as_deref(), Some("refreshed-access"));
    Ok(())
}

#[tokio::test]
async fn does_not_overwrite_malformed_auth_files() -> TestResult {
    let fixture = Fixture::new();
    fixture.write(json!({"anthropic": api_json("stored")}));
    let storage = fixture.storage();
    fs::write(fixture.path(), "{invalid-json")?;
    assert!(
        storage
            .modify("openai", replacement(api("new")), Default::default())
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(fixture.path())?, "{invalid-json");
    Ok(())
}

#[tokio::test]
async fn read_only_and_raw_reads_support_bom_and_preserve_command_references() -> TestResult {
    let fixture = Fixture::new();
    let key = api_json("!printf 'never execute this'");
    fs::write(
        fixture.path(),
        format!("\u{feff}{}", json!({"anthropic": key})),
    )?;
    let context = AuthStorageContext::empty();
    let storage = ReadOnlyAuthStorage::new(fixture.0.path(), context.clone())?;
    assert_eq!(read(&storage, "anthropic").await, key);
    assert_eq!(
        json!(read_stored_credential(
            "anthropic",
            fixture.path(),
            &context
        )),
        key
    );
    assert_eq!(
        storage
            .delete("anthropic", Default::default())
            .await
            .expect_err("read-only")
            .message,
        "Read-only credential storage cannot modify auth.json"
    );
    assert!(!fixture.lock_dir().exists());
    Ok(())
}

#[tokio::test]
async fn symlink_retargeting_never_writes_under_a_different_files_lock() -> TestResult {
    let fixture = Fixture::new();
    let source = fixture.path();
    let target = fixture.0.path().join("second-auth.json");
    let alias = fixture.0.path().join("alias.json");
    fixture.write(json!({"anthropic": api_json("old")}));
    let second_contents = json!({"openai": api_json("different profile")}).to_string();
    fs::write(&target, &second_contents)?;
    file_symlink(&source, &alias)?;
    let backend = FileAuthStorageBackend::new(&alias, &AuthStorageContext::empty())?;

    backend
        .with_lock_async(Default::default(), move |input| async move {
            assert_eq!(
                input.content,
                Some(json!({"anthropic": api_json("old")}).to_string())
            );
            fs::remove_file(&alias)?;
            file_symlink(&target, &alias)?;
            Ok(LockResult {
                result: (),
                next: Some(json!({"anthropic": api_json("refreshed")}).to_string()),
            })
        })
        .await?;

    assert_eq!(fixture.json(), json!({"anthropic": api_json("refreshed")}));
    assert_eq!(
        fs::read_to_string(fixture.0.path().join("second-auth.json"))?,
        second_contents
    );
    Ok(())
}
