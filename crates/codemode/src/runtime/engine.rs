//! The only module that talks to QuickJS (`rquickjs`, ADR-016, rule P6). Everything else drives a
//! VM through [`Engine`] and [`EngineVm`].

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use rquickjs::convert::Coerced;
use rquickjs::function::Rest;
use rquickjs::{Context, Ctx, Function, Object, Persistent, Runtime, Value, context::EvalOptions};

const HOST_SHIM: &str = include_str!("host-shim.js");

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
        runtime.set_max_stack_size(config.max_stack_size);
        runtime.set_interrupt_handler(Some(callbacks.interrupt));
        let context = Context::full(&runtime).map_err(failed)?;
        let clock = config.clock;
        context
            .with(|ctx| install_host(&ctx, &clock))
            .map_err(|error| failed_in(&context, error))?;
        Ok(Box::new(QuickJsVm {
            api: None,
            bridge: Rc::new(RefCell::new(callbacks.bridge)),
            context,
            _runtime: runtime,
        }))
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
    settle: Persistent<Function<'static>>,
    run: Persistent<Function<'static>>,
    stalled: Persistent<Function<'static>>,
}

struct QuickJsVm {
    api: Option<Api>,
    bridge: SharedBridge,
    context: Context,
    _runtime: Runtime,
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
                let factory: Function =
                    ctx.eval_with_options(prelude, eval_options("codemode-prelude.js"))?;
                let api: Object = factory.call((
                    bridge_function,
                    tools_json.to_owned(),
                    globals_json.to_owned(),
                    store_json.to_owned(),
                ))?;
                Ok(Api {
                    settle: Persistent::save(&ctx, api.get::<_, Function>("settle")?),
                    run: Persistent::save(&ctx, api.get::<_, Function>("run")?),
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
            let compiled: rquickjs::Result<Function> = ctx.eval_with_options(
                format!("(async () => {{{code}\n}})"),
                eval_options("codemode.js"),
            );
            let function = match compiled {
                Ok(function) => function,
                Err(rquickjs::Error::Exception) => {
                    return Err(EngineError::Compile(exception_of(&ctx.catch())));
                }
                Err(error) => return Err(failed(error)),
            };
            let run = api.run.clone().restore(&ctx).map_err(failed)?;
            run.call::<_, ()>((function,))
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
