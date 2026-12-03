use std::{
    collections::HashMap,
    fmt,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;

use crate::utils::paths::normalize_components;

type KeyLock = Arc<tokio::sync::Mutex<()>>;

#[derive(Default)]
struct QueueState {
    registration: tokio::sync::Mutex<()>,
    locks: Mutex<HashMap<PathBuf, KeyLock>>,
}

#[derive(Clone, Default)]
pub struct FileMutationQueue {
    state: Arc<QueueState>,
}

impl fmt::Debug for FileMutationQueue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FileMutationQueue")
    }
}

struct Release<'a> {
    state: &'a QueueState,
    key: PathBuf,
    lock: KeyLock,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        let mut locks = self.state.locks.lock();
        let unused = locks
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.lock))
            && Arc::strong_count(&self.lock) == 2;
        if unused {
            locks.remove(&self.key);
        }
    }
}

fn resolved_path(file_path: &Path) -> PathBuf {
    normalize_components(file_path)
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(stripped) if cfg!(windows) && !stripped.starts_with("UNC\\") => {
            PathBuf::from(stripped)
        }
        _ => path,
    }
}

async fn mutation_queue_key(file_path: &Path) -> io::Result<PathBuf> {
    let resolved = resolved_path(file_path);
    match tokio::fs::canonicalize(&resolved).await {
        Ok(real) => Ok(strip_verbatim_prefix(real)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(resolved)
        }
        Err(error) => Err(error),
    }
}

impl FileMutationQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn run<T>(&self, file_path: &Path, task: impl Future<Output = T>) -> io::Result<T> {
        let (key, lock) = {
            let _registration = self.state.registration.lock().await;
            let key = mutation_queue_key(file_path).await?;
            let lock = self
                .state
                .locks
                .lock()
                .entry(key.clone())
                .or_default()
                .clone();
            (key, lock)
        };
        let release = Release {
            state: &self.state,
            key,
            lock,
        };
        let guard = release.lock.clone().lock_owned().await;
        let output = task.await;
        drop(guard);
        drop(release);
        Ok(output)
    }
}
