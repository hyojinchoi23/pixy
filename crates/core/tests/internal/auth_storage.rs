use std::{
    fs,
    future::Future,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::poll;
use pixy_ai::auth::types::{
    AuthErrorKind, AuthOperationOptions, AuthResultValue, AuthType, CredentialInfo, CredentialStore,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::{
    AuthStorage, AuthStorageBackend, AuthStorageContext, FileAuthStorageBackend, LockInput,
    LockResult,
};
use crate::utils::paths::get_file_revision;

#[derive(Default)]
struct ReloadMeter {
    acquisitions: AtomicUsize,
    releases: AtomicUsize,
}

struct ObservedFile {
    file: FileAuthStorageBackend,
    meter: Arc<ReloadMeter>,
    gate: Option<Arc<Semaphore>>,
}

impl AuthStorageBackend for ObservedFile {
    fn with_lock<T>(
        &self,
        operation: impl FnOnce(LockInput) -> AuthResultValue<LockResult<T>>,
    ) -> AuthResultValue<T> {
        self.file.with_lock(operation)
    }

    async fn with_lock_async<T, F, Fut>(
        &self,
        options: AuthOperationOptions,
        operation: F,
    ) -> AuthResultValue<T>
    where
        T: Send + 'static,
        F: FnOnce(LockInput) -> Fut + Send + 'static,
        Fut: Future<Output = AuthResultValue<LockResult<T>>> + Send,
    {
        self.meter.acquisitions.fetch_add(1, Ordering::Relaxed);
        if let Some(gate) = &self.gate {
            gate.acquire().await.expect("reload gate open").forget();
        }
        let result = self.file.with_lock_async(options, operation).await;
        self.meter.releases.fetch_add(1, Ordering::Relaxed);
        result
    }
}

fn storage(
    path: &Path,
    context: &AuthStorageContext,
    meter: &Arc<ReloadMeter>,
    gate: Option<&Arc<Semaphore>>,
) -> AuthStorage<ObservedFile> {
    let observed = ObservedFile {
        file: FileAuthStorageBackend::new(path, context).expect("test auth path"),
        meter: meter.clone(),
        gate: gate.cloned(),
    };
    let storage = AuthStorage {
        backend: Arc::new(observed),
        auth_path: Some(path.to_owned()),
        context: context.clone(),
        state: context.read_state(path),
    };
    if get_file_revision(path) != storage.state.lock().revision {
        storage.reload();
    }
    storage
}

fn api(key: &str) -> Value {
    json!({"type": "api_key", "key": key})
}

fn write(path: &Path, json: Value) -> std::io::Result<()> {
    fs::write(path, json.to_string())
}

fn options(signal: CancellationToken) -> AuthOperationOptions {
    AuthOperationOptions {
        signal: Some(signal),
    }
}

fn info(id: &str) -> CredentialInfo {
    CredentialInfo {
        provider_id: id.into(),
        auth_type: AuthType::ApiKey,
    }
}

#[tokio::test]
async fn coalesces_file_reloads_across_concurrent_readers_and_storage_instances()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("auth.json");
    write(&path, json!({"anthropic": api("old")}))?;
    let context = AuthStorageContext::empty();
    let meter = Arc::new(ReloadMeter::default());
    let gate = Arc::new(Semaphore::new(0));
    let first = storage(&path, &context, &meter, Some(&gate));
    let second = storage(&path, &context, &meter, Some(&gate));

    write(
        &path,
        json!({"anthropic": api("new"), "openai": api("openai-key")}),
    )?;
    let mut reads = std::pin::pin!(async {
        tokio::try_join!(
            first.read("anthropic", options(CancellationToken::new())),
            second.read("openai", options(CancellationToken::new())),
            first.list(options(CancellationToken::new())),
        )
    });
    assert!(poll!(&mut reads).is_pending());
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    gate.add_permits(1);
    let (anthropic, openai, credentials) = reads.await?;
    assert_eq!(json!(anthropic), api("new"));
    assert_eq!(json!(openai), api("openai-key"));
    assert_eq!(credentials, [info("anthropic"), info("openai")]);
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);

    assert_eq!(
        json!(second.read("anthropic", Default::default()).await?),
        api("new")
    );
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);

    let other_path = dir.path().join("other-auth.json");
    write(&other_path, json!({"other": api("other-key")}))?;
    let other_first = storage(&other_path, &context, &meter, None);
    let other_second = storage(&other_path, &context, &meter, None);
    assert_eq!(
        json!(other_first.read("other", Default::default()).await?),
        api("other-key")
    );
    assert_eq!(
        json!(other_second.read("other", Default::default()).await?),
        api("other-key")
    );
    assert_eq!(other_first.list(Default::default()).await?, [info("other")]);
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);

    let third = storage(&path, &context, &meter, Some(&gate));
    write(&path, json!({"anthropic": api("newest")}))?;
    let mut reads = std::pin::pin!(async {
        tokio::try_join!(
            first.read("anthropic", Default::default()),
            third.read("anthropic", Default::default()),
        )
    });
    assert!(poll!(&mut reads).is_pending());
    gate.add_permits(1);
    let (first, third) = reads.await?;
    assert_eq!(json!(first), api("newest"));
    assert_eq!(json!(third), api("newest"));
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 2);
    Ok(())
}

#[tokio::test]
async fn keeps_a_coalesced_reload_alive_while_another_reader_is_waiting()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("auth.json");
    write(&path, json!({"anthropic": api("old")}))?;
    let gate = Arc::new(Semaphore::new(0));
    let meter = Arc::new(ReloadMeter::default());
    let storage = storage(&path, &AuthStorageContext::empty(), &meter, Some(&gate));
    write(&path, json!({"anthropic": api("newer")}))?;

    let first_signal = CancellationToken::new();
    let mut first = storage.read("anthropic", options(first_signal.clone()));
    let mut second = storage.read("anthropic", options(CancellationToken::new()));
    assert!(poll!(&mut first).is_pending());
    assert!(poll!(&mut second).is_pending());

    first_signal.cancel();
    assert_eq!(
        first.await.err().expect("cancelled reader").kind,
        AuthErrorKind::Cancelled
    );
    gate.add_permits(1);
    assert_eq!(json!(second.await?), api("newer"));
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    assert_eq!(meter.releases.load(Ordering::Relaxed), 1);
    Ok(())
}

#[tokio::test]
async fn cancels_a_signalled_credential_read_waiting_for_a_held_file_lock()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("auth.json");
    write(&path, json!({"anthropic": api("old")}))?;
    let meter = Arc::new(ReloadMeter::default());
    let storage = storage(&path, &AuthStorageContext::empty(), &meter, None);
    write(&path, json!({"anthropic": api("new-value")}))?;
    let lock = dir.path().join("auth.json.lock");
    fs::create_dir(&lock)?;
    let signal = CancellationToken::new();
    let mut pending = storage.read("anthropic", options(signal.clone()));
    assert!(poll!(&mut pending).is_pending());

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    signal.cancel();
    assert_eq!(
        pending.await.err().expect("cancelled reader").kind,
        AuthErrorKind::Cancelled
    );
    fs::remove_dir(&lock)?;
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    assert_eq!(meter.releases.load(Ordering::Relaxed), 0);
    assert_eq!(
        json!(storage.read("anthropic", Default::default()).await?),
        api("new-value")
    );
    Ok(())
}
