//! A VM with an interrupt budget, for the portable entry and for the server side of
//! `RemoteCodemodeSandbox`.
//!
//! The original runs this VM on the calling thread, where QuickJS blocks the host's event loop and
//! the deadline timer cannot fire, so it counts QuickJS's interrupt polls across the whole
//! execution and interrupts the script once the count passes the budget. The execution then fails
//! with `kind: "timeout"`. The Rust port keeps the budget with the same meaning but runs the VM on
//! a thread of its own, because a native QuickJS on a Tokio worker would stall every task on it.
//!
//! Once the VM reports `done` or `crash`, the result is decided, so the VM is interrupted at the
//! next poll instead of running on until the host stops it.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::BoxFuture;

use crate::runtime::execution::{
    CodemodeSandboxBase, CodemodeUsageError, VmChannel, VmEvents, VmLauncher,
};
use crate::runtime::host::ThreadChannel;
use crate::runtime::protocol::{VmStartData, WorkerToHostMessage};
use crate::runtime::worker::{ThreadVmOptions, VmHooks, spawn_vm_thread};
use crate::types::{CodemodeError, CodemodeErrorKind, CodemodeSandboxBaseOptions};

pub const DEFAULT_INTERRUPT_BUDGET: u64 = 100_000;

/// Allows recursion several thousand calls deep on every platform; the VM thread has a stack of its own, so no host stack is at risk.
pub const INLINE_MAX_STACK_SIZE: usize = 8 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct InlineCodemodeSandboxOptions {
    pub base: CodemodeSandboxBaseOptions,
    /// Interrupt polls an execution may use before it fails with `kind: "timeout"`. The only limit on
    /// a script that computes without awaiting a tool. Default: [`DEFAULT_INTERRUPT_BUDGET`].
    pub interrupt_budget: Option<u64>,
}

pub struct InlineLauncher {
    interrupt_budget: u64,
}

pub fn inline_launcher(interrupt_budget: Option<u64>) -> InlineLauncher {
    InlineLauncher {
        interrupt_budget: interrupt_budget.unwrap_or(DEFAULT_INTERRUPT_BUDGET),
    }
}

impl VmLauncher for InlineLauncher {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Arc<dyn VmChannel>, String>> {
        let budget = self.interrupt_budget;
        Box::pin(async move {
            let stopped = Arc::new(AtomicBool::new(false));
            let setup_stopped = stopped.clone();
            let setup_events = events.clone();
            let thread = spawn_vm_thread(
                data,
                ThreadVmOptions {
                    max_stack_size: Some(INLINE_MAX_STACK_SIZE),
                    interrupt_budget: Some(budget),
                },
                stopped,
                move || {
                    let settled = Rc::new(Cell::new(false));
                    let exhausted = Rc::new(Cell::new(false));
                    let polls = Rc::new(Cell::new(0u64));
                    let interrupt_settled = settled.clone();
                    let interrupt_exhausted = exhausted.clone();
                    let post_events = setup_events;
                    let post_stopped = setup_stopped.clone();
                    VmHooks {
                        post: Rc::new(move |message| {
                            let terminal = matches!(
                                message,
                                WorkerToHostMessage::Done { .. }
                                    | WorkerToHostMessage::Crash { .. }
                            );
                            if terminal && settled.get() {
                                return;
                            }
                            if terminal {
                                settled.set(true);
                            }
                            if post_stopped.load(Ordering::Relaxed) {
                                return;
                            }
                            if exhausted.get() && terminal {
                                post_events.failure(CodemodeError::new(
                                    CodemodeErrorKind::Timeout,
                                    format!("Execution exceeded its interrupt budget of {budget}"),
                                ));
                                return;
                            }
                            post_events.message(message);
                        }),
                        should_interrupt: Box::new(move || {
                            if setup_stopped.load(Ordering::Relaxed)
                                || interrupt_settled.get()
                                || interrupt_exhausted.get()
                            {
                                return true;
                            }
                            polls.set(polls.get() + 1);
                            if polls.get() <= budget {
                                return false;
                            }
                            interrupt_exhausted.set(true);
                            true
                        }),
                    }
                },
                |_panic| {},
            )
            .map_err(|error| format!("Failed to start worker: {error}"))?;
            Ok(Arc::new(ThreadChannel::new(thread)) as Arc<dyn VmChannel>)
        })
    }
}

/// Runs each execution's QuickJS VM with an interrupt budget. A script that computes without
/// awaiting a tool fails with `kind: "timeout"` once it has used up the budget, whatever the
/// deadline says.
#[derive(Clone)]
pub struct InlineCodemodeSandbox {
    base: CodemodeSandboxBase,
}

impl InlineCodemodeSandbox {
    pub fn new(options: InlineCodemodeSandboxOptions) -> Result<Self, CodemodeUsageError> {
        let launcher = Arc::new(inline_launcher(options.interrupt_budget));
        Ok(Self {
            base: CodemodeSandboxBase::new(options.base, launcher)?,
        })
    }
}

impl std::ops::Deref for InlineCodemodeSandbox {
    type Target = CodemodeSandboxBase;

    fn deref(&self) -> &CodemodeSandboxBase {
        &self.base
    }
}
