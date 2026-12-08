//! The only module that talks to QuickJS (`rquickjs`, ADR-016, rule P6). Everything else drives a
//! VM through [`Engine`] and [`EngineVm`].

use std::cell::{Cell, RefCell};
use std::fmt;
use std::ptr;
use std::rc::Rc;

use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::convert::Coerced;
use rquickjs::function::Rest;
use rquickjs::{
    Context, Ctx, Function, Object, Persistent, Promise, Runtime, Value, context::EvalOptions, qjs,
};

const HOST_SHIM: &str = include_str!("host-shim.js");
const STACK_TRACE: &str = include_str!("stack-trace.js");
const PRELUDE_FILENAME: &str = "codemode-prelude.js";
const STACK_TRACE_HEADROOM: usize = 64 * 1024;
const MAX_QUICKJS_STACK_SIZE: usize = 16 * 1024 * 1024;

/// A message the prelude sends through its bridge function, decoded from the bridge's primitives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeEvent {
    Call {
        id: u32,
        global: bool,
        name: String,
        args: Option<String>,
    },
    Output {
        kind: OutputKind,
        data: String,
        mime_type: Option<String>,
    },
    DoneOk {
        value: Option<String>,
        writes: String,
    },
    DoneErr {
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    Text,
    Console,
    Image,
}

/// An exception the script or the engine threw, as the values JavaScript code can read from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptException {
    pub name: String,
    pub message: String,
    pub stack: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// The source did not compile.
    Compile(ScriptException),
    /// The engine failed or was interrupted.
    Failed(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(exception) => {
                write!(formatter, "{}: {}", exception.name, exception.message)
            }
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for EngineError {}

pub type SharedRandom = Rc<RefCell<Box<dyn FnMut() -> f64>>>;

type SharedBridge = Rc<RefCell<Box<dyn FnMut(BridgeEvent)>>>;

/// Clock and randomness the VM reads. `random` is set for deterministic runs only: those also get
/// UTC, a virtual clock, and no `WeakRef`.
#[derive(Clone)]
pub struct HostClock {
    /// `Date.now()`: milliseconds since the epoch.
    pub now: Rc<dyn Fn() -> f64>,
    /// `performance.now()`: milliseconds since the VM's start.
    pub elapsed: Rc<dyn Fn() -> f64>,
    pub random: Option<SharedRandom>,
}

pub struct EngineConfig {
    pub memory_limit: Option<usize>,
    /// The engine's guard on its own stack, which turns deep recursion into a catchable `RangeError`.
    pub max_stack_size: usize,
    pub clock: HostClock,
}

pub struct EngineCallbacks {
    pub bridge: Box<dyn FnMut(BridgeEvent)>,
    /// Polled by the engine while a script runs. Returning true throws an uncatchable error in the script.
    pub interrupt: Box<dyn FnMut() -> bool>,
}

pub trait Engine {
    fn versions(&self) -> String;
    fn create(
        &self,
        config: EngineConfig,
        callbacks: EngineCallbacks,
    ) -> Result<Box<dyn EngineVm>, EngineError>;
}

pub trait EngineVm {
    fn install_prelude(
        &mut self,
        prelude: &str,
        tools_json: &str,
        globals_json: &str,
        store_json: &str,
    ) -> Result<(), EngineError>;
    /// Compile `code` as the body of an async function and start it. A source that does not
    /// compile is [`EngineError::Compile`].
    fn run_script(&mut self, code: &str) -> Result<(), EngineError>;
    fn settle(
        &mut self,
        id: u32,
        ok: bool,
        payload: Option<&str>,
        properties: Option<&str>,
    ) -> Result<(), EngineError>;
    fn stalled(&mut self) -> Result<(), EngineError>;
    /// Runs queued promise jobs until none are left.
    fn drain_jobs(&mut self) -> Result<(), EngineError>;
}

pub struct QuickJsEngine;

impl Engine for QuickJsEngine {
    fn versions(&self) -> String {
        // SAFETY: `JS_GetVersion` returns a pointer to a static NUL-terminated string.
        let engine = unsafe { std::ffi::CStr::from_ptr(rquickjs::qjs::JS_GetVersion()) };
        format!("rquickjs, quickjs-ng {}", engine.to_string_lossy())
    }

    fn create(
        &self,
        config: EngineConfig,
        callbacks: EngineCallbacks,
    ) -> Result<Box<dyn EngineVm>, EngineError> {
        let runtime = Runtime::new().map_err(failed)?;
        if let Some(limit) = config.memory_limit {
            runtime.set_memory_limit(limit);
        }
        Ok(Box::new(QuickJsVm::new(runtime, config, callbacks, false)?))
    }
}

struct ReplAllocator {
    limit: usize,
    used: usize,
    exhausted: Rc<Cell<bool>>,
}

impl ReplAllocator {
    fn permits(&self, size: usize, replacing: usize) -> bool {
        let allowed = size <= self.limit.saturating_sub(self.used - replacing);
        if !allowed {
            self.exhausted.set(true);
        }
        allowed
    }

    fn account(&mut self, allocation: *mut u8, replacing: usize) -> *mut u8 {
        if allocation.is_null() {
            self.exhausted.set(true);
        } else {
            // SAFETY: `allocation` is non-null and was just returned by `RustAllocator`.
            self.used = self.used - replacing + unsafe { RustAllocator::usable_size(allocation) };
        }
        allocation
    }
}

// SAFETY: every allocation is delegated to `RustAllocator`; this type only counts usable sizes and refuses requests over the limit.
unsafe impl Allocator for ReplAllocator {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.permits(size, 0) {
            return ptr::null_mut();
        }
        self.account(RustAllocator.alloc(size), 0)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !self.permits(count.saturating_mul(size), 0) {
            return ptr::null_mut();
        }
        self.account(RustAllocator.calloc(count, size), 0)
    }

    unsafe fn dealloc(&mut self, allocation: *mut u8) {
        // SAFETY: QuickJS passes a live allocation previously returned by this allocator, which delegates to `RustAllocator`.
        self.used -= unsafe { RustAllocator::usable_size(allocation) };
        // SAFETY: same allocation as above; it is freed exactly once here.
        unsafe { RustAllocator.dealloc(allocation) };
    }

    unsafe fn realloc(&mut self, allocation: *mut u8, size: usize) -> *mut u8 {
        if allocation.is_null() {
            return self.alloc(size);
        }
        // SAFETY: `allocation` is non-null and was returned by this allocator, which delegates to `RustAllocator`.
        let previous = unsafe { RustAllocator::usable_size(allocation) };
        if !self.permits(size, previous) {
            return ptr::null_mut();
        }
        // SAFETY: `allocation` is a live allocation from `RustAllocator`; QuickJS stops using it after realloc.
        self.account(unsafe { RustAllocator.realloc(allocation, size) }, previous)
    }

    unsafe fn usable_size(allocation: *mut u8) -> usize {
        // SAFETY: the caller passes an allocation from this allocator, which delegates to `RustAllocator`.
        unsafe { RustAllocator::usable_size(allocation) }
    }
}

impl QuickJsVm {
    fn new(
        runtime: Runtime,
        config: EngineConfig,
        callbacks: EngineCallbacks,
        persistent: bool,
    ) -> Result<Self, EngineError> {
        runtime.set_max_stack_size(config.max_stack_size);
        runtime.set_interrupt_handler(Some(callbacks.interrupt));
        let context = Context::full(&runtime).map_err(failed)?;
        let clock = config.clock;
        context
            .with(|ctx| install_host(&ctx, &clock))
            .map_err(|error| failed_in(&context, error))?;
        Ok(Self {
            api: None,
            bridge: Rc::new(RefCell::new(callbacks.bridge)),
            max_stack_size: config.max_stack_size,
            context,
            runtime,
            persistent,
        })
    }
}

fn eval_options(filename: &str) -> EvalOptions {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = false;
    options.promise = false;
    options.filename = Some(filename.to_owned());
    options
}

fn failed(error: rquickjs::Error) -> EngineError {
    EngineError::Failed(error.to_string())
}

fn failed_in(context: &Context, error: rquickjs::Error) -> EngineError {
    context.with(|ctx| caught(&ctx, error))
}

fn coerced(value: &Value<'_>) -> String {
    value
        .get::<Coerced<String>>()
        .map(|text| text.0)
        .unwrap_or_default()
}

fn text_property(object: &Object<'_>, key: &str) -> Option<String> {
    match object.get::<_, Value>(key) {
        Ok(value) if value.is_undefined() => None,
        Ok(value) => Some(coerced(&value)),
        Err(_) => None,
    }
}

fn exception_of(value: &Value<'_>) -> ScriptException {
    match value.as_object() {
        Some(object) => ScriptException {
            name: text_property(object, "name").unwrap_or_else(|| "Error".to_owned()),
            message: text_property(object, "message").unwrap_or_default(),
            stack: text_property(object, "stack"),
        },
        None => ScriptException {
            name: "Error".to_owned(),
            message: coerced(value),
            stack: None,
        },
    }
}

fn caught(ctx: &Ctx<'_>, error: rquickjs::Error) -> EngineError {
    if matches!(error, rquickjs::Error::Exception) {
        let exception = exception_of(&ctx.catch());
        EngineError::Failed(format!("{}: {}", exception.name, exception.message))
    } else {
        EngineError::Failed(error.to_string())
    }
}

fn install_host(ctx: &Ctx<'_>, clock: &HostClock) -> rquickjs::Result<()> {
    let host = Object::new(ctx.clone())?;
    let now = clock.now.clone();
    host.set("now", Function::new(ctx.clone(), move || now())?)?;
    let elapsed = clock.elapsed.clone();
    host.set("elapsed", Function::new(ctx.clone(), move || elapsed())?)?;
    if let Some(random) = clock.random.clone() {
        host.set(
            "random",
            Function::new(ctx.clone(), move || (random.borrow_mut())())?,
        )?;
    }
    let shim: Function = ctx.eval(HOST_SHIM)?;
    shim.call::<_, ()>((host, clock.random.is_some()))
}

struct Api {
    begin: Persistent<Function<'static>>,
    settle: Persistent<Function<'static>>,
    run: Persistent<Function<'static>>,
    stalled: Persistent<Function<'static>>,
}

pub(super) struct QuickJsVm {
    api: Option<Api>,
    bridge: SharedBridge,
    max_stack_size: usize,
    context: Context,
    runtime: Runtime,
    persistent: bool,
}

unsafe extern "C" fn prepare_stack_trace(
    ctx: *mut qjs::JSContext,
    this: qjs::JSValue,
    argc: i32,
    argv: *mut qjs::JSValue,
    _magic: i32,
    data: *mut qjs::JSValue,
) -> qjs::JSValue {
    let mut limit = 0;
    // SAFETY: QuickJS supplies the live context, arguments, and two retained values.
    unsafe {
        if qjs::JS_ToBigUint64(ctx, &mut limit, *data.add(1)) < 0 {
            return qjs::JS_EXCEPTION;
        }
        let runtime = qjs::JS_GetRuntime(ctx);
        let limit = limit as usize;
        if limit == 0 || limit > MAX_QUICKJS_STACK_SIZE {
            return qjs::JS_Call(ctx, *data, this, argc, argv);
        }
        qjs::JS_SetMaxStackSize(runtime, (limit + STACK_TRACE_HEADROOM) as _);
        let stack = qjs::JS_Call(ctx, *data, this, argc, argv);
        qjs::JS_SetMaxStackSize(runtime, limit as _);
        stack
    }
}

fn install_stack_trace<'js>(
    ctx: &Ctx<'js>,
    max_stack_size: usize,
) -> rquickjs::Result<Function<'js>> {
    let setup: Function = ctx.eval(STACK_TRACE)?;
    let trace: Object = setup.call((PRELUDE_FILENAME,))?;
    let capture: Function = trace.get("capture")?;
    let install: Function = trace.get("install")?;
    // SAFETY: The context owns the arguments, and JS_NewCFunctionData duplicates its data values.
    let prepare = unsafe {
        let raw = ctx.as_raw().as_ptr();
        let limit = qjs::JS_NewBigUint64(raw, max_stack_size as u64);
        if qjs::JS_IsException(limit) {
            return Err(rquickjs::Error::Exception);
        }
        let limit = Value::from_raw(ctx.clone(), limit);
        let mut data = [capture.as_raw(), limit.as_raw()];
        let prepare =
            qjs::JS_NewCFunctionData(raw, Some(prepare_stack_trace), 2, 0, 2, data.as_mut_ptr());
        if qjs::JS_IsException(prepare) {
            return Err(rquickjs::Error::Exception);
        }
        Value::from_raw(ctx.clone(), prepare)
    };
    install.call::<_, ()>((prepare,))?;
    trace.get("frames")
}

fn arg_text(args: &Rest<Value<'_>>, index: usize) -> String {
    args.0.get(index).map(coerced).unwrap_or_default()
}

fn arg_optional_text(args: &Rest<Value<'_>>, index: usize) -> Option<String> {
    args.0
        .get(index)
        .filter(|value| !value.is_undefined() && !value.is_null())
        .map(coerced)
}

fn decode_bridge(args: &Rest<Value<'_>>) -> Option<BridgeEvent> {
    let kind = arg_text(args, 0);
    match kind.as_str() {
        "call" | "global" => Some(BridgeEvent::Call {
            id: args
                .0
                .get(1)
                .and_then(|value| value.as_number())
                .map(|id| id as u32)
                .unwrap_or(0),
            global: kind == "global",
            name: arg_text(args, 2),
            args: arg_optional_text(args, 3),
        }),
        "output" => {
            let output = arg_text(args, 1);
            Some(match output.as_str() {
                "image" => BridgeEvent::Output {
                    kind: OutputKind::Image,
                    data: arg_text(args, 2),
                    mime_type: Some(arg_text(args, 3)),
                },
                "console" => BridgeEvent::Output {
                    kind: OutputKind::Console,
                    data: arg_text(args, 2),
                    mime_type: None,
                },
                _ => BridgeEvent::Output {
                    kind: OutputKind::Text,
                    data: arg_text(args, 2),
                    mime_type: None,
                },
            })
        }
        "done" => {
            let ok = args
                .0
                .get(1)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            Some(if ok {
                BridgeEvent::DoneOk {
                    value: arg_optional_text(args, 2),
                    writes: arg_text(args, 3),
                }
            } else {
                BridgeEvent::DoneErr {
                    error: arg_text(args, 2),
                }
            })
        }
        _ => None,
    }
}

impl EngineVm for QuickJsVm {
    fn install_prelude(
        &mut self,
        prelude: &str,
        tools_json: &str,
        globals_json: &str,
        store_json: &str,
    ) -> Result<(), EngineError> {
        let bridge = self.bridge.clone();
        let result = self.context.with(|ctx| -> Result<Api, EngineError> {
            let installed = (|| -> rquickjs::Result<Api> {
                let bridge_function = Function::new(ctx.clone(), move |args: Rest<Value<'_>>| {
                    if let Some(event) = decode_bridge(&args) {
                        (bridge.borrow_mut())(event);
                    }
                })?
                .with_name("bridge")?;
                let stack_frames = install_stack_trace(&ctx, self.max_stack_size)?;
                let factory: Function =
                    ctx.eval_with_options(prelude, eval_options(PRELUDE_FILENAME))?;
                let api: Object = factory.call((
                    bridge_function,
                    tools_json.to_owned(),
                    globals_json.to_owned(),
                    store_json.to_owned(),
                    stack_frames,
                    self.persistent,
                ))?;
                Ok(Api {
                    begin: Persistent::save(&ctx, api.get::<_, Function>("begin")?),
                    settle: Persistent::save(&ctx, api.get::<_, Function>("settle")?),
                    run: Persistent::save(
                        &ctx,
                        api.get::<_, Function>(if self.persistent { "runRepl" } else { "run" })?,
                    ),
                    stalled: Persistent::save(&ctx, api.get::<_, Function>("stalled")?),
                })
            })();
            installed.map_err(|error| caught(&ctx, error))
        })?;
        self.api = Some(result);
        Ok(())
    }

    fn run_script(&mut self, code: &str) -> Result<(), EngineError> {
        let Some(api) = &self.api else {
            return Err(EngineError::Failed(
                "The prelude is not installed".to_owned(),
            ));
        };
        self.context.with(|ctx| {
            let options = eval_options("codemode.js");
            let compiled = if self.persistent {
                let mut options = options;
                options.promise = true;
                ctx.eval_with_options::<Promise, _>(code, options)
                    .map(|promise| promise.into_value())
            } else {
                ctx.eval_with_options::<Function, _>(format!("(async () => {{{code}\n}})"), options)
                    .map(|function| function.into_value())
            };
            let script = match compiled {
                Ok(script) => script,
                Err(rquickjs::Error::Exception) => {
                    return Err(EngineError::Compile(exception_of(&ctx.catch())));
                }
                Err(error) => return Err(failed(error)),
            };
            let run = api.run.clone().restore(&ctx).map_err(failed)?;
            run.call::<_, ()>((script,))
                .map_err(|error| caught(&ctx, error))
        })
    }

    fn settle(
        &mut self,
        id: u32,
        ok: bool,
        payload: Option<&str>,
        properties: Option<&str>,
    ) -> Result<(), EngineError> {
        let Some(api) = &self.api else {
            return Err(EngineError::Failed(
                "The prelude is not installed".to_owned(),
            ));
        };
        self.context.with(|ctx| {
            let settle = api.settle.clone().restore(&ctx).map_err(failed)?;
            settle
                .call::<_, ()>((
                    id,
                    ok,
                    payload.map(str::to_owned),
                    properties.map(str::to_owned),
                ))
                .map_err(|error| caught(&ctx, error))
        })
    }

    fn stalled(&mut self) -> Result<(), EngineError> {
        let Some(api) = &self.api else {
            return Err(EngineError::Failed(
                "The prelude is not installed".to_owned(),
            ));
        };
        self.context.with(|ctx| {
            let stalled = api.stalled.clone().restore(&ctx).map_err(failed)?;
            stalled
                .call::<_, ()>(())
                .map_err(|error| caught(&ctx, error))
        })
    }

    fn drain_jobs(&mut self) -> Result<(), EngineError> {
        self.context.with(|ctx| match ctx.drain_jobs() {
            Ok(()) => Ok(()),
            Err(error) => match error.into_value(&ctx) {
                Ok(value) => {
                    let exception = exception_of(&value);
                    Err(EngineError::Failed(format!(
                        "{}: {}",
                        exception.name, exception.message
                    )))
                }
                Err(error) => Err(failed(error)),
            },
        })
    }
}

impl QuickJsVm {
    pub(super) fn new_repl(
        config: EngineConfig,
        callbacks: EngineCallbacks,
        exhausted: Rc<Cell<bool>>,
    ) -> Result<Self, EngineError> {
        let runtime = Runtime::new_with_alloc(ReplAllocator {
            limit: config
                .memory_limit
                .filter(|limit| *limit != 0)
                .unwrap_or(usize::MAX),
            used: 0,
            exhausted,
        })
        .map_err(failed)?;
        Self::new(runtime, config, callbacks, true)
    }

    pub(super) fn begin_repl(
        &mut self,
        prelude: &str,
        tools_json: &str,
        globals_json: &str,
        store_json: &str,
    ) -> Result<(), EngineError> {
        let Some(api) = &self.api else {
            return self.install_prelude(prelude, tools_json, globals_json, store_json);
        };
        self.context.with(|ctx| {
            let begin = api.begin.clone().restore(&ctx).map_err(failed)?;
            begin
                .call((tools_json, store_json))
                .map_err(|error| caught(&ctx, error))
        })
    }

    pub(super) fn has_pending_jobs(&self) -> bool {
        self.runtime.is_job_pending()
    }
}

/// A QuickJS VM that runs plain scripts and hands back each script's completion value as text.
/// Globals persist between calls, so a caller can load a library once and call into it later.
pub struct ScriptEvaluator {
    context: Context,
    _runtime: Runtime,
}

impl ScriptEvaluator {
    pub fn new(memory_limit: Option<usize>, max_stack_size: usize) -> Result<Self, EngineError> {
        let runtime = Runtime::new().map_err(failed)?;
        if let Some(limit) = memory_limit {
            runtime.set_memory_limit(limit);
        }
        runtime.set_max_stack_size(max_stack_size);
        let context = Context::full(&runtime).map_err(failed)?;
        Ok(Self {
            context,
            _runtime: runtime,
        })
    }

    /// Runs `source` as a global script. The completion value is returned the way `String(value)` shows it.
    pub fn eval(&self, source: &str, filename: &str) -> Result<String, EngineError> {
        self.context.with(|ctx| {
            let value: rquickjs::Result<Value> =
                ctx.eval_with_options(source, eval_options(filename));
            match value {
                Ok(value) => Ok(coerced(&value)),
                Err(error) => Err(caught(&ctx, error)),
            }
        })
    }
}
