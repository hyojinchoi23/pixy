//! Drives one QuickJS VM through one script, independent of the transport that connects it to the
//! host. The worker thread, the budgeted in-process launcher, and the remote server all run the VM
//! through this module, so the bridge between prelude and host exists once.
//!
//! Contract with the caller:
//! - `post` receives every message for the host, synchronously from inside VM callbacks. The
//!   caller must not re-enter the VM from `post` (no `deliver`, no dispose).
//! - `deliver` hands the VM a tool result and runs the script until it waits again.
//! - `should_interrupt` is polled by QuickJS while the script runs. Returning true throws an
//!   uncatchable error in the script; the VM then reports `crash` or a failed `done`.
//! - The VM never decides on its own when it is finished: after `done` or `crash` it stays alive
//!   until the caller drops the session.
//!
//! Deterministic mode (`data.deterministic`, used by `CodemodeSandboxBase::start`): a script must
//! make the same calls with the same arguments every time it runs with the same results, so a
//! host can replay it after a restart. The VM is otherwise deterministic, because it only runs
//! when the host delivers something and has no timers. What remains is fixed here:
//! - Time: `Date.now()` and `performance.now()` read virtual time, `started_at` and then the
//!   `now` of the result being processed, never going backwards.
//! - Randomness: `Math.random()` draws from QuickJS's own xorshift64* generator seeded from `seed`.
//! - Timezone: UTC, not the host's.
//! - Garbage collection: `WeakRef` and `FinalizationRegistry` are not available.
//! - Delivery order: results carry a `seq` and are applied strictly in that order, buffering early
//!   ones, because a transport may deliver them in another order than the host sent them.
//!
//! The VM reports `started` with its fingerprint before the script runs, and `idle` with the number
//! of calls issued after each drain, so the host can check a replay step by step.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::runtime::engine::{
    BridgeEvent, Engine, EngineCallbacks, EngineConfig, EngineError, EngineVm, HostClock,
    OutputKind, QuickJsEngine, QuickJsVm,
};
use crate::runtime::prelude_source::PRELUDE_SOURCE;
use crate::runtime::protocol::{HostToWorkerMessage, VmStartData, WorkerToHostMessage};
use crate::types::{CodemodeCallTarget, CodemodeDuring, CodemodeOutputItem};

/// The guard on QuickJS's own stack. Native frames are several times the size of the original wasm32 frames (512 KiB), and an unoptimized MSVC build needs the most, so the guard is 16 times the original on every platform to keep a catchable `RangeError` at the same recursion depth.
pub const MAX_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Bumped whenever this module or the prelude changes what a deterministic script observes, beyond what the
/// fingerprint's other parts (engine versions, prelude hash, limits) already capture.
const DETERMINISTIC_VERSION: u32 = 2;

pub struct StartVmOptions {
    pub data: VmStartData,
    pub max_stack_size: Option<usize>,
    pub interrupt_budget: Option<u64>,
    pub post: Rc<dyn Fn(WorkerToHostMessage)>,
    pub should_interrupt: Box<dyn FnMut() -> bool>,
}

/// FNV-1a over UTF-16 code units, as 8 hex digits: identifies the prelude in the fingerprint.
fn fnv1a(text: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for unit in text.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

struct Xorshift64Star {
    state: u64,
}

impl Xorshift64Star {
    /// The original VM's context creation draws once before the script runs, so one draw is
    /// dropped here: the same seed then gives the same values.
    fn new(seed: u32) -> Self {
        let mut generator = Self {
            state: u64::from(seed) + 1,
        };
        generator.next();
        generator
    }

    fn next(&mut self) -> f64 {
        let mut value = self.state;
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        self.state = value;
        let scrambled = value.wrapping_mul(0x2545_F491_4F6C_DD1D);
        f64::from_bits((0x3ffu64 << 52) | (scrambled >> 12)) - 1.0
    }
}

struct Shared {
    post: Rc<dyn Fn(WorkerToHostMessage)>,
    deterministic: bool,
    issued: Cell<u64>,
    current: Cell<u64>,
}

impl Shared {
    fn post(&self, message: WorkerToHostMessage) {
        (self.post)(message);
    }

    fn during(&self) -> Option<CodemodeDuring> {
        self.deterministic.then(|| CodemodeDuring {
            seq: self.current.get(),
            issued: self.issued.get(),
        })
    }

    fn on_bridge(&self, event: BridgeEvent) {
        match event {
            BridgeEvent::Call {
                id,
                global,
                name,
                args,
            } => {
                self.issued.set(self.issued.get() + 1);
                self.post(WorkerToHostMessage::Call {
                    id,
                    target: if global {
                        CodemodeCallTarget::Global
                    } else {
                        CodemodeCallTarget::Tool
                    },
                    name,
                    args,
                });
            }
            BridgeEvent::Output {
                kind,
                data,
                mime_type,
            } => {
                let item = match kind {
                    OutputKind::Image => CodemodeOutputItem::Image {
                        data,
                        mime_type: mime_type.unwrap_or_default(),
                    },
                    OutputKind::Console => CodemodeOutputItem::console(data),
                    OutputKind::Text => CodemodeOutputItem::text(data),
                };
                self.post(WorkerToHostMessage::Output { item });
            }
            BridgeEvent::DoneOk { value, writes } => {
                self.post(WorkerToHostMessage::Done {
                    ok: true,
                    value,
                    writes: Some(writes),
                    error: None,
                    during: self.during(),
                });
            }
            BridgeEvent::DoneErr { error } => {
                self.post(WorkerToHostMessage::Done {
                    ok: false,
                    value: None,
                    writes: None,
                    error: Some(error),
                    during: self.during(),
                });
            }
        }
    }
}

pub struct VmSession {
    shared: Rc<Shared>,
    vm: Box<dyn EngineVm>,
    clock: Option<Rc<Cell<f64>>>,
    next_seq: u64,
    early: BTreeMap<u64, HostToWorkerMessage>,
}

fn crash(error: &EngineError) -> WorkerToHostMessage {
    WorkerToHostMessage::Crash {
        message: error.to_string(),
    }
}

fn wall_clock_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn drain(vm: &mut dyn EngineVm) -> Result<(), EngineError> {
    vm.drain_jobs()?;
    vm.stalled()
}

fn run(vm: &mut dyn EngineVm, code: &str, shared: &Shared) -> Result<bool, EngineError> {
    match vm.run_script(code) {
        Ok(()) => Ok(true),
        Err(EngineError::Compile(exception)) => {
            let head = if exception.message.is_empty() {
                exception.name.clone()
            } else {
                format!("{}: {}", exception.name, exception.message)
            };
            let stack = exception.stack.as_deref().map(str::trim_end).unwrap_or("");
            let stack = if stack.is_empty() {
                head
            } else {
                format!("{head}\n{stack}")
            };
            shared.post(WorkerToHostMessage::Done {
                ok: false,
                value: None,
                writes: None,
                error: Some(
                    json!({ "name": exception.name, "message": exception.message, "stack": stack })
                        .to_string(),
                ),
                during: None,
            });
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(super) struct ReplVm {
    vm: QuickJsVm,
    shared: Rc<Shared>,
}

impl ReplVm {
    pub(super) fn new(
        memory_limit: Option<usize>,
        post: Rc<dyn Fn(WorkerToHostMessage)>,
        interrupt: Box<dyn FnMut() -> bool>,
        exhausted: Rc<Cell<bool>>,
    ) -> Result<Self, EngineError> {
        let shared = Rc::new(Shared {
            post,
            deterministic: false,
            issued: Cell::new(0),
            current: Cell::new(0),
        });
        let bridge = shared.clone();
        let origin = Instant::now();
        let vm = QuickJsVm::new_repl(
            EngineConfig {
                memory_limit,
                max_stack_size: MAX_STACK_SIZE,
                clock: HostClock {
                    now: Rc::new(wall_clock_ms),
                    elapsed: Rc::new(move || origin.elapsed().as_secs_f64() * 1000.0),
                    random: None,
                },
            },
            EngineCallbacks {
                bridge: Box::new(move |event| bridge.on_bridge(event)),
                interrupt,
            },
            exhausted,
        )?;
        Ok(Self { vm, shared })
    }

    pub(super) fn start(&mut self, data: VmStartData) -> Result<(), EngineError> {
        self.vm.begin_repl(
            PRELUDE_SOURCE,
            &serde_json::to_string(&data.tools).unwrap_or_else(|_| "[]".to_owned()),
            &serde_json::to_string(&data.globals).unwrap_or_else(|_| "[]".to_owned()),
            &serde_json::to_string(&data.store).unwrap_or_else(|_| "{}".to_owned()),
        )?;
        if run(&mut self.vm, &data.code, &self.shared)? {
            drain(&mut self.vm)?;
        }
        Ok(())
    }

    pub(super) fn deliver(&mut self, message: HostToWorkerMessage) -> Result<(), EngineError> {
        let HostToWorkerMessage::Result {
            id,
            ok,
            payload,
            properties,
            ..
        } = message;
        self.vm
            .settle(id, ok, payload.as_deref(), properties.as_deref())?;
        drain(&mut self.vm)
    }

    pub(super) fn drain_remaining_jobs(&mut self, stopped: impl Fn() -> bool) {
        while self.vm.has_pending_jobs() && !stopped() {
            let _ = self.vm.drain_jobs();
        }
    }
}

pub fn start_vm(options: StartVmOptions) -> Result<VmSession, EngineError> {
    start_vm_with(&QuickJsEngine, options)
}

pub fn start_vm_with(
    engine: &dyn Engine,
    options: StartVmOptions,
) -> Result<VmSession, EngineError> {
    let StartVmOptions {
        data,
        max_stack_size,
        interrupt_budget,
        post,
        should_interrupt,
    } = options;
    let max_stack_size = max_stack_size.unwrap_or(MAX_STACK_SIZE);
    let deterministic = data.deterministic;
    let started_at = deterministic.map_or(0.0, |deterministic| deterministic.started_at);
    let virtual_now = deterministic.map(|_| Rc::new(Cell::new(started_at)));
    let clock = match (&virtual_now, deterministic) {
        (Some(now), Some(deterministic)) => {
            let read = now.clone();
            let elapsed = now.clone();
            let mut random = Xorshift64Star::new(deterministic.seed);
            HostClock {
                now: Rc::new(move || read.get().round()),
                elapsed: Rc::new(move || elapsed.get() - started_at),
                random: Some(Rc::new(RefCell::new(Box::new(move || random.next())))),
            }
        }
        _ => {
            let origin = Instant::now();
            HostClock {
                now: Rc::new(wall_clock_ms),
                elapsed: Rc::new(move || origin.elapsed().as_secs_f64() * 1000.0),
                random: None,
            }
        }
    };
    let shared = Rc::new(Shared {
        post,
        deterministic: deterministic.is_some(),
        issued: Cell::new(0),
        current: Cell::new(0),
    });
    let bridge_shared = shared.clone();
    let mut vm = engine.create(
        EngineConfig {
            memory_limit: data.memory_limit_bytes,
            max_stack_size,
            clock,
        },
        EngineCallbacks {
            bridge: Box::new(move |event| bridge_shared.on_bridge(event)),
            interrupt: should_interrupt,
        },
    )?;
    let mut session_vm = || -> Result<(), EngineError> {
        let tools = serde_json::to_string(&data.tools).unwrap_or_else(|_| "[]".to_owned());
        let globals = serde_json::to_string(&data.globals).unwrap_or_else(|_| "[]".to_owned());
        let store = serde_json::to_string(&data.store).unwrap_or_else(|_| "{}".to_owned());
        vm.install_prelude(PRELUDE_SOURCE, &tools, &globals, &store)?;
        if deterministic.is_some() {
            let budget =
                interrupt_budget.map_or_else(|| "none".to_owned(), |budget| budget.to_string());
            let heap = data
                .memory_limit_bytes
                .map_or_else(|| "none".to_owned(), |bytes| bytes.to_string());
            shared.post(WorkerToHostMessage::Started {
                fingerprint: format!(
                    "{}, prelude {}, deterministic {DETERMINISTIC_VERSION}, stack {max_stack_size}, heap {heap}, budget {budget}",
                    engine.versions(),
                    fnv1a(PRELUDE_SOURCE),
                ),
            });
        }
        if !run(vm.as_mut(), &data.code, &shared)? {
            return Ok(());
        }
        drain(vm.as_mut())?;
        if deterministic.is_some() {
            shared.post(WorkerToHostMessage::Idle {
                seq: 0,
                issued: shared.issued.get(),
            });
        }
        Ok(())
    };
    if let Err(error) = session_vm() {
        shared.post(crash(&error));
    }
    Ok(VmSession {
        shared,
        vm,
        clock: virtual_now,
        next_seq: 1,
        early: BTreeMap::new(),
    })
}

impl VmSession {
    fn apply(&mut self, message: &HostToWorkerMessage) -> Result<(), EngineError> {
        let HostToWorkerMessage::Result {
            id,
            ok,
            payload,
            properties,
            ..
        } = message;
        self.vm
            .settle(*id, *ok, payload.as_deref(), properties.as_deref())?;
        drain(self.vm.as_mut())
    }

    pub fn deliver(&mut self, message: HostToWorkerMessage) {
        if let Err(error) = self.try_deliver(message) {
            self.shared.post(crash(&error));
        }
    }

    fn try_deliver(&mut self, message: HostToWorkerMessage) -> Result<(), EngineError> {
        let Some(clock) = self.clock.clone() else {
            return self.apply(&message);
        };
        let HostToWorkerMessage::Result { id, seq, .. } = &message;
        let id = *id;
        let seq = seq.unwrap_or(0);
        if seq < self.next_seq || self.early.contains_key(&seq) {
            return Err(EngineError::Failed(format!(
                "Error: Result {id} has sequence number {seq}, expected {} or later, once",
                self.next_seq
            )));
        }
        self.early.insert(seq, message);
        while let Some(next) = self.early.remove(&self.next_seq) {
            let HostToWorkerMessage::Result { now, .. } = &next;
            if let Some(now) = now.filter(|now| now.is_finite()) {
                clock.set(clock.get().max(now));
            }
            self.shared.current.set(self.next_seq);
            self.apply(&next)?;
            self.shared.post(WorkerToHostMessage::Idle {
                seq: self.next_seq,
                issued: self.shared.issued.get(),
            });
            self.next_seq += 1;
        }
        Ok(())
    }
}
