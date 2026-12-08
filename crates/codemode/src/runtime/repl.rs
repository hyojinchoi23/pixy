use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::runtime::execution::{
    CodemodeSandboxBase, CodemodeUsageError, VmChannel, VmEvents, VmLauncher,
};
use crate::runtime::protocol::{HostToWorkerMessage, VmStartData, WorkerToHostMessage};
use crate::runtime::vm::ReplVm;
use crate::runtime::worker::{Inbound, VM_THREAD_STACK_BYTES};
use crate::types::{AcquireWorker, CodemodeSandboxBaseOptions, ReleaseWorker};

#[derive(Clone, Default)]
pub struct CodemodeRepl {
    worker: Arc<Mutex<Option<Sender<Job>>>>,
}

impl CodemodeRepl {
    pub fn sandbox(
        &self,
        options: CodemodeSandboxBaseOptions,
        acquire: AcquireWorker,
    ) -> Result<CodemodeSandboxBase, CodemodeUsageError> {
        CodemodeSandboxBase::new(
            options,
            Arc::new(ReplLauncher {
                repl: self.clone(),
                acquire,
            }),
        )
    }
}

struct ReplLauncher {
    repl: CodemodeRepl,
    acquire: AcquireWorker,
}

struct Reservation(Option<ReleaseWorker>);

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            release();
        }
    }
}

struct Job {
    data: VmStartData,
    events: VmEvents,
    inbox: Receiver<Inbound>,
    interrupt: Arc<AtomicBool>,
    _reservation: Reservation,
}

struct ReplChannel {
    inbox: Sender<Inbound>,
    interrupt: Arc<AtomicBool>,
}

impl VmChannel for ReplChannel {
    fn post(&self, message: HostToWorkerMessage) {
        let _ = self.inbox.send(Inbound::Result(message));
    }

    fn stop(&self) -> BoxFuture<'static, ()> {
        self.interrupt.store(true, Ordering::Relaxed);
        let _ = self.inbox.send(Inbound::Stop);
        Box::pin(std::future::ready(()))
    }
}

impl VmLauncher for ReplLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Arc<dyn VmChannel>, String>> {
        let worker = self.repl.worker.clone();
        let acquire = self.acquire.clone();
        Box::pin(async move {
            let reservation = Reservation(Some(acquire()?));
            let mut worker = worker.lock();
            let sender = match &*worker {
                Some(sender) => sender,
                None => {
                    let (sender, receiver) = channel();
                    std::thread::Builder::new()
                        .name("codemode-repl".to_owned())
                        .stack_size(VM_THREAD_STACK_BYTES)
                        .spawn(move || run_repl_worker(receiver))
                        .map_err(|error| format!("Failed to start REPL worker: {error}"))?;
                    worker.insert(sender)
                }
            };
            let (inbox, receiver) = channel();
            let interrupt = Arc::new(AtomicBool::new(false));
            sender
                .send(Job {
                    data,
                    events,
                    inbox: receiver,
                    interrupt: interrupt.clone(),
                    _reservation: reservation,
                })
                .map_err(|_| "The REPL worker exited".to_owned())?;
            Ok(Arc::new(ReplChannel { inbox, interrupt }) as Arc<dyn VmChannel>)
        })
    }
}

struct ReplRun {
    events: VmEvents,
    interrupt: Arc<AtomicBool>,
    terminal: RefCell<Option<WorkerToHostMessage>>,
}

impl ReplRun {
    fn post(&self, message: WorkerToHostMessage) {
        if self.interrupt.load(Ordering::Relaxed) || self.terminal.borrow().is_some() {
            return;
        }
        if matches!(message, WorkerToHostMessage::Done { .. }) {
            self.terminal.replace(Some(message));
        } else {
            self.events.message(message);
        }
    }
}

fn run_repl_worker(inbox: Receiver<Job>) {
    let current: Rc<RefCell<Option<Rc<ReplRun>>>> = Rc::default();
    let exhausted = Rc::new(Cell::new(false));
    let mut vm = None;
    while let Ok(job) = inbox.recv() {
        let run = Rc::new(ReplRun {
            events: job.events,
            interrupt: job.interrupt,
            terminal: RefCell::default(),
        });
        current.replace(Some(run.clone()));
        exhausted.set(false);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if vm.is_none() {
                let output = current.clone();
                let interrupt = current.clone();
                let memory = exhausted.clone();
                vm = Some(ReplVm::new(
                    job.data.memory_limit_bytes,
                    Rc::new(move |message| {
                        if let Some(run) = output.borrow().as_ref() {
                            run.post(message);
                        }
                    }),
                    Box::new(move || {
                        memory.get()
                            || interrupt.borrow().as_ref().is_some_and(|run| {
                                run.interrupt.load(Ordering::Relaxed)
                                    || run.terminal.borrow().is_some()
                            })
                    }),
                    exhausted.clone(),
                )?);
            }
            let Some(vm) = vm.as_mut() else {
                unreachable!();
            };
            let mut result = vm.start(job.data);
            while result.is_ok() && run.terminal.borrow().is_none() && !exhausted.get() {
                match job.inbox.recv() {
                    Ok(Inbound::Result(message)) => result = vm.deliver(message),
                    _ => break,
                }
            }
            if run.terminal.borrow().is_some() && !exhausted.get() {
                vm.drain_remaining_jobs(|| {
                    exhausted.get() || run.interrupt.load(Ordering::Relaxed)
                });
            }
            result
        }));
        current.replace(None);
        let terminal = run.terminal.take();
        let error = if exhausted.get() {
            Some("JavaScript memory limit exceeded".to_owned())
        } else {
            match outcome {
                Err(_) => Some("The REPL worker panicked".to_owned()),
                Ok(Err(error)) if terminal.is_none() => Some(error.to_string()),
                _ => None,
            }
        };
        if error.is_some() || terminal.is_none() || run.interrupt.load(Ordering::Relaxed) {
            vm = None;
        }
        drop(job._reservation);
        if let Some(message) = error {
            run.events.message(WorkerToHostMessage::Crash { message });
        } else if let Some(message) = terminal {
            run.events.message(message);
        }
    }
}
