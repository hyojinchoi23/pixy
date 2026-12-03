use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::runtime::execution::{
    CodemodeSandboxBase, CodemodeUsageError, VmChannel, VmEvents, VmLauncher,
};
use crate::runtime::protocol::{HostToWorkerMessage, VmStartData};
use crate::runtime::worker::{Inbound, ThreadVmOptions, VmHooks, VmThread, spawn_vm_thread};
use crate::types::{
    AcquireWorker, CodemodeError, CodemodeErrorKind, CodemodeSandboxOptions, OnWorkerStarted,
};

/// Each execution gets its own VM thread and QuickJS runtime. A fresh thread per run keeps
/// termination simple: a runaway script, including one that only spins the job queue, is stopped
/// by the interrupt flag the VM polls and cannot poison a later run. Stopping sets the flag
/// without waiting for the thread to exit: a built-in that does not poll the flag can keep the
/// thread running after the script's result.
pub struct WorkerLauncher {
    acquire_worker: Option<AcquireWorker>,
    on_worker_started: Option<OnWorkerStarted>,
}

impl WorkerLauncher {
    pub fn new(options: &CodemodeSandboxOptions) -> Self {
        Self {
            acquire_worker: options.acquire_worker.clone(),
            on_worker_started: options.on_worker_started.clone(),
        }
    }
}

pub(crate) struct ThreadChannel {
    pub(crate) thread: Mutex<Option<VmThread>>,
}

impl ThreadChannel {
    pub(crate) fn new(thread: VmThread) -> Self {
        Self {
            thread: Mutex::new(Some(thread)),
        }
    }
}

impl VmChannel for ThreadChannel {
    fn post(&self, message: HostToWorkerMessage) {
        if let Some(thread) = self.thread.lock().as_ref() {
            let _ = thread.inbox.send(Inbound::Result(message));
        }
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        if let Some(thread) = self.thread.lock().as_ref() {
            thread.interrupt.store(true, Ordering::SeqCst);
            let _ = thread.inbox.send(Inbound::Stop);
        }
        Box::pin(std::future::ready(()))
    }
}

impl VmLauncher for WorkerLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Arc<dyn VmChannel>, String>> {
        let acquire_worker = self.acquire_worker.clone();
        let on_worker_started = self.on_worker_started.clone();
        Box::pin(async move {
            let release = match &acquire_worker {
                Some(acquire) => Some(acquire()?),
                None => None,
            };
            let release = Arc::new(Mutex::new(release));
            let interrupt = Arc::new(AtomicBool::new(false));
            let setup_interrupt = interrupt.clone();
            let setup_events = events.clone();
            let exit_events = events.clone();
            let exit_release = release.clone();
            let spawned = spawn_vm_thread(
                data,
                ThreadVmOptions::default(),
                interrupt,
                move || {
                    let post_events = setup_events;
                    VmHooks {
                        post: std::rc::Rc::new(move |message| post_events.message(message)),
                        should_interrupt: Box::new(move || setup_interrupt.load(Ordering::Relaxed)),
                    }
                },
                move |panic| {
                    let message = match panic {
                        Some(reason) => {
                            format!("Worker panicked before the script settled: {reason}")
                        }
                        None => "Worker exited before the script settled".to_owned(),
                    };
                    exit_events.failure(CodemodeError::new(CodemodeErrorKind::Sandbox, message));
                    if let Some(release) = exit_release.lock().take() {
                        release();
                    }
                },
            );
            let thread = match spawned {
                Ok(thread) => thread,
                Err(error) => {
                    if let Some(release) = release.lock().take() {
                        release();
                    }
                    return Err(format!("Failed to start worker: {error}"));
                }
            };
            let exited = thread.exited.clone();
            let channel = Arc::new(ThreadChannel::new(thread));
            if let Some(on_started) = &on_worker_started
                && let Err(message) = on_started(exited)
            {
                channel.stop().await;
                return Err(message);
            }
            Ok(channel as Arc<dyn VmChannel>)
        })
    }
}

/// Runs JavaScript in a QuickJS VM on a thread of its own. The thread keeps script execution off
/// the host's runtime: QuickJS runs synchronously, so a spinning script on a runtime thread
/// would block it. See `InlineCodemodeSandbox` and `RemoteCodemodeSandbox` for the variants with
/// an interrupt budget and for an exchange with another isolate.
#[derive(Clone)]
pub struct CodemodeSandbox {
    base: CodemodeSandboxBase,
}

impl CodemodeSandbox {
    pub fn new(options: CodemodeSandboxOptions) -> Result<Self, CodemodeUsageError> {
        let launcher = Arc::new(WorkerLauncher::new(&options));
        Ok(Self {
            base: CodemodeSandboxBase::new(options.base, launcher)?,
        })
    }
}

impl std::ops::Deref for CodemodeSandbox {
    type Target = CodemodeSandboxBase;

    fn deref(&self) -> &CodemodeSandboxBase {
        &self.base
    }
}
