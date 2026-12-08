//! Thread entry. One VM thread runs one script inside a fresh QuickJS runtime, relays tool calls
//! and output to the host, and reports the result. The host stops the thread when the script
//! settles, times out, or is aborted; the thread exists so that a spinning script never blocks
//! the host's runtime.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};

use futures::FutureExt;

use crate::runtime::protocol::{HostToWorkerMessage, VmStartData, WorkerToHostMessage};
use crate::runtime::vm::{StartVmOptions, start_vm};
use crate::types::WorkerExited;

/// Stack of a VM thread. QuickJS's own guard (`MAX_STACK_SIZE`) trips well before it.
pub(super) const VM_THREAD_STACK_BYTES: usize = 64 * 1024 * 1024;

pub enum Inbound {
    Result(HostToWorkerMessage),
    Stop,
}

pub struct VmHooks {
    pub post: Rc<dyn Fn(WorkerToHostMessage)>,
    pub should_interrupt: Box<dyn FnMut() -> bool>,
}

#[derive(Clone, Copy, Default)]
pub struct ThreadVmOptions {
    pub max_stack_size: Option<usize>,
    pub interrupt_budget: Option<u64>,
}

pub struct VmThread {
    pub inbox: Sender<Inbound>,
    pub interrupt: Arc<AtomicBool>,
    pub exited: WorkerExited,
}

/// Runs the VM on this thread until the inbox closes or says stop.
pub fn run_vm(
    data: VmStartData,
    options: ThreadVmOptions,
    inbox: &Receiver<Inbound>,
    hooks: VmHooks,
) {
    let post = hooks.post.clone();
    let started = start_vm(StartVmOptions {
        data,
        max_stack_size: options.max_stack_size,
        interrupt_budget: options.interrupt_budget,
        post: hooks.post,
        should_interrupt: hooks.should_interrupt,
    });
    match started {
        Ok(mut session) => {
            while let Ok(Inbound::Result(message)) = inbox.recv() {
                session.deliver(message);
            }
        }
        Err(error) => post(WorkerToHostMessage::Crash {
            message: error.to_string(),
        }),
    }
}

/// Starts a thread that runs one VM. `setup` runs on the new thread and builds the hooks, so they
/// need not be `Send`. `on_exit` runs when the thread ends, whether it finished or panicked.
pub fn spawn_vm_thread(
    data: VmStartData,
    options: ThreadVmOptions,
    interrupt: Arc<AtomicBool>,
    setup: impl FnOnce() -> VmHooks + Send + 'static,
    on_exit: impl FnOnce(Option<String>) + Send + 'static,
) -> std::io::Result<VmThread> {
    let (inbox, receiver) = channel();
    let (exited_sender, exited_receiver) = futures::channel::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("codemode-vm".to_owned())
        .stack_size(VM_THREAD_STACK_BYTES)
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_vm(data, options, &receiver, setup());
            }));
            let panic = outcome.err().map(|payload| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "the VM thread panicked".to_owned())
            });
            on_exit(panic);
            let _ = exited_sender.send(());
        })?;
    let exited: WorkerExited = async move {
        let _ = exited_receiver.await;
    }
    .boxed()
    .shared();
    Ok(VmThread {
        inbox,
        interrupt,
        exited,
    })
}
