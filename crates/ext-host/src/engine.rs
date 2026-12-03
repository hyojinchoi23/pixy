//! The only module that talks to QuickJS (`rquickjs`, ADR-016, rule P6). The VM lives on one
//! dedicated thread per host and is driven by [`Command`] messages.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{Receiver, Sender},
    time::{Duration, Instant},
};

use futures::channel::oneshot;
use rquickjs::{
    Context, Ctx, Function, Module, Object, Persistent, Runtime, Value as JsValue,
    context::EvalOptions,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
};
use serde_json::{Value, json};

use crate::{
    host::{Bridge, BridgeReply, HostOptions, Spawner},
    modules::ModuleTable,
};

const PRELUDE: &str = include_str!("prelude.js");

pub(crate) enum Command {
    Load {
        invocation: u64,
        entry: PathBuf,
        reply: Sender<Result<(), String>>,
    },
    Invoke {
        invocation: u64,
        handler: u64,
        scope: u64,
        payload: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    Settle {
        id: u32,
        result: Result<Value, String>,
    },
    Shutdown,
}

enum Reply {
    Invoke(oneshot::Sender<Result<String, String>>),
    Load(Sender<Result<(), String>>),
}

struct Shared {
    bridge: Bridge,
    spawn: Spawner,
    inbox: Sender<Command>,
    replies: RefCell<HashMap<u64, Reply>>,
    ready: RefCell<VecDeque<(u32, Result<Value, String>)>>,
    pending_async: Cell<usize>,
    timed_out: Cell<bool>,
    job_error: RefCell<Option<String>>,
    current: Cell<Option<u64>>,
    owners: RefCell<HashMap<u32, u64>>,
    cancelled: RefCell<std::collections::HashSet<u32>>,
    aborts: RefCell<HashMap<u32, futures::future::AbortHandle>>,
}

struct Api {
    settle: Persistent<Function<'static>>,
    invoke: Persistent<Function<'static>>,
    run_factory: Persistent<Function<'static>>,
    cancel: Persistent<Function<'static>>,
}

struct Vm {
    api: Api,
    shared: Rc<Shared>,
    deadline: Rc<Cell<Option<Instant>>>,
    slice: Duration,
    table: ModuleTable,
    context: Context,
    runtime: Runtime,
}

struct TableResolver(ModuleTable);

impl Resolver for TableResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        self.0
            .resolve(base, name)
            .map_err(|message| rquickjs::Error::new_resolving_message(base, name, message))
    }
}

struct TableLoader(ModuleTable);

impl Loader for TableLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self
            .0
            .source(name)
            .map_err(|message| rquickjs::Error::new_loading_message(name, message))?;
        Module::declare(ctx.clone(), name, source)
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

fn coerced(value: &JsValue<'_>) -> String {
    value
        .get::<rquickjs::convert::Coerced<String>>()
        .map(|text| text.0)
        .unwrap_or_default()
}

fn property(object: &Object<'_>, key: &str) -> Option<String> {
    match object.get::<_, JsValue>(key) {
        Ok(value) if value.is_undefined() => None,
        Ok(value) => Some(coerced(&value)),
        Err(_) => None,
    }
}

fn exception_text(value: &JsValue<'_>) -> String {
    match value.as_object() {
        Some(object) => {
            let name = property(object, "name").unwrap_or_else(|| "Error".to_owned());
            let message = property(object, "message").unwrap_or_default();
            if name == "Error" {
                message
            } else {
                format!("{name}: {message}")
            }
        }
        None => coerced(value),
    }
}

fn describe(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if matches!(error, rquickjs::Error::Exception) {
        exception_text(&ctx.catch())
    } else {
        error.to_string()
    }
}

fn parse(arg: &str) -> Value {
    serde_json::from_str(arg).unwrap_or(Value::Null)
}

fn host_call(shared: &Shared, name: &str, scope: f64, arg: &str) -> String {
    let reply = match (shared.bridge)(name, scope as u64, parse(arg)) {
        BridgeReply::Ready(result) => result,
        BridgeReply::Pending(_) => Err(format!("Host call \"{name}\" is asynchronous")),
    };
    match reply {
        Ok(value) => json!({ "ok": value }).to_string(),
        Err(message) => json!({ "err": message }).to_string(),
    }
}

fn host_call_async(shared: &Shared, id: u32, name: &str, scope: f64, arg: &str) {
    let value = parse(arg);
    let reply = if name == "timer.sleep" {
        let millis = value.as_f64().unwrap_or(0.0).max(0.0) as u64;
        BridgeReply::Pending(Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(millis)).await;
            Ok(Value::Null)
        }))
    } else {
        (shared.bridge)(name, scope as u64, value)
    };
    if let Some(invocation) = shared.current.get() {
        shared.owners.borrow_mut().insert(id, invocation);
    }
    match reply {
        BridgeReply::Ready(result) => shared.ready.borrow_mut().push_back((id, result)),
        BridgeReply::Pending(future) => {
            shared.pending_async.set(shared.pending_async.get() + 1);
            let inbox = shared.inbox.clone();
            let (work, handle) = futures::future::abortable(future);
            shared.aborts.borrow_mut().insert(id, handle);
            (shared.spawn)(Box::pin(async move {
                if let Ok(result) = work.await {
                    let _ = inbox.send(Command::Settle { id, result });
                }
            }));
        }
    }
}

fn host_done(shared: &Shared, invocation: f64, ok: bool, json: String) {
    let Some(reply) = shared.replies.borrow_mut().remove(&(invocation as u64)) else {
        return;
    };
    match reply {
        Reply::Invoke(sender) => {
            let _ = sender.send(if ok { Ok(json) } else { Err(json) });
        }
        Reply::Load(sender) => {
            let _ = sender.send(if ok { Ok(()) } else { Err(json) });
        }
    }
}

fn install(ctx: &Ctx<'_>, shared: &Rc<Shared>, bootstrap: &str) -> Result<Api, String> {
    let installed = (|| -> rquickjs::Result<Api> {
        let native = Object::new(ctx.clone())?;
        let state = shared.clone();
        native.set(
            "call",
            Function::new(
                ctx.clone(),
                move |name: String, scope: f64, arg: String| -> String {
                    host_call(&state, &name, scope, &arg)
                },
            )?,
        )?;
        let state = shared.clone();
        native.set(
            "callAsync",
            Function::new(
                ctx.clone(),
                move |id: f64, name: String, scope: f64, arg: String| {
                    host_call_async(&state, id as u32, &name, scope, &arg);
                },
            )?,
        )?;
        let state = shared.clone();
        native.set(
            "done",
            Function::new(ctx.clone(), move |id: f64, ok: bool, json: String| {
                host_done(&state, id, ok, json);
            })?,
        )?;
        let bootstrap: Function =
            ctx.eval_with_options(bootstrap, eval_options("pixy-bootstrap.js"))?;
        let prelude: Function = ctx.eval_with_options(PRELUDE, eval_options("pixy-prelude.js"))?;
        let api: Object = prelude.call((native, bootstrap))?;
        Ok(Api {
            settle: Persistent::save(ctx, api.get::<_, Function>("settle")?),
            invoke: Persistent::save(ctx, api.get::<_, Function>("invoke")?),
            run_factory: Persistent::save(ctx, api.get::<_, Function>("runFactory")?),
            cancel: Persistent::save(ctx, api.get::<_, Function>("cancel")?),
        })
    })();
    installed.map_err(|error| describe(ctx, error))
}

impl Vm {
    fn new(
        options: &HostOptions,
        table: ModuleTable,
        inbox: Sender<Command>,
    ) -> Result<Self, String> {
        let shared = Rc::new(Shared {
            bridge: options.bridge.clone(),
            spawn: options.spawn.clone(),
            inbox,
            replies: RefCell::default(),
            ready: RefCell::default(),
            pending_async: Cell::new(0),
            timed_out: Cell::new(false),
            job_error: RefCell::default(),
            current: Cell::new(None),
            owners: RefCell::default(),
            cancelled: RefCell::default(),
            aborts: RefCell::default(),
        });
        let deadline: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let runtime = Runtime::new().map_err(|error| error.to_string())?;
        runtime.set_memory_limit(options.limits.memory_bytes);
        runtime.set_max_stack_size(options.limits.stack_bytes);
        let guard_deadline = deadline.clone();
        let guard_shared = shared.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let expired = guard_deadline
                .get()
                .is_some_and(|limit| Instant::now() >= limit);
            if expired {
                guard_shared.timed_out.set(true);
            }
            expired
        })));
        let table_for_vm = table.clone();
        runtime.set_loader(TableResolver(table.clone()), TableLoader(table));
        let context = Context::full(&runtime).map_err(|error| error.to_string())?;
        let api = context.with(|ctx| install(&ctx, &shared, &options.bootstrap))?;
        Ok(Self {
            api,
            shared,
            deadline,
            slice: options.limits.slice,
            table: table_for_vm,
            context,
            runtime,
        })
    }

    fn begin(&self) {
        self.shared.timed_out.set(false);
        *self.shared.job_error.borrow_mut() = None;
        self.deadline.set(Some(Instant::now() + self.slice));
    }

    fn end(&self) {
        self.deadline.set(None);
    }

    fn reply_error(&self, invocation: u64, message: String) {
        if let Some(reply) = self.shared.replies.borrow_mut().remove(&invocation) {
            match reply {
                Reply::Invoke(sender) => {
                    let _ = sender.send(Err(message));
                }
                Reply::Load(sender) => {
                    let _ = sender.send(Err(message));
                }
            }
        }
    }

    fn fail_all(&self, message: &str) {
        let replies: Vec<_> = self.shared.replies.borrow_mut().drain().collect();
        for (_, reply) in replies {
            match reply {
                Reply::Invoke(sender) => {
                    let _ = sender.send(Err(message.to_owned()));
                }
                Reply::Load(sender) => {
                    let _ = sender.send(Err(message.to_owned()));
                }
            }
        }
    }

    fn drain(&self) {
        while self.runtime.is_job_pending() {
            self.context.with(|ctx| {
                if let Err(error) = ctx.drain_jobs() {
                    let text = match error.into_value(&ctx) {
                        Ok(value) => exception_text(&value),
                        Err(error) => error.to_string(),
                    };
                    *self.shared.job_error.borrow_mut() = Some(text);
                }
            });
            if self.shared.timed_out.get() {
                return;
            }
        }
    }

    fn pump(&self) {
        loop {
            self.drain();
            if self.shared.timed_out.get() {
                let limit = self.slice.as_secs();
                if let Some(invocation) = self.shared.current.get() {
                    self.fail_invocation(
                        invocation,
                        format!("The extension ran longer than the {limit} second time limit"),
                    );
                }
                return;
            }
            let next = self.shared.ready.borrow_mut().pop_front();
            match next {
                Some((id, result)) => self.settle_owned(id, result),
                None if self.runtime.is_job_pending() => {}
                None => return,
            }
        }
    }

    fn fail_invocation(&self, invocation: u64, message: String) {
        self.reply_error(invocation, message);
        let owned: Vec<u32> = self
            .shared
            .owners
            .borrow()
            .iter()
            .filter(|(_, owner)| **owner == invocation)
            .map(|(id, _)| *id)
            .collect();
        for id in owned {
            self.shared.owners.borrow_mut().remove(&id);
            self.shared.cancelled.borrow_mut().insert(id);
            if let Some(handle) = self.shared.aborts.borrow_mut().remove(&id) {
                handle.abort();
                self.shared
                    .pending_async
                    .set(self.shared.pending_async.get().saturating_sub(1));
            }
            self.context.with(|ctx| {
                if let Ok(cancel) = self.api.cancel.clone().restore(&ctx) {
                    let _ = cancel.call::<_, ()>((f64::from(id),));
                }
            });
        }
    }

    fn settle_owned(&self, id: u32, result: Result<Value, String>) {
        if self.shared.cancelled.borrow_mut().remove(&id) {
            return;
        }
        let owner = self.shared.owners.borrow_mut().remove(&id);
        if let Some(owner) = owner {
            self.shared.current.set(Some(owner));
        }
        self.settle(id, result);
    }

    fn settle(&self, id: u32, result: Result<Value, String>) {
        let (ok, json) = match result {
            Ok(value) => (true, value.to_string()),
            Err(message) => (false, message),
        };
        self.context.with(|ctx| {
            let Ok(settle) = self.api.settle.clone().restore(&ctx) else {
                return;
            };
            let _ = settle.call::<_, ()>((f64::from(id), ok, json));
        });
    }

    fn load(&self, invocation: u64, entry: &PathBuf, reply: Sender<Result<(), String>>) {
        self.shared
            .replies
            .borrow_mut()
            .insert(invocation, Reply::Load(reply));
        let started = self
            .context
            .with(|ctx| self.start_factory(&ctx, invocation, entry));
        if let Err(message) = started {
            self.reply_error(invocation, message);
            return;
        }
        self.pump();
        if self.shared.pending_async.get() == 0 {
            self.reply_error(
                invocation,
                "The extension factory did not finish during loading".to_owned(),
            );
        }
    }

    fn start_factory(&self, ctx: &Ctx<'_>, invocation: u64, entry: &PathBuf) -> Result<(), String> {
        let path = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.clone());
        let name = path.to_string_lossy().into_owned();
        let source = self.table.source(&name)?;
        let module = Module::declare(ctx.clone(), name.clone(), source)
            .map_err(|error| describe(ctx, error))?;
        let (module, promise) = module.eval().map_err(|error| describe(ctx, error))?;
        let _ = ctx.drain_jobs();
        if self.shared.timed_out.get() {
            return Err("The extension ran longer than the time limit while loading".to_owned());
        }
        match promise.result::<JsValue>() {
            Some(Err(error)) => return Err(describe(ctx, error)),
            Some(Ok(_)) => {}
            None => return Err("The extension module did not finish evaluating".to_owned()),
        }
        let invalid = || format!("Extension does not export a valid factory function: {name}");
        let factory = module.get::<_, JsValue>("default").map_err(|_| invalid())?;
        if !factory.is_function() {
            return Err(invalid());
        }
        let run = self
            .api
            .run_factory
            .clone()
            .restore(ctx)
            .map_err(|error| describe(ctx, error))?;
        run.call::<_, ()>((invocation as f64, factory))
            .map_err(|error| describe(ctx, error))
    }

    fn invoke(&self, invocation: u64, handler: u64, scope: u64, payload: String) {
        let started = self.context.with(|ctx| -> Result<(), String> {
            let invoke = self
                .api
                .invoke
                .clone()
                .restore(&ctx)
                .map_err(|error| describe(&ctx, error))?;
            invoke
                .call::<_, ()>((invocation as f64, handler as f64, scope as f64, payload))
                .map_err(|error| describe(&ctx, error))
        });
        if let Err(message) = started {
            self.reply_error(invocation, message);
        }
    }

    fn serve(&self, inbox: Receiver<Command>) {
        while let Ok(command) = inbox.recv() {
            self.begin();
            match command {
                Command::Shutdown => break,
                Command::Load {
                    invocation,
                    entry,
                    reply,
                } => {
                    self.shared.current.set(Some(invocation));
                    self.load(invocation, &entry, reply);
                }
                Command::Invoke {
                    invocation,
                    handler,
                    scope,
                    payload,
                    reply,
                } => {
                    self.shared
                        .replies
                        .borrow_mut()
                        .insert(invocation, Reply::Invoke(reply));
                    self.shared.current.set(Some(invocation));
                    self.invoke(invocation, handler, scope, payload);
                }
                Command::Settle { id, result } => {
                    if self.shared.aborts.borrow_mut().remove(&id).is_some() {
                        self.shared
                            .pending_async
                            .set(self.shared.pending_async.get().saturating_sub(1));
                    }
                    self.settle_owned(id, result);
                }
            }
            self.pump();
            self.fail_stranded();
            self.shared.current.set(None);
            self.end();
        }
    }

    fn fail_stranded(&self) {
        let stranded = self.shared.pending_async.get() == 0
            && self.shared.ready.borrow().is_empty()
            && !self.runtime.is_job_pending();
        if stranded {
            let reason = self
                .shared
                .job_error
                .borrow_mut()
                .take()
                .unwrap_or_else(|| {
                    "The extension handler stopped without producing a result".to_owned()
                });
            self.fail_all(&reason);
        }
    }
}

pub(crate) fn run_vm(
    options: HostOptions,
    sender: Sender<Command>,
    inbox: Receiver<Command>,
    ready: Sender<Result<(), String>>,
) {
    let table = ModuleTable::new(options.modules.clone());
    let _entered = options.enter.as_ref().map(tokio::runtime::Handle::enter);
    match Vm::new(&options, table, sender) {
        Ok(vm) => {
            let _ = ready.send(Ok(()));
            vm.serve(inbox);
        }
        Err(message) => {
            let _ = ready.send(Err(message));
        }
    }
}
