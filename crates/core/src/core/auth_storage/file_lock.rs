use std::{
    fs::{self, FileTimes},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use parking_lot::Mutex;
use pixy_ai::auth::types::{AuthError, AuthErrorKind, AuthResultValue};
use tokio::{task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::utils::{
    abort::{check_signal, race_with_abort_signal},
    paths::{FileRevision, file_revision},
};

const STALE: Duration = Duration::from_secs(30);
const UPDATE: Duration = Duration::from_secs(5);
const RETRY_UPDATE: Duration = Duration::from_secs(1);

pub(super) fn acquire_sync(path: &Path) -> AuthResultValue<DirectoryLock> {
    retry_sync(cfg!(windows), || DirectoryLock::try_acquire(path, STALE))
}

pub(in crate::core) fn acquire_settings_sync(path: &Path) -> AuthResultValue<DirectoryLock> {
    retry_sync(false, || {
        DirectoryLock::try_acquire_resolved(path.to_owned(), Duration::from_secs(10))
    })
}

fn retry_sync<T>(windows: bool, mut acquire: impl FnMut() -> io::Result<T>) -> AuthResultValue<T> {
    for _ in 1..10 {
        match acquire() {
            Err(error) if is_retryable(&error, windows) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            result => return Ok(result?),
        }
    }
    Ok(acquire()?)
}

pub(super) async fn acquire_async(
    path: &Path,
    signal: Option<&CancellationToken>,
) -> AuthResultValue<DirectoryLock> {
    let mut lock = retry_async(cfg!(windows), signal, || {
        DirectoryLock::try_acquire(path, STALE)
    })
    .await?;
    lock.start_refreshing();
    Ok(lock)
}

async fn retry_async<T>(
    windows: bool,
    signal: Option<&CancellationToken>,
    mut acquire: impl FnMut() -> io::Result<T>,
) -> AuthResultValue<T> {
    let deadline = Instant::now() + STALE;
    let mut retry = 0;
    let mut permission_retries = 0;
    loop {
        check_signal(signal)?;
        let result = acquire();
        check_signal(signal)?;
        let error = match result {
            Ok(item) => return Ok(item),
            Err(error) => error,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !is_retryable(&error, windows) {
            return Err(error.into());
        }
        if is_windows_eperm(&error, windows) {
            permission_retries += 1;
            if permission_retries > 5 {
                return Err(error.into());
            }
        }
        let base_ms = (10_u64 << retry.min(7)).min(1_000);
        retry += 1;
        let delay_ms = (base_ms as f64 * (1.0 + rand::random::<f64>())).round() as u64;
        race_with_abort_signal(
            async {
                tokio::time::sleep(Duration::from_millis(delay_ms).min(remaining)).await;
                Ok(())
            },
            signal,
        )
        .await?;
    }
}

fn is_retryable(error: &io::Error, windows: bool) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists || is_windows_eperm(error, windows)
}

fn is_windows_eperm(error: &io::Error, windows: bool) -> bool {
    windows && matches!(error.raw_os_error(), Some(5 | 303))
}

fn locked() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Lock file is already being held (ELOCKED)",
    )
}

fn compromised() -> AuthError {
    AuthError::new(
        AuthErrorKind::Io,
        "Auth storage lock was compromised (ECOMPROMISED)",
    )
}

fn mtime_ms(value: SystemTime) -> i128 {
    match value.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i128,
        Err(error) => -(error.duration().as_millis() as i128),
    }
}

fn set_mtime(path: &Path, stamp: SystemTime) -> io::Result<()> {
    fs::set_times(
        path,
        FileTimes::new().set_accessed(stamp).set_modified(stamp),
    )
}

fn rmdir(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn has_ownership(expected: &FileRevision, actual: &FileRevision) -> bool {
    expected.same_file(actual) && mtime_ms(expected.modified) == mtime_ms(actual.modified)
}

struct LockState {
    revision: FileRevision,
    second_precision: bool,
    last_update: Instant,
    compromised: bool,
}

pub(in crate::core) struct DirectoryLock {
    pub(super) auth_path: PathBuf,
    path: PathBuf,
    state: Arc<Mutex<LockState>>,
    updater: Option<JoinHandle<()>>,
}

impl DirectoryLock {
    fn try_acquire(path: &Path, stale: Duration) -> io::Result<Self> {
        Self::try_acquire_resolved(fs::canonicalize(path)?, stale)
    }

    fn try_acquire_resolved(auth_path: PathBuf, stale: Duration) -> io::Result<Self> {
        let mut name = auth_path.clone().into_os_string();
        name.push(".lock");
        let path = PathBuf::from(name);
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match file_revision(&path) {
                    Ok(revision) => {
                        let cutoff = SystemTime::now() - stale;
                        if mtime_ms(revision.modified) >= mtime_ms(cutoff) {
                            return Err(locked());
                        }
                        match file_revision(&path) {
                            Ok(current) if revision == current => rmdir(&path)?,
                            Ok(_) => return Err(locked()),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                fs::create_dir(&path).map_err(|error| {
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        locked()
                    } else {
                        error
                    }
                })?;
            }
            Err(error) => return Err(error),
        }
        let probe = now_rounded(true) + Duration::from_millis(5);
        let revision = set_mtime(&path, probe).and_then(|()| file_revision(&path));
        let revision = match revision {
            Ok(revision) => revision,
            Err(error) => {
                let _ = rmdir(&path);
                return Err(error);
            }
        };
        Ok(Self {
            auth_path,
            path,
            state: Arc::new(Mutex::new(LockState {
                second_precision: mtime_ms(revision.modified) % 1_000 == 0,
                revision,
                last_update: Instant::now(),
                compromised: false,
            })),
            updater: None,
        })
    }

    fn start_refreshing(&mut self) {
        let state = self.state.clone();
        let path = self.path.clone();
        let first_update = Instant::now() + UPDATE;
        self.updater = Some(tokio::spawn(async move {
            tokio::time::sleep_until(first_update).await;
            while let Some(delay) = refresh(&state, &path) {
                tokio::time::sleep(delay).await;
            }
        }));
    }

    pub(in crate::core) fn check(&self) -> AuthResultValue<()> {
        let state = self.state.lock();
        if state.compromised
            || !file_revision(&self.path)
                .is_ok_and(|revision| has_ownership(&state.revision, &revision))
        {
            return Err(compromised());
        }
        Ok(())
    }

    pub(in crate::core) fn release(mut self) -> io::Result<()> {
        self.unlock()
    }

    fn unlock(&mut self) -> io::Result<()> {
        if let Some(updater) = self.updater.take() {
            updater.abort();
        }
        let mut state = self.state.lock();
        if state.compromised {
            return Ok(());
        }
        state.compromised = true;
        match file_revision(&self.path) {
            Ok(revision) if has_ownership(&state.revision, &revision) => rmdir(&self.path),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.unlock();
    }
}

fn now_rounded(second_precision: bool) -> SystemTime {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let duration = if second_precision {
        Duration::from_secs(now.as_secs() + u64::from(now.subsec_nanos() > 0))
    } else {
        Duration::from_secs(now.as_secs()) + Duration::from_millis(u64::from(now.subsec_millis()))
    };
    UNIX_EPOCH + duration
}

fn refresh(state: &Mutex<LockState>, path: &Path) -> Option<Duration> {
    let mut state = state.lock();
    if state.compromised {
        return None;
    }
    let result = file_revision(path).and_then(|revision| {
        if !has_ownership(&state.revision, &revision) {
            return Ok(false);
        }
        set_mtime(path, now_rounded(state.second_precision))?;
        let revision = file_revision(path)?;
        if !state.revision.same_file(&revision) {
            return Ok(false);
        }
        state.revision = revision;
        Ok(true)
    });
    match result {
        Ok(true) => {
            state.last_update = Instant::now();
            Some(UPDATE)
        }
        Err(error)
            if error.kind() != io::ErrorKind::NotFound && state.last_update.elapsed() <= STALE =>
        {
            Some(RETRY_UPDATE)
        }
        _ => {
            state.compromised = true;
            None
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/internal/file_lock.rs"]
mod tests;
