use std::{
    fs::{self, DirBuilder, OpenOptions},
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_ai::auth::types::{AuthError, AuthErrorKind, AuthOperationOptions, AuthResultValue};
use tokio::sync::oneshot;

use crate::utils::{
    abort::{check_signal, race_with_abort_signal},
    paths::{FileRevision, get_file_revision},
};

use super::{AuthStorageContext, file_lock};

pub struct LockInput {
    pub content: Option<String>,
    pub(crate) revision: Option<FileRevision>,
}

impl From<Option<String>> for LockInput {
    fn from(content: Option<String>) -> Self {
        Self {
            content,
            revision: None,
        }
    }
}

pub struct LockResult<T> {
    pub result: T,
    pub next: Option<String>,
}

pub trait AuthStorageBackend: Send + Sync + 'static {
    fn with_lock<T>(
        &self,
        operation: impl FnOnce(LockInput) -> AuthResultValue<LockResult<T>>,
    ) -> AuthResultValue<T>;

    fn with_lock_async<T, F, Fut>(
        &self,
        options: AuthOperationOptions,
        operation: F,
    ) -> impl Future<Output = AuthResultValue<T>> + Send
    where
        T: Send + 'static,
        F: FnOnce(LockInput) -> Fut + Send + 'static,
        Fut: Future<Output = AuthResultValue<LockResult<T>>> + Send;
}

pub struct FileAuthStorageBackend {
    pub(super) auth_path: PathBuf,
}

impl FileAuthStorageBackend {
    pub fn new(auth_path: impl AsRef<Path>, context: &AuthStorageContext) -> AuthResultValue<Self> {
        Ok(Self {
            auth_path: context.normalize(auth_path.as_ref())?,
        })
    }

    fn ensure_file(&self) -> io::Result<bool> {
        if let Some(parent) = self
            .auth_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            && !parent.exists()
        {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(parent)?;
        }
        match create_options().create_new(true).open(&self.auth_path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !self.auth_path.exists() {
                    drop(
                        create_options()
                            .create(true)
                            .truncate(false)
                            .open(&self.auth_path)?,
                    );
                    return Ok(true);
                }
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn current(path: &Path, created: bool) -> io::Result<LockInput> {
        let mut content = read_content(path)?;
        if created && content.as_deref() == Some("") {
            Self::write(path, "{}")?;
            content = Some("{}".into());
        }
        Ok(LockInput {
            content,
            revision: get_file_revision(path),
        })
    }

    fn write(path: &Path, data: &str) -> io::Result<()> {
        use std::io::Write;

        create_options()
            .create(true)
            .truncate(true)
            .open(path)?
            .write_all(data.as_bytes())
    }

    async fn with_acquired_lock<T, Fut>(
        lock: file_lock::DirectoryLock,
        created: bool,
        signal: Option<&tokio_util::sync::CancellationToken>,
        operation: impl FnOnce(LockInput) -> Fut,
    ) -> AuthResultValue<T>
    where
        Fut: Future<Output = AuthResultValue<LockResult<T>>>,
    {
        lock.check()?;
        check_signal(signal)?;
        let LockResult { result, next } =
            operation(Self::current(&lock.auth_path, created)?).await?;
        lock.check()?;
        check_signal(signal)?;
        if let Some(next) = next {
            Self::write(&lock.auth_path, &next)?;
        }
        lock.check()?;
        Ok(result)
    }
}

fn create_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub(super) fn read_content(path: &Path) -> io::Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl AuthStorageBackend for FileAuthStorageBackend {
    fn with_lock<T>(
        &self,
        operation: impl FnOnce(LockInput) -> AuthResultValue<LockResult<T>>,
    ) -> AuthResultValue<T> {
        let created = self.ensure_file()?;
        let lock = file_lock::acquire_sync(&self.auth_path)?;
        let result: AuthResultValue<T> = (|| {
            let LockResult { result, next } = operation(Self::current(&lock.auth_path, created)?)?;
            lock.check()?;
            if let Some(next) = next {
                Self::write(&lock.auth_path, &next)?;
            }
            Ok(result)
        })();
        let released = lock.release();
        let result = result?;
        released?;
        Ok(result)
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
        let signal = options.signal.as_ref();
        check_signal(signal)?;
        let created = self.ensure_file()?;
        let lock = file_lock::acquire_async(&self.auth_path, signal).await?;
        Self::with_acquired_lock(lock, created, signal, operation).await
    }
}

#[derive(Default)]
pub struct InMemoryAuthStorageBackend {
    value: Arc<Mutex<Option<String>>>,
    tail: Mutex<Option<oneshot::Receiver<()>>>,
}

impl AuthStorageBackend for InMemoryAuthStorageBackend {
    fn with_lock<T>(
        &self,
        operation: impl FnOnce(LockInput) -> AuthResultValue<LockResult<T>>,
    ) -> AuthResultValue<T> {
        let mut value = self.value.lock();
        let LockResult { result, next } = operation(value.clone().into())?;
        if next.is_some() {
            *value = next;
        }
        Ok(result)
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
        let signal = options.signal;
        check_signal(signal.as_ref())?;
        let (finished, completion) = oneshot::channel();
        let predecessor = self.tail.lock().replace(completion);
        let value = self.value.clone();
        let commit_signal = signal.clone();
        let task = tokio::spawn(async move {
            let _finished = finished;
            if let Some(predecessor) = predecessor {
                let _ = predecessor.await;
            }
            check_signal(commit_signal.as_ref())?;
            let current = value.lock().clone();
            let LockResult { result, next } = operation(current.into()).await?;
            check_signal(commit_signal.as_ref())?;
            if next.is_some() {
                *value.lock() = next;
            }
            Ok(result)
        });
        race_with_abort_signal(
            async {
                task.await.map_err(|error| {
                    AuthError::with_cause(
                        AuthErrorKind::Io,
                        "In-memory auth transaction failed",
                        error,
                    )
                })?
            },
            signal.as_ref(),
        )
        .await
    }
}

#[cfg(test)]
#[path = "../../../tests/internal/backend.rs"]
mod tests;
