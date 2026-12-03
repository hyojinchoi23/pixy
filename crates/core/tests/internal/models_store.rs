use std::{
    fs,
    future::Future,
    pin::pin,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use futures::poll;
use pixy_ai::auth::types::AuthErrorKind;
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::auth_storage::LockInput;

fn entry(provider: &str, id: &str, checked_at: Option<f64>) -> ModelsStoreEntry {
    ModelsStoreEntry {
        models: vec![json!({
            "id": id, "name": id, "api": "openai-completions", "provider": provider,
            "baseUrl": "https://example.test/v1", "reasoning": false, "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 1000, "maxTokens": 100
        })],
        checked_at,
        last_modified: None,
        etag: None,
    }
}

async fn read_id(store: &impl ModelsStore, provider: &str) -> String {
    store
        .read(provider, Default::default())
        .await
        .unwrap()
        .unwrap()
        .models[0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn persists_provider_catalogs_without_replacing_unrelated_providers() {
    let dir = tempdir().unwrap();
    let env = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let path = dir.path().join("models-store.json");
    let context = ModelsStoreContext::default();
    let store = FileModelsStore::new(&path, &env, &context).unwrap();
    store
        .write("one", entry("one", "m1", Some(100.0)), Default::default())
        .await
        .unwrap();
    store
        .write("two", entry("two", "m2", Some(200.0)), Default::default())
        .await
        .unwrap();

    let reloaded = FileModelsStore::new(&path, &env, &context).unwrap();
    assert_eq!(read_id(&reloaded, "one").await, "m1");
    assert_eq!(
        reloaded
            .read("one", Default::default())
            .await
            .unwrap()
            .unwrap()
            .checked_at,
        Some(100.0)
    );
    assert_eq!(read_id(&reloaded, "two").await, "m2");
    reloaded.delete("one", Default::default()).await.unwrap();
    assert!(
        reloaded
            .read("one", Default::default())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(read_id(&reloaded, "two").await, "m2");
}

#[cfg(unix)]
#[tokio::test]
async fn preserves_mode_of_existing_models_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let path = dir.path().join("managed-mode.json");
    fs::write(&path, "{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap();
    let env = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let store = FileModelsStore::new(&path, &env, &ModelsStoreContext::default()).unwrap();
    store
        .write("one", entry("one", "m1", Some(100.0)), Default::default())
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o660
    );
}

#[derive(Default)]
struct Meter {
    acquisitions: AtomicUsize,
    releases: AtomicUsize,
}

struct MeteredBackend {
    file: FileAuthStorageBackend,
    meter: Arc<Meter>,
    gate: Option<Arc<Semaphore>>,
}

impl AuthStorageBackend for MeteredBackend {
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
            gate.acquire().await.unwrap().forget();
        }
        let result = self.file.with_lock_async(options, operation).await;
        self.meter.releases.fetch_add(1, Ordering::Relaxed);
        result
    }
}

fn metered(
    path: &Path,
    context: &ModelsStoreContext,
    meter: &Arc<Meter>,
    gate: Option<&Arc<Semaphore>>,
) -> FileModelsStore<MeteredBackend> {
    let backend = Arc::new(MeteredBackend {
        file: FileAuthStorageBackend::new(path, &AuthStorageContext::empty()).unwrap(),
        meter: meter.clone(),
        gate: gate.cloned(),
    });
    FileModelsStore::from_backend(path.to_owned(), context, backend)
}

#[tokio::test]
async fn coalesces_reloads_across_readers_and_storage_instances() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("models-store.json");
    fs::write(
        &path,
        json!({"one":entry("one","old", None), "two":entry("two","m2", None)}).to_string(),
    )
    .unwrap();
    let context = ModelsStoreContext::default();
    let meter = Arc::new(Meter::default());
    let gate = Arc::new(Semaphore::new(0));
    let first = metered(&path, &context, &meter, Some(&gate));
    let second = metered(&path, &context, &meter, Some(&gate));
    let mut reads = pin!(async {
        tokio::join!(
            read_id(&first, "one"),
            read_id(&second, "two"),
            first.read("missing", Default::default()),
        )
    });
    assert!(poll!(&mut reads).is_pending());
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    gate.add_permits(1);
    let (one, two, missing) = reads.await;
    assert_eq!((one.as_str(), two.as_str()), ("old", "m2"));
    assert!(missing.unwrap().is_none());
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    assert_eq!(read_id(&second, "one").await, "old");
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);

    let other_path = dir.path().join("other-models-store.json");
    fs::write(&other_path, "{}").unwrap();
    let other = metered(&other_path, &context, &meter, None);
    for _ in 0..2 {
        assert!(
            other
                .read("one", Default::default())
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 2);
    let third = metered(&path, &context, &meter, Some(&gate));
    fs::write(
        &path,
        json!({"one":entry("one","newest-model", None)}).to_string(),
    )
    .unwrap();
    let mut reads = pin!(async { tokio::join!(read_id(&first, "one"), read_id(&third, "one")) });
    assert!(poll!(&mut reads).is_pending());
    gate.add_permits(1);
    let (one, three) = reads.await;
    assert_eq!(
        (one.as_str(), three.as_str()),
        ("newest-model", "newest-model")
    );
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn keeps_coalesced_reload_alive_for_remaining_reader() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("models-store.json");
    fs::write(
        &path,
        json!({"one":entry("one","stored", None)}).to_string(),
    )
    .unwrap();
    let meter = Arc::new(Meter::default());
    let gate = Arc::new(Semaphore::new(0));
    let store = metered(&path, &ModelsStoreContext::default(), &meter, Some(&gate));
    let token = CancellationToken::new();
    let mut first = store.read(
        "one",
        AuthOperationOptions {
            signal: Some(token.clone()),
        },
    );
    let mut second = store.read(
        "one",
        AuthOperationOptions {
            signal: Some(CancellationToken::new()),
        },
    );
    assert!(poll!(&mut first).is_pending());
    assert!(poll!(&mut second).is_pending());
    token.cancel();
    assert_eq!(first.await.unwrap_err().kind, AuthErrorKind::Cancelled);
    gate.add_permits(1);
    assert_eq!(second.await.unwrap().unwrap().models[0]["id"], "stored");
    assert_eq!(meter.acquisitions.load(Ordering::Relaxed), 1);
    assert_eq!(meter.releases.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn cancels_write_waiting_for_held_lock_without_writing_later() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("models-store.json");
    let existing = json!({"one":entry("one", "existing", None)});
    fs::write(&path, existing.to_string()).unwrap();
    let held = dir.path().join("models-store.json.lock");
    fs::create_dir(&held).unwrap();
    let env = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let store = FileModelsStore::new(&path, &env, &ModelsStoreContext::default()).unwrap();
    let token = CancellationToken::new();
    let mut pending = store.write(
        "two",
        entry("two", "cancelled", None),
        AuthOperationOptions {
            signal: Some(token.clone()),
        },
    );
    assert!(poll!(&mut pending).is_pending());
    tokio::time::sleep(Duration::from_millis(10)).await;
    token.cancel();
    assert_eq!(pending.await.unwrap_err().kind, AuthErrorKind::Cancelled);
    fs::remove_dir(&held).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let stored: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(stored, existing);
}
