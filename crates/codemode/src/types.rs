use std::sync::Arc;

use futures::future::{BoxFuture, Shared};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::watch;

#[derive(Clone)]
pub struct AbortSignal {
    state: Arc<AbortState>,
}

struct AbortState {
    reason: Mutex<Option<Option<String>>>,
    sender: watch::Sender<bool>,
}

/// Owns an [`AbortSignal`]; calling [`AbortController::abort`] fires it.
#[derive(Clone)]
pub struct AbortController {
    signal: AbortSignal,
}

impl Default for AbortController {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortController {
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            signal: AbortSignal {
                state: Arc::new(AbortState {
                    reason: Mutex::new(None),
                    sender,
                }),
            },
        }
    }

    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }

    /// `reason` is the message of the `Error` the caller aborted with; `None` aborts without one.
    pub fn abort(&self, reason: Option<String>) {
        let state = &self.signal.state;
        let mut slot = state.reason.lock();
        if slot.is_some() {
            return;
        }
        *slot = Some(reason);
        drop(slot);
        state.sender.send_replace(true);
    }
}

impl AbortSignal {
    pub fn aborted(&self) -> bool {
        self.state.reason.lock().is_some()
    }

    /// The message of the `Error` the signal was aborted with, if it was aborted with one.
    pub fn reason(&self) -> Option<String> {
        self.state.reason.lock().clone().flatten()
    }

    pub async fn cancelled(&self) {
        let mut receiver = self.state.sender.subscribe();
        let _ = receiver.wait_for(|aborted| *aborted).await;
    }
}

#[derive(Clone)]
pub struct CodemodeToolContext {
    /// Aborted when the script finishes (including unawaited calls), the
    /// execution times out, the caller aborts, or the sandbox is closed.
    pub signal: AbortSignal,
    pub(crate) call_index: Option<usize>,
    pub(crate) return_text: Option<Arc<Mutex<Option<String>>>>,
}

impl CodemodeToolContext {
    pub fn call_index(&self) -> Option<usize> {
        self.call_index
    }

    pub fn set_return_text(&self, text: String) {
        if let Some(slot) = &self.return_text {
            *slot.lock() = Some(text);
        }
    }
}

/// A JSON Schema document. Only used to render declarations; values are not validated against it.
pub type CodemodeJsonSchema = Value;

pub type ToolFuture = BoxFuture<'static, Result<Option<Value>, String>>;
pub type ToolFn = Arc<dyn Fn(Option<Value>, CodemodeToolContext) -> ToolFuture + Send + Sync>;
type ToolErrorHandler = Arc<dyn Fn(usize, &str) + Send + Sync>;

#[derive(Clone)]
pub struct CodemodeTool {
    /// The script calls tools as `tools.<id>(args)`, where `<id>` is the name with characters that
    /// are not valid in identifiers replaced by `_` (see `to_codemode_identifier`), and also as
    /// `tools["<name>"](args)`. Globals are called as `<name>(args)` and must be identifiers, or
    /// `<namespace>.<member>`, which groups them into a frozen namespace object.
    pub name: String,
    /// Shown as a doc comment in `render_declarations`, and listed in `ALL_TOOLS` for tools.
    pub description: Option<String>,
    /// Schema of the single argument. Rendered as the parameter type; `unknown` when omitted.
    pub input_schema: Option<CodemodeJsonSchema>,
    /// Schema of the resolved value. Rendered as the promise type; `unknown` when omitted.
    pub output_schema: Option<CodemodeJsonSchema>,
    /// Globals only: `execute` receives all call arguments as an array instead of the first one.
    pub spread: bool,
    /// Globals only: TypeScript parameter list and return type for `render_declarations`, for
    /// example `(type: string, id?: string): Promise<Model[]>`. Replaces the rendering from the schemas.
    pub signature: Option<String>,
    /// `args` is whatever the script passed, after a JSON round trip. The return value must be
    /// JSON-serializable; an `Err` surfaces in the script as an `Error` with the same message.
    pub execute: ToolFn,
    pub(crate) return_text: bool,
    pub(crate) on_error: Option<ToolErrorHandler>,
}

impl CodemodeTool {
    pub fn new(name: impl Into<String>, execute: ToolFn) -> Self {
        Self {
            name: name.into(),
            description: None,
            input_schema: None,
            output_schema: None,
            spread: false,
            signature: None,
            execute,
            return_text: false,
            on_error: None,
        }
    }

    /// A tool whose body runs synchronously, at the moment the script's call reaches the host.
    pub fn sync<F>(name: impl Into<String>, execute: F) -> Self
    where
        F: Fn(Option<Value>) -> Result<Option<Value>, String> + Send + Sync + 'static,
    {
        Self::new(
            name,
            Arc::new(move |args, _context| {
                let result = execute(args);
                Box::pin(std::future::ready(result))
            }),
        )
    }

    pub fn asynchronous<F, Fut>(name: impl Into<String>, execute: F) -> Self
    where
        F: Fn(Option<Value>, CodemodeToolContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Option<Value>, String>> + Send + 'static,
    {
        Self::new(
            name,
            Arc::new(move |args, context| Box::pin(execute(args, context))),
        )
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_return_text(mut self, enabled: bool) -> Self {
        self.return_text = enabled;
        self
    }

    pub fn with_error_handler(
        mut self,
        handler: impl Fn(usize, &str) + Send + Sync + 'static,
    ) -> Self {
        self.on_error = Some(Arc::new(handler));
        self
    }

    pub fn with_input_schema(mut self, schema: CodemodeJsonSchema) -> Self {
        self.input_schema = Some(schema);
        self
    }

    pub fn with_output_schema(mut self, schema: CodemodeJsonSchema) -> Self {
        self.output_schema = Some(schema);
        self
    }

    pub fn with_spread(mut self, spread: bool) -> Self {
        self.spread = spread;
        self
    }

    pub fn with_signature(mut self, signature: impl Into<String>) -> Self {
        self.signature = Some(signature.into());
        self
    }
}

/// One item of the script's output, in the order the script produced it: `text()` and `console.*`
/// produce text items, with `console: true` for `console.*`, and `image()` image items. `data` is base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CodemodeOutputItem {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        console: bool,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

impl CodemodeOutputItem {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            console: false,
        }
    }

    pub fn console(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            console: true,
        }
    }

    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self::Image {
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }

    pub fn chars(&self) -> usize {
        match self {
            Self::Text { text, .. } => text.encode_utf16().count(),
            Self::Image { data, .. } => data.encode_utf16().count(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeCallStatus {
    Ok,
    Error,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeCall {
    pub name: String,
    pub status: CodemodeCallStatus,
    pub duration_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeErrorKind {
    /// The script threw or failed to parse. `name` and `stack` come from the script's error.
    Script,
    /// The overall deadline expired, or a VM on the calling thread used up its interrupt budget.
    /// The execution ended and the VM was asked to stop; a worker or remote VM may still be computing.
    Timeout,
    /// The caller's signal fired or the sandbox was closed. The execution ended and the VM was asked to stop.
    Aborted,
    /// The VM or its transport failed outside the script's control (for example an engine failure,
    /// a worker that could not start, or a remote sandbox that failed).
    Sandbox,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodemodeError {
    pub kind: CodemodeErrorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

impl CodemodeError {
    pub fn new(kind: CodemodeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            name: None,
            message: message.into(),
            stack: None,
        }
    }
}

/// Keys the script changed with `store()`. Only successful executions report writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodemodeStoreWrites {
    pub set: Map<String, Value>,
    /// Keys stored as `undefined`.
    pub delete: Vec<String>,
}

/// In a `CodemodeSandboxBase::start` run that the script itself ended (it returned, threw, or
/// exited): the result the VM was processing when it did, 0 for its first run, and the calls
/// issued by then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodemodeDuring {
    pub seq: u64,
    pub issued: u64,
}

/// `output` is kept for failed executions too, up to the failure. `exit()` completes with `value: None`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CodemodeResult {
    Ok {
        ok: bool,
        value: Option<Value>,
        output: Vec<CodemodeOutputItem>,
        calls: Vec<CodemodeCall>,
        #[serde(rename = "storeWrites")]
        store_writes: CodemodeStoreWrites,
        #[serde(skip_serializing_if = "Option::is_none")]
        during: Option<CodemodeDuring>,
    },
    Failed {
        ok: bool,
        error: CodemodeError,
        output: Vec<CodemodeOutputItem>,
        calls: Vec<CodemodeCall>,
        #[serde(skip_serializing_if = "Option::is_none")]
        during: Option<CodemodeDuring>,
    },
}

impl CodemodeResult {
    pub fn success(
        value: Option<Value>,
        output: Vec<CodemodeOutputItem>,
        calls: Vec<CodemodeCall>,
        store_writes: CodemodeStoreWrites,
        during: Option<CodemodeDuring>,
    ) -> Self {
        Self::Ok {
            ok: true,
            value,
            output,
            calls,
            store_writes,
            during,
        }
    }

    pub fn failure(
        error: CodemodeError,
        output: Vec<CodemodeOutputItem>,
        calls: Vec<CodemodeCall>,
        during: Option<CodemodeDuring>,
    ) -> Self {
        Self::Failed {
            ok: false,
            error,
            output,
            calls,
            during,
        }
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok { .. })
    }

    pub fn value(&self) -> Option<&Value> {
        match self {
            Self::Ok { value, .. } => value.as_ref(),
            Self::Failed { .. } => None,
        }
    }

    pub fn error(&self) -> Option<&CodemodeError> {
        match self {
            Self::Ok { .. } => None,
            Self::Failed { error, .. } => Some(error),
        }
    }

    pub fn output(&self) -> &[CodemodeOutputItem] {
        match self {
            Self::Ok { output, .. } | Self::Failed { output, .. } => output,
        }
    }

    pub fn calls(&self) -> &[CodemodeCall] {
        match self {
            Self::Ok { calls, .. } | Self::Failed { calls, .. } => calls,
        }
    }

    pub fn store_writes(&self) -> Option<&CodemodeStoreWrites> {
        match self {
            Self::Ok { store_writes, .. } => Some(store_writes),
            Self::Failed { .. } => None,
        }
    }

    pub fn during(&self) -> Option<CodemodeDuring> {
        match self {
            Self::Ok { during, .. } | Self::Failed { during, .. } => *during,
        }
    }
}

/// Options every sandbox accepts, wherever its VM runs.
#[derive(Clone, Default)]
pub struct CodemodeSandboxBaseOptions {
    pub tools: Vec<CodemodeTool>,
    /// Functions exposed as top-level identifiers instead of on `tools`, for host helpers such as
    /// attaching an image to the result. They behave like tools (JSON round trip, promise result)
    /// but are not recorded in `result.calls`. Names must be identifiers and may not shadow the
    /// built-in globals (`tools`, `ALL_TOOLS`, `console`, `text`, `image`, `exit`, `store`, `load`).
    pub globals: Vec<CodemodeTool>,
    /// Overall deadline per execution, including time spent in tools, in milliseconds.
    /// `f64::INFINITY` disables the deadline; the execution then only ends when the script
    /// settles or is aborted. Default: 300000.
    pub timeout_ms: Option<f64>,
    /// Maximum memory the QuickJS runtime may allocate. Allocations beyond it fail inside the
    /// script as `InternalError: out of memory`. Default: no limit.
    pub memory_limit_bytes: Option<usize>,
}

/// Called immediately before creating each worker. Return `Err` to deny admission without
/// starting a worker. The returned release callback is called once when the worker actually
/// exits, or when starting it fails, not when the result settles. It must not panic.
pub type AcquireWorker = Arc<dyn Fn() -> Result<ReleaseWorker, String> + Send + Sync>;
pub type ReleaseWorker = Box<dyn FnOnce() + Send>;

/// Resolves when the worker thread has actually exited, which may be after the result and
/// `close()` settle.
pub type WorkerExited = Shared<BoxFuture<'static, ()>>;

/// Called once for each worker started by `execute()` or `start()`. Use `exited` to keep the
/// worker counted against host concurrency limits until it exits. An `Err` fails the execution
/// and requests worker termination.
pub type OnWorkerStarted = Arc<dyn Fn(WorkerExited) -> Result<(), String> + Send + Sync>;

/// Options of `CodemodeSandbox`, which runs each VM on its own thread.
#[derive(Clone, Default)]
pub struct CodemodeSandboxOptions {
    pub base: CodemodeSandboxBaseOptions,
    pub acquire_worker: Option<AcquireWorker>,
    pub on_worker_started: Option<OnWorkerStarted>,
}

/// A call the script made in a `CodemodeSandboxBase::start` run, answered with `CodemodeRun::deliver`.
#[derive(Clone, Debug, PartialEq)]
pub struct CodemodeHostCall {
    /// The VM's own number for the call, `1`, `2`, ... in the order the script made its calls (tools and globals).
    pub id: u32,
    pub target: CodemodeCallTarget,
    pub name: String,
    /// What the script passed, after a JSON round trip; for spread globals the argument list.
    pub args: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeCallTarget {
    Tool,
    Global,
}

/// A tool as a `start` run's script sees it: `tools.<name>` and its `ALL_TOOLS` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodemodeDeclaredTool {
    pub name: String,
    /// The identifier the script uses, `tools.<js_name>`. Default: `to_codemode_identifier(name)`. A host that replays a run
    /// passes the one the run started with, so a changed mapping cannot rename a tool under a resumed script.
    pub js_name: Option<String>,
    pub description: Option<String>,
}

/// A global as a `start` run's script sees it; the same names as `globals` allow.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodemodeDeclaredGlobal {
    pub name: String,
    pub spread: bool,
}

/// A call's answer. A rejection becomes an `Error` with `message` in the script, carrying the own
/// properties of `properties` (JSON values; `name`, `message`, and `stack` are ignored), for example
/// `{ structuredOutput }`.
#[derive(Clone, Debug, PartialEq)]
pub enum CodemodeOutcome {
    Ok {
        value: Option<Value>,
    },
    Err {
        message: String,
        properties: Option<Value>,
    },
}

pub type OnStarted = Arc<dyn Fn(String) + Send + Sync>;
pub type OnCall = Arc<dyn Fn(CodemodeHostCall) + Send + Sync>;
pub type OnIdle = Arc<dyn Fn(u64, u64) + Send + Sync>;

#[derive(Clone)]
pub struct CodemodeRunOptions {
    /// The VM clock's start, in ms since the epoch: `Date.now()` until the first result arrives.
    pub started_at: f64,
    /// Seeds `Math.random()` and the VM's other randomness.
    pub seed: u32,
    pub tools: Vec<CodemodeDeclaredTool>,
    pub globals: Vec<CodemodeDeclaredGlobal>,
    pub store: Option<Map<String, Value>>,
    pub signal: Option<AbortSignal>,
    /// Deadline of this run in ms. Default: none (not the sandbox's default).
    pub timeout_ms: Option<f64>,
    /// The VM's fingerprint, before the script runs and before any of its calls.
    pub on_started: Option<OnStarted>,
    /// The script made a call. Answer it with `CodemodeRun::deliver`, now or later.
    pub on_call: OnCall,
    /// The VM processed result `seq` (`0`: the script's first run, before any result) and waits
    /// again, having issued `issued` calls in total.
    pub on_idle: Option<OnIdle>,
}

impl CodemodeRunOptions {
    pub fn new(started_at: f64, seed: u32, on_call: OnCall) -> Self {
        Self {
            started_at,
            seed,
            tools: Vec::new(),
            globals: Vec::new(),
            store: None,
            signal: None,
            timeout_ms: None,
            on_started: None,
            on_call,
            on_idle: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct CodemodeExecuteOptions {
    pub signal: Option<AbortSignal>,
    /// Overrides the sandbox default for this execution.
    pub timeout_ms: Option<f64>,
    /// Values the script reads with `load(key)`. The script's own `store()` calls come back as
    /// `result.store_writes`; persisting them is up to the caller.
    pub store: Option<Map<String, Value>>,
}
