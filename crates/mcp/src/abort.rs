use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio_util::sync::CancellationToken;

pub type Dispose = Box<dyn FnOnce() + Send + Sync>;

pub const DEFAULT_ABORT_REASON: &str = "This operation was aborted";

type AbortCallback = Box<dyn FnOnce(String) + Send>;

struct AbortInner {
    reason: Option<String>,
    next_id: u64,
    listeners: Vec<(u64, AbortCallback)>,
    cleanups: Vec<Dispose>,
}

struct AbortState {
    token: CancellationToken,
    inner: Mutex<AbortInner>,
}

impl Drop for AbortState {
    fn drop(&mut self) {
        let cleanups = std::mem::take(
            &mut self
                .inner
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cleanups,
        );
        for cleanup in cleanups {
            cleanup();
        }
    }
}

fn lock(state: &AbortState) -> MutexGuard<'_, AbortInner> {
    state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Read side of an abort: observers see whether and why the work was aborted.
#[derive(Clone)]
pub struct AbortSignal(Arc<AbortState>);

/// Write side of an abort; every clone controls the same signal.
#[derive(Clone)]
pub struct AbortController(AbortSignal);

impl Default for AbortController {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortController {
    pub fn new() -> Self {
        Self(AbortSignal(Arc::new(AbortState {
            token: CancellationToken::new(),
            inner: Mutex::new(AbortInner {
                reason: None,
                next_id: 0,
                listeners: Vec::new(),
                cleanups: Vec::new(),
            }),
        })))
    }

    pub fn signal(&self) -> AbortSignal {
        self.0.clone()
    }

    pub fn abort(&self) {
        self.abort_with_reason(DEFAULT_ABORT_REASON);
    }

    pub fn abort_with_reason(&self, reason: impl Into<String>) {
        let state = &self.0.0;
        let (listeners, cleanups) = {
            let mut inner = lock(state);
            if state.token.is_cancelled() {
                return;
            }
            inner.reason = Some(reason.into());
            state.token.cancel();
            (
                std::mem::take(&mut inner.listeners),
                std::mem::take(&mut inner.cleanups),
            )
        };
        let reason = self.0.reason().unwrap_or_default();
        for (_, listener) in listeners {
            listener(reason.clone());
        }
        for cleanup in cleanups {
            cleanup();
        }
    }
}

impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AbortSignal")
            .field("aborted", &self.is_aborted())
            .finish()
    }
}

impl AbortSignal {
    pub fn is_aborted(&self) -> bool {
        self.0.token.is_cancelled()
    }

    pub fn reason(&self) -> Option<String> {
        lock(&self.0).reason.clone()
    }

    pub fn cancelled(&self) -> impl Future<Output = ()> + Send + 'static {
        let state = self.0.clone();
        async move {
            state.token.cancelled().await;
        }
    }

    /// Runs `callback` once when the signal is aborted. Does nothing for a signal that already was.
    pub fn on_abort(&self, callback: impl FnOnce(String) + Send + 'static) -> Dispose {
        let id = {
            let mut inner = lock(&self.0);
            if self.0.token.is_cancelled() {
                return Box::new(|| {});
            }
            let id = inner.next_id;
            inner.next_id += 1;
            inner.listeners.push((id, Box::new(callback)));
            id
        };
        let state = self.0.clone();
        Box::new(move || {
            lock(&state).listeners.retain(|(entry, _)| *entry != id);
        })
    }
}

impl AbortSignal {
    /// A signal aborted as soon as any of `signals` is.
    pub fn any(signals: &[AbortSignal]) -> AbortSignal {
        let controller = AbortController::new();
        if let Some(aborted) = signals.iter().find(|signal| signal.is_aborted()) {
            controller.abort_with_reason(aborted.reason().unwrap_or_default());
            return controller.signal();
        }
        let child = controller.signal();
        let mut cleanups = Vec::new();
        for signal in signals {
            let target = Arc::downgrade(&child.0);
            cleanups.push(signal.on_abort(move |reason| {
                if let Some(state) = target.upgrade() {
                    AbortController(AbortSignal(state)).abort_with_reason(reason);
                }
            }));
        }
        lock(&child.0).cleanups = cleanups;
        if let Some(aborted) = signals.iter().find(|signal| signal.is_aborted()) {
            controller.abort_with_reason(aborted.reason().unwrap_or_default());
        }
        child
    }
}
