//! Host side of an execution, shared by every place a VM can run.
//!
//! The host owns everything the script must not influence: the tool table, call records, output,
//! the deadline, the caller's abort signal, and the decoding of what the VM reports. The VM itself
//! runs somewhere a [`VmLauncher`] decides: a thread of its own (`CodemodeSandbox`), a budgeted
//! thread (`InlineCodemodeSandbox`), or another isolate reached over an exchange
//! (`RemoteCodemodeSandbox`). The two sides only exchange the messages in `protocol`, so the
//! launchers differ in transport and termination, not in behavior.
//!
//! Lifecycle of one execution:
//! 1. Construction arms the deadline and abort listener, then asks the launcher for a channel.
//! 2. Messages from the VM arrive through [`VmEvents`]; tool calls run here and their results go
//!    back through [`VmChannel::post`]. Replies produced before the launcher has returned its
//!    channel are queued and flushed when it arrives.
//! 3. The first terminal event wins: `done`, `crash`, a launcher failure, the deadline, or an
//!    abort. `finish` aborts pending tool calls, asks the channel to stop, and resolves the result
//!    once that request completes. A worker or remote VM may exit later. Later events are ignored.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::identifier::to_codemode_identifier;
use crate::js_text::{is_identifier, json_stringify, string_literal};
use crate::runtime::protocol::{
    HostToWorkerMessage, VmGlobal, VmStartData, VmTool, WorkerToHostMessage,
};
use crate::types::{
    AbortController, AbortSignal, CodemodeCall, CodemodeCallStatus, CodemodeCallTarget,
    CodemodeDeclaredGlobal, CodemodeDeclaredTool, CodemodeDuring, CodemodeError, CodemodeErrorKind,
    CodemodeExecuteOptions, CodemodeHostCall, CodemodeOutcome, CodemodeOutputItem, CodemodeResult,
    CodemodeRunOptions, CodemodeSandboxBaseOptions, CodemodeStoreWrites, CodemodeTool,
    CodemodeToolContext, OnCall, OnIdle, OnStarted,
};

const DEFAULT_TIMEOUT_MS: f64 = 300_000.0;
const RESERVED_GLOBALS: [&str; 9] = [
    "tools",
    "ALL_TOOLS",
    "console",
    "text",
    "image",
    "exit",
    "globalThis",
    "store",
    "load",
];

/// A call that breaks the contract of the sandbox API, such as a duplicate tool name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodemodeUsageError {
    pub message: String,
}

impl CodemodeUsageError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CodemodeUsageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodemodeUsageError {}

/// The host's handle on a running VM.
pub trait VmChannel: Send + Sync {
    fn post(&self, message: HostToWorkerMessage);
    /// Requests VM shutdown. Called once; may resolve before a worker or remote VM actually exits.
    fn stop(&self) -> BoxFuture<'static, ()>;
}

/// Starts a VM for one execution. Failures become `sandbox` errors with the failure's message.
/// The VM may start reporting messages before the returned future settles.
pub trait VmLauncher: Send + Sync {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Arc<dyn VmChannel>, String>>;
}

/// Callbacks a launcher uses to report what its VM does.
pub trait VmEventSink: Send + Sync {
    fn message(&self, message: WorkerToHostMessage);

    /// A message that may be malformed. Validated here, so launchers can pass through anything they receive.
    fn raw_message(&self, message: Value);

    /// The VM failed or stopped outside the bridge, for example a worker exit or a remote error.
    fn failure(&self, error: CodemodeError);
}

pub type VmEvents = Arc<dyn VmEventSink>;

struct ExecutionEvents {
    execution: Arc<Execution>,
}

impl VmEventSink for ExecutionEvents {
    fn message(&self, message: WorkerToHostMessage) {
        self.execution.receive(Ok(message));
    }

    fn raw_message(&self, message: Value) {
        let decoded = serde_json::from_value::<WorkerToHostMessage>(message)
            .map_err(|_| HostFailure::Bridge("unknown message from the worker".to_owned()));
        self.execution.receive(decoded);
    }

    fn failure(&self, error: CodemodeError) {
        self.execution.finish(Some(error), None, None, None);
    }
}

enum HostFailure {
    Bridge(String),
    Other(String),
}

pub fn error_message(error: &dyn fmt::Display) -> String {
    error.to_string()
}

fn serialize_store(store: Option<&Map<String, Value>>) -> IndexMap<String, String> {
    store
        .map(|store| {
            store
                .iter()
                .map(|(key, value)| (key.clone(), json_stringify(value)))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_bridge_json(json: &str, what: &str) -> Result<Value, HostFailure> {
    serde_json::from_str(json).map_err(|_| HostFailure::Bridge(format!("{what} is not valid JSON")))
}

fn parse_store_writes(json: &str) -> Result<CodemodeStoreWrites, HostFailure> {
    let Value::Array(entries) = parse_bridge_json(json, "store writes")? else {
        return Err(HostFailure::Bridge(
            "store writes are not an array".to_owned(),
        ));
    };
    let mut writes = CodemodeStoreWrites::default();
    for entry in entries {
        let malformed = || HostFailure::Bridge("store writes contain a malformed entry".to_owned());
        let Value::Array(parts) = entry else {
            return Err(malformed());
        };
        let Some(Value::String(key)) = parts.first() else {
            return Err(malformed());
        };
        match parts.len() {
            1 => writes.delete.push(key.clone()),
            2 => {
                let Value::String(json) = &parts[1] else {
                    return Err(malformed());
                };
                let value =
                    parse_bridge_json(json, &format!("store value for {}", string_literal(key)))?;
                writes.set.insert(key.clone(), value);
            }
            _ => return Err(malformed()),
        }
    }
    Ok(writes)
}

fn parse_script_error(json: &str) -> Result<CodemodeError, HostFailure> {
    let parsed = parse_bridge_json(json, "script error")?;
    let fields = match parsed {
        Value::Object(fields) => fields,
        Value::Array(_) => {
            return Err(HostFailure::Bridge("script error is malformed".to_owned()));
        }
        _ => {
            return Err(HostFailure::Bridge(
                "script error is not an object".to_owned(),
            ));
        }
    };
    let optional_text = |key: &str| match fields.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(HostFailure::Bridge("script error is malformed".to_owned())),
    };
    let Some(Value::String(message)) = fields.get("message") else {
        return Err(HostFailure::Bridge("script error is malformed".to_owned()));
    };
    Ok(CodemodeError {
        kind: CodemodeErrorKind::Script,
        name: optional_text("name")?,
        message: message.clone(),
        stack: optional_text("stack")?,
    })
}

struct PendingCall {
    record: Option<usize>,
    started_at: Instant,
    controller: AbortController,
}

/// Checks global names: identifiers or `namespace.member`, not shadowing a built-in global or each other.
fn check_globals(globals: &[CodemodeDeclaredGlobal]) -> Result<(), CodemodeUsageError> {
    let mut names: HashSet<&str> = HashSet::new();
    let mut namespaces: Vec<&str> = Vec::new();
    for global in globals {
        let parts: Vec<&str> = global.name.split('.').collect();
        if parts.len() > 2
            || !parts.iter().all(|part| is_identifier(part))
            || RESERVED_GLOBALS.contains(&parts[0])
        {
            return Err(CodemodeUsageError::new(format!(
                "Invalid global name \"{}\"",
                global.name
            )));
        }
        if !names.insert(&global.name) {
            return Err(CodemodeUsageError::new(format!(
                "Global \"{}\" is already registered",
                global.name
            )));
        }
        if parts.len() == 2 {
            namespaces.push(parts[0]);
        }
    }
    for name in namespaces {
        if names.contains(name) {
            return Err(CodemodeUsageError::new(format!(
                "Global \"{name}\" conflicts with the namespace \"{name}\""
            )));
        }
    }
    Ok(())
}

#[derive(Clone)]
struct Control {
    on_started: Option<OnStarted>,
    on_call: OnCall,
    on_idle: Option<OnIdle>,
}

struct Executors {
    tools: HashMap<String, CodemodeTool>,
    globals: HashMap<String, CodemodeTool>,
}

struct ExecutionOptions {
    code: String,
    tools: Vec<CodemodeDeclaredTool>,
    globals: Vec<CodemodeDeclaredGlobal>,
    executors: Executors,
    timeout_ms: f64,
    signal: Option<AbortSignal>,
    memory_limit_bytes: Option<usize>,
    store: IndexMap<String, String>,
    deterministic: Option<(f64, u32)>,
    control: Option<Control>,
    launcher: Arc<dyn VmLauncher>,
    handle: Handle,
}

struct Inner {
    channel: Option<Arc<dyn VmChannel>>,
    unsent: Vec<HostToWorkerMessage>,
    delivered: HashSet<u64>,
    output: Vec<CodemodeOutputItem>,
    calls: Vec<CodemodeCall>,
    pending: HashMap<u32, PendingCall>,
    finished: bool,
    timer: Option<JoinHandle<()>>,
    abort_listener: Option<JoinHandle<()>>,
    result: Option<oneshot::Sender<CodemodeResult>>,
}

/// One script run in its own VM.
pub struct Execution {
    inner: Mutex<Inner>,
    handle: Handle,
    executors: Executors,
    control: Option<Control>,
    signal: Option<AbortSignal>,
}

pub type ResultFuture = Shared<BoxFuture<'static, CodemodeResult>>;

fn interrupted_result() -> CodemodeResult {
    CodemodeResult::failure(
        CodemodeError::new(
            CodemodeErrorKind::Sandbox,
            "The execution ended without a result",
        ),
        Vec::new(),
        Vec::new(),
        None,
    )
}

impl Execution {
    fn new(options: ExecutionOptions) -> (Arc<Self>, ResultFuture) {
        let (sender, receiver) = oneshot::channel();
        let result: ResultFuture =
            async move { receiver.await.unwrap_or_else(|_| interrupted_result()) }
                .boxed()
                .shared();
        let execution = Arc::new(Self {
            inner: Mutex::new(Inner {
                channel: None,
                unsent: Vec::new(),
                delivered: HashSet::new(),
                output: Vec::new(),
                calls: Vec::new(),
                pending: HashMap::new(),
                finished: false,
                timer: None,
                abort_listener: None,
                result: Some(sender),
            }),
            handle: options.handle.clone(),
            executors: options.executors,
            control: options.control,
            signal: options.signal.clone(),
        });

        if options.timeout_ms.is_finite() {
            let timeout_ms = options.timeout_ms;
            let delay = Duration::from_secs_f64((timeout_ms.max(0.0) / 1000.0).min(1.0e9));
            let target = execution.clone();
            let timer = options.handle.spawn(async move {
                tokio::time::sleep(delay).await;
                target.finish(
                    Some(CodemodeError::new(
                        CodemodeErrorKind::Timeout,
                        format!(
                            "Execution timed out after {} ms",
                            crate::js_text::js_number(timeout_ms)
                        ),
                    )),
                    None,
                    None,
                    None,
                );
            });
            execution.inner.lock().timer = Some(timer);
        }

        if let Some(signal) = options.signal {
            if signal.aborted() {
                execution.on_abort();
            } else {
                let target = execution.clone();
                let listener = options.handle.spawn(async move {
                    signal.cancelled().await;
                    target.on_abort();
                });
                execution.inner.lock().abort_listener = Some(listener);
            }
        }
        if execution.inner.lock().finished {
            return (execution, result);
        }

        let data = VmStartData {
            code: options.code,
            tools: options
                .tools
                .iter()
                .map(|tool| VmTool {
                    name: tool.name.clone(),
                    js_name: tool
                        .js_name
                        .clone()
                        .unwrap_or_else(|| to_codemode_identifier(&tool.name)),
                    description: tool.description.clone().unwrap_or_default(),
                    return_text: execution
                        .executors
                        .tools
                        .get(&tool.name)
                        .is_some_and(|tool| tool.return_text),
                })
                .collect(),
            globals: options
                .globals
                .iter()
                .map(|global| VmGlobal {
                    name: global.name.clone(),
                    spread: global.spread,
                })
                .collect(),
            memory_limit_bytes: options.memory_limit_bytes,
            store: options.store,
            deterministic: options.deterministic.map(|(started_at, seed)| {
                crate::runtime::protocol::VmDeterministic { started_at, seed }
            }),
        };
        let events: VmEvents = Arc::new(ExecutionEvents {
            execution: execution.clone(),
        });
        let target = execution.clone();
        let launcher = options.launcher;
        options.handle.spawn(async move {
            match launcher.launch(data, events).await {
                Ok(channel) => {
                    let unsent = {
                        let mut inner = target.inner.lock();
                        if inner.finished {
                            None
                        } else {
                            inner.channel = Some(channel.clone());
                            Some(std::mem::take(&mut inner.unsent))
                        }
                    };
                    let Some(unsent) = unsent else {
                        channel.stop().await;
                        return;
                    };
                    for message in unsent {
                        channel.post(message);
                    }
                }
                Err(message) => {
                    target.finish(
                        Some(CodemodeError::new(CodemodeErrorKind::Sandbox, message)),
                        None,
                        None,
                        None,
                    );
                }
            }
        });
        (execution, result)
    }

    pub fn is_finished(&self) -> bool {
        self.inner.lock().finished
    }

    /// `CodemodeRun::deliver`.
    pub fn deliver(
        &self,
        seq: u64,
        now: f64,
        id: u32,
        outcome: CodemodeOutcome,
    ) -> Result<(), CodemodeUsageError> {
        let mut inner = self.inner.lock();
        if inner.finished {
            return Ok(());
        }
        if !now.is_finite() {
            return Err(CodemodeUsageError::new(format!(
                "The clock value of result {seq} is not a finite number"
            )));
        }
        if seq < 1 || inner.delivered.contains(&seq) {
            return Err(CodemodeUsageError::new(format!(
                "Result number {seq} is not a positive integer used once"
            )));
        }
        if !inner.pending.contains_key(&id) {
            return Err(CodemodeUsageError::new(format!(
                "Call {id} is not waiting for a result"
            )));
        }
        let (ok, payload, properties) = match &outcome {
            CodemodeOutcome::Ok { value } => (true, value.as_ref().map(json_stringify), None),
            CodemodeOutcome::Err {
                message,
                properties,
            } => {
                if let Some(properties) = properties
                    && !properties.is_object()
                {
                    return Err(CodemodeUsageError::new(format!(
                        "The properties of result {seq} are not an object"
                    )));
                }
                (
                    false,
                    Some(message.clone()),
                    properties.as_ref().map(json_stringify),
                )
            }
        };
        inner.delivered.insert(seq);
        if let Some(pending) = inner.pending.remove(&id)
            && let Some(index) = pending.record
        {
            let record = &mut inner.calls[index];
            record.status = if ok {
                CodemodeCallStatus::Ok
            } else {
                CodemodeCallStatus::Error
            };
            record.duration_ms = pending.started_at.elapsed().as_secs_f64() * 1000.0;
        }
        drop(inner);
        self.post(HostToWorkerMessage::Result {
            id,
            ok,
            payload,
            seq: Some(seq),
            now: Some(now),
            properties,
        });
        Ok(())
    }

    pub fn abort(self: &Arc<Self>, message: &str, result: ResultFuture) -> ResultFuture {
        self.finish(
            Some(CodemodeError::new(CodemodeErrorKind::Aborted, message)),
            None,
            None,
            None,
        );
        result
    }

    fn on_abort(self: &Arc<Self>) {
        let message = self
            .signal
            .as_ref()
            .and_then(AbortSignal::reason)
            .unwrap_or_else(|| "Execution aborted".to_owned());
        self.finish(
            Some(CodemodeError::new(CodemodeErrorKind::Aborted, message)),
            None,
            None,
            None,
        );
    }

    fn post(&self, message: HostToWorkerMessage) {
        let channel = {
            let mut inner = self.inner.lock();
            match &inner.channel {
                Some(channel) => channel.clone(),
                None => {
                    inner.unsent.push(message);
                    return;
                }
            }
        };
        channel.post(message);
    }

    /// An exception here would escape into the launcher's transport and leave the execution unsettled.
    fn receive(self: &Arc<Self>, message: Result<WorkerToHostMessage, HostFailure>) {
        let _entered = self.handle.enter();
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| match message {
            Ok(message) => self.handle_message(message),
            Err(failure) => Err(failure),
        }));
        let failure = match outcome {
            Ok(Ok(())) => return,
            Ok(Err(failure)) => failure,
            Err(_) => HostFailure::Other("a host callback panicked".to_owned()),
        };
        let message = match failure {
            HostFailure::Bridge(reason) => format!(
                "Sandbox bridge broken: {reason}. The script may have modified built-ins such as a prototype's toJSON."
            ),
            HostFailure::Other(reason) => format!("Sandbox host failed: {reason}"),
        };
        self.finish(
            Some(CodemodeError::new(CodemodeErrorKind::Sandbox, message)),
            None,
            None,
            None,
        );
    }

    fn handle_message(self: &Arc<Self>, message: WorkerToHostMessage) -> Result<(), HostFailure> {
        if self.inner.lock().finished {
            return Ok(());
        }
        match message {
            WorkerToHostMessage::Output { item } => self.inner.lock().output.push(item),
            WorkerToHostMessage::Call {
                id,
                target,
                name,
                args,
            } => {
                if self.inner.lock().pending.contains_key(&id) {
                    return Err(HostFailure::Bridge(format!("duplicate call id {id}")));
                }
                match &self.control {
                    Some(control) => self.forward_call(id, target, name, args, control)?,
                    None => self.handle_call(id, target, name, args),
                }
            }
            WorkerToHostMessage::Started { fingerprint } => {
                if let Some(on_started) = self.control.as_ref().and_then(|c| c.on_started.as_ref())
                {
                    on_started(fingerprint);
                }
            }
            WorkerToHostMessage::Idle { seq, issued } => {
                if let Some(on_idle) = self.control.as_ref().and_then(|c| c.on_idle.as_ref()) {
                    on_idle(seq, issued);
                }
            }
            WorkerToHostMessage::Done {
                ok,
                value,
                writes,
                error,
                during,
            } => self.handle_done(ok, value, writes, error, during)?,
            WorkerToHostMessage::Crash { message } => self.finish(
                Some(CodemodeError::new(CodemodeErrorKind::Sandbox, message)),
                None,
                None,
                None,
            ),
        }
        Ok(())
    }

    fn handle_done(
        self: &Arc<Self>,
        ok: bool,
        value: Option<String>,
        writes: Option<String>,
        error: Option<String>,
        during: Option<CodemodeDuring>,
    ) -> Result<(), HostFailure> {
        if !ok {
            let error = parse_script_error(&error.unwrap_or_default())?;
            self.finish(Some(error), None, None, during);
            return Ok(());
        }
        let value = match value {
            None => None,
            Some(json) => Some(parse_bridge_json(&json, "return value")?),
        };
        let writes = parse_store_writes(&writes.unwrap_or_default())?;
        self.finish(None, value, Some(writes), during);
        Ok(())
    }

    /// A host-controlled run: record the call and hand it to the caller, which answers with `deliver`.
    fn forward_call(
        self: &Arc<Self>,
        id: u32,
        target: CodemodeCallTarget,
        name: String,
        args: Option<String>,
        control: &Control,
    ) -> Result<(), HostFailure> {
        let args = match args {
            None => None,
            Some(json) => Some(parse_bridge_json(&json, "call arguments")?),
        };
        {
            let mut inner = self.inner.lock();
            let record = (target == CodemodeCallTarget::Tool).then(|| {
                inner.calls.push(CodemodeCall {
                    name: name.clone(),
                    status: CodemodeCallStatus::Cancelled,
                    duration_ms: 0.0,
                });
                inner.calls.len() - 1
            });
            inner.pending.insert(
                id,
                PendingCall {
                    record,
                    started_at: Instant::now(),
                    controller: AbortController::new(),
                },
            );
        }
        (control.on_call)(CodemodeHostCall {
            id,
            target,
            name,
            args,
        });
        Ok(())
    }

    fn handle_call(
        self: &Arc<Self>,
        id: u32,
        target: CodemodeCallTarget,
        name: String,
        args: Option<String>,
    ) {
        let is_tool = target == CodemodeCallTarget::Tool;
        let controller = AbortController::new();
        let signal = controller.signal();
        let started_at = Instant::now();
        let call_index = {
            let mut inner = self.inner.lock();
            let record = is_tool.then(|| {
                inner.calls.push(CodemodeCall {
                    name: name.clone(),
                    status: CodemodeCallStatus::Cancelled,
                    duration_ms: 0.0,
                });
                inner.calls.len() - 1
            });
            inner.pending.insert(
                id,
                PendingCall {
                    record,
                    started_at,
                    controller,
                },
            );
            record
        };

        let executors = if is_tool {
            &self.executors.tools
        } else {
            &self.executors.globals
        };
        let tool = executors.get(&name);
        let return_text = tool.filter(|tool| tool.return_text).map(|_| Arc::default());
        let on_error = tool.and_then(|tool| tool.on_error.clone());
        let prepared: Result<crate::types::ToolFuture, String> = match tool {
            None => Err(format!(
                "Unknown {} \"{name}\"",
                if is_tool { "tool" } else { "global" }
            )),
            Some(tool) => match args
                .map(|json| serde_json::from_str::<Value>(&json))
                .transpose()
            {
                Err(error) => Err(error.to_string()),
                Ok(args) => Ok((tool.execute)(
                    args,
                    CodemodeToolContext {
                        signal,
                        call_index,
                        return_text: return_text.clone(),
                    },
                )),
            },
        };
        let target = self.clone();
        self.handle.spawn(async move {
            let outcome = match prepared {
                Ok(future) => match AssertUnwindSafe(future).catch_unwind().await {
                    Ok(outcome) => outcome,
                    Err(_) => Err("The tool panicked".to_owned()),
                },
                Err(message) => Err(message),
            };
            let (ok, payload, properties) = match outcome {
                Ok(value) => {
                    let properties = return_text
                        .and_then(|slot| slot.lock().take())
                        .map(|text| json_stringify(&Value::String(text)));
                    (true, value.as_ref().map(json_stringify), properties)
                }
                Err(message) => {
                    if let (Some(handler), Some(index)) = (on_error, call_index) {
                        handler(index, &message);
                    }
                    (false, Some(message), None)
                }
            };
            {
                let mut inner = target.inner.lock();
                let Some(pending) = inner.pending.remove(&id) else {
                    return;
                };
                if let Some(index) = pending.record {
                    let record = &mut inner.calls[index];
                    record.status = if ok {
                        CodemodeCallStatus::Ok
                    } else {
                        CodemodeCallStatus::Error
                    };
                    record.duration_ms = pending.started_at.elapsed().as_secs_f64() * 1000.0;
                }
            }
            target.post(HostToWorkerMessage::Result {
                id,
                ok,
                payload,
                seq: None,
                now: None,
                properties,
            });
        });
    }

    pub(crate) fn finish(
        self: &Arc<Self>,
        error: Option<CodemodeError>,
        value: Option<Value>,
        writes: Option<CodemodeStoreWrites>,
        during: Option<CodemodeDuring>,
    ) {
        let (channel, sender, result, controllers) = {
            let mut inner = self.inner.lock();
            if inner.finished {
                return;
            }
            inner.finished = true;
            if let Some(timer) = inner.timer.take() {
                timer.abort();
            }
            if let Some(listener) = inner.abort_listener.take() {
                listener.abort();
            }
            let pending: Vec<PendingCall> =
                inner.pending.drain().map(|(_, pending)| pending).collect();
            let mut controllers = Vec::new();
            for pending in pending {
                if let Some(index) = pending.record {
                    inner.calls[index].duration_ms =
                        pending.started_at.elapsed().as_secs_f64() * 1000.0;
                }
                controllers.push(pending.controller);
            }
            inner.unsent.clear();
            let output = inner.output.clone();
            let calls = inner.calls.clone();
            let result = match error {
                Some(error) => CodemodeResult::failure(error, output, calls, during),
                None => CodemodeResult::success(
                    value,
                    output,
                    calls,
                    writes.unwrap_or_default(),
                    during,
                ),
            };
            (
                inner.channel.clone(),
                inner.result.take(),
                result,
                controllers,
            )
        };
        for controller in controllers {
            controller.abort(None);
        }
        let Some(sender) = sender else { return };
        match channel {
            None => {
                let _ = sender.send(result);
            }
            Some(channel) => {
                self.handle.spawn(async move {
                    channel.stop().await;
                    let _ = sender.send(result);
                });
            }
        }
    }
}

struct BaseInner {
    tools: Mutex<IndexMap<String, CodemodeTool>>,
    globals: IndexMap<String, CodemodeTool>,
    timeout_ms: f64,
    memory_limit_bytes: Option<usize>,
    launcher: Arc<dyn VmLauncher>,
    running: Mutex<HashMap<u64, (Arc<Execution>, ResultFuture)>>,
    next_id: AtomicU64,
    closed: AtomicBool,
}

struct RunningGuard {
    inner: Arc<BaseInner>,
    id: u64,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.inner.running.lock().remove(&self.id);
    }
}

/// A running `CodemodeSandboxBase::start` execution.
#[derive(Clone)]
pub struct CodemodeRun {
    execution: Arc<Execution>,
    result: ResultFuture,
}

impl CodemodeRun {
    /// Resolves with the run's result. The future can be awaited by any number of holders.
    pub fn result(&self) -> ResultFuture {
        self.result.clone()
    }

    /// Whether the run has its outcome: the script ended, timed out, or failed, or the run was aborted. Set when that is
    /// decided, before `result` settles; calls can no longer be answered. It does not mean the VM has exited.
    pub fn finished(&self) -> bool {
        self.execution.is_finished()
    }

    /// Answer call `id` as result number `seq`. Results are numbered 1, 2, ... without gaps, and the VM applies them
    /// strictly in that order, whatever order they arrive in: after a gap it waits for the missing number. While it
    /// processes this one, its clock reads `now` (ms since the epoch), or the previous value if `now` is earlier.
    /// Fails for a call that is not waiting for an answer, a `seq` used before, or a `now` that is not finite.
    pub fn deliver(
        &self,
        seq: u64,
        now: f64,
        id: u32,
        outcome: CodemodeOutcome,
    ) -> Result<(), CodemodeUsageError> {
        self.execution.deliver(seq, now, id, outcome)
    }
}

/// Tool table, defaults, and in-flight executions; the behavior every sandbox shares. Subclasses
/// only choose where the VM runs by passing a [`VmLauncher`].
///
/// The script sees `tools.<name>(args)` for every registered tool, `ALL_TOOLS`, the output helpers
/// `text`, `image`, `exit`, and `console.*`, `store`/`load`, and the configured globals; nothing
/// else (no timers, `fetch`, `process`, `require`, modules). Each `execute()` gets its own VM; the
/// sandbox only holds the tool table and defaults. `close()` aborts in-flight executions.
#[derive(Clone)]
pub struct CodemodeSandboxBase {
    inner: Arc<BaseInner>,
}

impl CodemodeSandboxBase {
    pub fn new(
        options: CodemodeSandboxBaseOptions,
        launcher: Arc<dyn VmLauncher>,
    ) -> Result<Self, CodemodeUsageError> {
        let declared: Vec<CodemodeDeclaredGlobal> = options
            .globals
            .iter()
            .map(|global| CodemodeDeclaredGlobal {
                name: global.name.clone(),
                spread: global.spread,
            })
            .collect();
        let sandbox = Self {
            inner: Arc::new(BaseInner {
                tools: Mutex::new(IndexMap::new()),
                globals: {
                    check_globals(&declared)?;
                    options
                        .globals
                        .iter()
                        .map(|global| (global.name.clone(), global.clone()))
                        .collect()
                },
                timeout_ms: options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS),
                memory_limit_bytes: options.memory_limit_bytes,
                launcher,
                running: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(0),
                closed: AtomicBool::new(false),
            }),
        };
        for tool in options.tools {
            sandbox.register_tool(tool)?;
        }
        Ok(sandbox)
    }

    /// Fails if a tool with the same name is already registered.
    pub fn register_tool(&self, tool: CodemodeTool) -> Result<(), CodemodeUsageError> {
        let mut tools = self.inner.tools.lock();
        if tools.contains_key(&tool.name) {
            return Err(CodemodeUsageError::new(format!(
                "Tool \"{}\" is already registered",
                tool.name
            )));
        }
        tools.insert(tool.name.clone(), tool);
        Ok(())
    }

    pub fn unregister_tool(&self, name: &str) -> bool {
        self.inner.tools.lock().shift_remove(name).is_some()
    }

    pub fn tools(&self) -> Vec<CodemodeTool> {
        self.inner.tools.lock().values().cloned().collect()
    }

    pub fn globals(&self) -> Vec<CodemodeTool> {
        self.inner.globals.values().cloned().collect()
    }

    fn launch(
        &self,
        create: impl FnOnce() -> (Arc<Execution>, ResultFuture),
    ) -> Result<(Arc<Execution>, ResultFuture, Arc<RunningGuard>), CodemodeUsageError> {
        let mut running = self.inner.running.lock();
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(CodemodeUsageError::new("Sandbox is closed"));
        }
        let (execution, result) = create();
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        running.insert(id, (execution.clone(), result.clone()));
        let guard = Arc::new(RunningGuard {
            inner: self.inner.clone(),
            id,
        });
        Ok((execution, result, guard))
    }

    /// `code` is an async function body: `return` and top-level `await` work.
    /// Never fails for script failures; those come back as an unsuccessful result.
    /// The script can use `store(key, value)` and `load(key)` on `options.store`.
    pub async fn execute(
        &self,
        code: &str,
        options: CodemodeExecuteOptions,
    ) -> Result<CodemodeResult, CodemodeUsageError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(CodemodeUsageError::new("Sandbox is closed"));
        }
        let handle = Handle::try_current()
            .map_err(|_| CodemodeUsageError::new("execute() needs a Tokio runtime"))?;
        let (tools, declared_tools) = {
            let registered = self.inner.tools.lock();
            let tools: HashMap<String, CodemodeTool> = registered
                .iter()
                .map(|(name, tool)| (name.clone(), tool.clone()))
                .collect();
            let declared: Vec<CodemodeDeclaredTool> = registered
                .values()
                .map(|tool| CodemodeDeclaredTool {
                    name: tool.name.clone(),
                    js_name: None,
                    description: tool.description.clone(),
                })
                .collect();
            (tools, declared)
        };
        let declared_globals: Vec<CodemodeDeclaredGlobal> = self
            .inner
            .globals
            .values()
            .map(|global| CodemodeDeclaredGlobal {
                name: global.name.clone(),
                spread: global.spread,
            })
            .collect();
        let (_execution, result, guard) = self.launch(|| {
            Execution::new(ExecutionOptions {
                code: code.to_owned(),
                tools: declared_tools,
                globals: declared_globals,
                executors: Executors {
                    tools,
                    globals: self
                        .inner
                        .globals
                        .iter()
                        .map(|(name, tool)| (name.clone(), tool.clone()))
                        .collect(),
                },
                timeout_ms: options.timeout_ms.unwrap_or(self.inner.timeout_ms),
                signal: options.signal,
                memory_limit_bytes: self.inner.memory_limit_bytes,
                store: serialize_store(options.store.as_ref()),
                deterministic: None,
                control: None,
                launcher: self.inner.launcher.clone(),
                handle: handle.clone(),
            })
        })?;
        let settled = result.clone();
        handle.spawn(async move {
            settled.await;
            drop(guard);
        });
        Ok(result.await)
    }

    /// Run `code` deterministically, with the caller answering its calls: the same script, start time, seed, tools,
    /// globals, and store, answered with the same results in the same `seq` order, makes the same calls with the same
    /// arguments and produces the same output, on any VM with the same fingerprint. A host can therefore replay it
    /// after a restart. The VM runs in UTC, its clock reads `started_at` and then the `now` of the result being
    /// processed, its randomness comes from `seed`, and `WeakRef` and `FinalizationRegistry` do not exist.
    ///
    /// The sandbox's own tools and globals are not used: the run declares its own, and every call goes to
    /// `options.on_call`. Never fails for script failures; abort through `options.signal` to end the run with an
    /// error the script cannot catch.
    pub fn start(
        &self,
        code: &str,
        options: CodemodeRunOptions,
    ) -> Result<CodemodeRun, CodemodeUsageError> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(CodemodeUsageError::new("Sandbox is closed"));
        }
        if !options.started_at.is_finite() || options.started_at < 0.0 {
            return Err(CodemodeUsageError::new(
                "startedAt must be a non-negative number of milliseconds since the epoch",
            ));
        }
        let handle = Handle::try_current()
            .map_err(|_| CodemodeUsageError::new("start() needs a Tokio runtime"))?;
        let names: HashSet<&str> = options
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        if names.len() != options.tools.len() {
            return Err(CodemodeUsageError::new("Tool names must be unique"));
        }
        let script_names: HashSet<String> = options
            .tools
            .iter()
            .map(|tool| {
                tool.js_name
                    .clone()
                    .unwrap_or_else(|| to_codemode_identifier(&tool.name))
            })
            .collect();
        if script_names.len() != options.tools.len() {
            return Err(CodemodeUsageError::new("Tool script names must be unique"));
        }
        check_globals(&options.globals)?;
        let (execution, result, guard) = self.launch(|| {
            Execution::new(ExecutionOptions {
                code: code.to_owned(),
                tools: options.tools,
                globals: options.globals,
                executors: Executors {
                    tools: HashMap::new(),
                    globals: HashMap::new(),
                },
                timeout_ms: options.timeout_ms.unwrap_or(f64::INFINITY),
                signal: options.signal,
                memory_limit_bytes: self.inner.memory_limit_bytes,
                store: serialize_store(options.store.as_ref()),
                deterministic: Some((options.started_at, options.seed)),
                control: Some(Control {
                    on_started: options.on_started,
                    on_call: options.on_call,
                    on_idle: options.on_idle,
                }),
                launcher: self.inner.launcher.clone(),
                handle,
            })
        })?;
        let settled = result.clone();
        execution.handle.spawn(async move {
            settled.await;
            drop(guard);
        });
        Ok(CodemodeRun { execution, result })
    }

    /// Aborts in-flight executions (they resolve with `kind: "aborted"`) and rejects new ones.
    pub async fn close(&self) {
        let running: Vec<(Arc<Execution>, ResultFuture)> = {
            let running = self.inner.running.lock();
            self.inner.closed.store(true, Ordering::SeqCst);
            running.values().cloned().collect()
        };
        let results = running
            .into_iter()
            .map(|(execution, result)| execution.abort("Sandbox closed", result));
        futures::future::join_all(results).await;
    }
}

#[cfg(test)]
mod tests {
    use super::RESERVED_GLOBALS;
    use crate::runtime::engine::ScriptEvaluator;
    use crate::runtime::prelude_source::PRELUDE_SOURCE;
    use crate::runtime::vm::MAX_STACK_SIZE;

    #[test]
    fn reserved_globals_match_the_prelude_installation() {
        let vm = ScriptEvaluator::new(None, MAX_STACK_SIZE).expect("create QuickJS context");
        let script = format!(
            r#"(() => {{
                const before = new Map(
                    Object.getOwnPropertyNames(globalThis).map((name) => [name, globalThis[name]])
                );
                ({PRELUDE_SOURCE})(() => {{}}, "[]", "[]", "{{}}", () => []);
                const installed = Object.getOwnPropertyNames(globalThis).filter((name) => {{
                    const value = globalThis[name];
                    return value === globalThis || !before.has(name) || !Object.is(before.get(name), value);
                }});
                return JSON.stringify(installed);
            }})()"#
        );
        let names_json = vm
            .eval(&script, "codemode-prelude.js")
            .expect("run prelude");
        let mut installed: Vec<String> =
            serde_json::from_str(&names_json).expect("read global names");
        installed.sort_unstable();
        let mut reserved = RESERVED_GLOBALS;
        reserved.sort_unstable();
        assert_eq!(installed, reserved);
    }
}
