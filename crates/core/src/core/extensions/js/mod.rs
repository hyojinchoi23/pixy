mod bridge;
mod events;
mod host_io;
mod register;

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use parking_lot::Mutex;
use pixy_agent::types::AgentToolUpdateCallback;
use pixy_ext_host::{Bridge, BridgeReply, HostOptions, JsHost, Limits, Spawner};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::core::{resource_loader::ExtensionFactoryFn, session_environment::SessionEnvironment};

pub use register::JsRenderComponent;

use super::{ExtensionAPI, ExtensionContext, ExtensionResult, Subscription};

const API_SOURCE: &str = include_str!("api.js");
const TYPEBOX_SOURCE: &str = include_str!("typebox.js");
const PI_AI_SOURCE: &str = include_str!("pi_ai.js");
const PI_CODING_AGENT_SOURCE: &str = include_str!("pi_coding_agent.js");

const NO_HOST: &str = "The extension host is not running";

pub(super) struct Scope {
    pub ctx: Option<ExtensionContext>,
    pub trust: Option<crate::core::extensions::ProjectTrustContext>,
    pub signal: Option<CancellationToken>,
    pub on_update: Option<AgentToolUpdateCallback>,
    pub caller_id: Option<String>,
    pub setup: Option<crate::core::session_manager::SharedSession>,
    pub on_data: Option<crate::core::extensions::BashOutputHandler>,
}

impl Scope {
    pub fn of(ctx: ExtensionContext) -> Self {
        Self {
            ctx: Some(ctx),
            trust: None,
            signal: None,
            on_update: None,
            caller_id: None,
            setup: None,
            on_data: None,
        }
    }
}

pub(super) struct ScopeGuard {
    shared: Arc<ExtShared>,
    id: u64,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        self.shared.scopes.lock().remove(&self.id);
        self.shared.reg.release_model_streams(Some(self.id));
    }
}

pub(super) struct ExtShared {
    host: OnceLock<JsHost>,
    reset_system_prompt_options: OnceLock<u64>,
    api: Mutex<ExtensionAPI>,
    recorded: Mutex<Vec<(String, Value, Option<u64>)>>,
    recording: AtomicBool,
    forced_id: Mutex<Option<u64>>,
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    fallback_environment: SessionEnvironment,
    pub spawn: Spawner,
    scopes: Mutex<HashMap<u64, Scope>>,
    next_scope: AtomicU64,
    subscriptions: Mutex<HashMap<u64, Subscription>>,
    next_subscription: AtomicU64,
    reg: register::RegState,
}

impl ExtShared {
    pub fn host(&self) -> ExtensionResult<&JsHost> {
        self.host.get().ok_or_else(|| NO_HOST.to_owned())
    }

    fn enter(self: &Arc<Self>, scope: Scope) -> ScopeGuard {
        let id = self.next_scope.fetch_add(1, Ordering::Relaxed);
        self.scopes.lock().insert(id, scope);
        ScopeGuard {
            shared: self.clone(),
            id,
        }
    }

    pub async fn invoke(
        self: &Arc<Self>,
        handler: u64,
        scope: Scope,
        payload: Value,
    ) -> ExtensionResult<Value> {
        let guard = self.enter(scope);
        self.host()?.invoke(handler, guard.id, &payload).await
    }

    pub fn invoke_blocking(
        self: &Arc<Self>,
        handler: u64,
        scope: Scope,
        payload: Value,
    ) -> ExtensionResult<Value> {
        futures::executor::block_on(self.invoke(handler, scope, payload))
    }

    pub fn invoke_queued(
        self: &Arc<Self>,
        handler: u64,
        scope: Scope,
        payload: Value,
    ) -> ExtensionResult<futures::future::BoxFuture<'static, ExtensionResult<Value>>> {
        let guard = self.enter(scope);
        let queued = self.host()?.invoke_queued(handler, guard.id, &payload)?;
        Ok(Box::pin(async move {
            let reply = queued.await;
            drop(guard);
            reply
        }))
    }

    pub fn spawn_invoke(self: &Arc<Self>, handler: u64, payload: Value) {
        let shared = self.clone();
        let Ok(ctx) = shared.api().context() else {
            return;
        };
        (self.spawn)(Box::pin(async move {
            let _ = shared.invoke(handler, Scope::of(ctx), payload).await;
        }));
    }

    pub fn context(&self, scope: u64) -> ExtensionResult<ExtensionContext> {
        match self.scopes.lock().get(&scope) {
            Some(scope) => scope
                .ctx
                .clone()
                .ok_or_else(|| "This context is not available here".to_owned()),
            None => self.api().context(),
        }
    }

    pub fn ui(
        &self,
        scope: u64,
    ) -> ExtensionResult<Arc<dyn crate::core::extensions::ExtensionUIContext>> {
        let trust = self
            .with_scope(scope, |entry| entry.trust.clone())
            .flatten();
        match trust {
            Some(trust) => Ok(trust
                .ui
                .unwrap_or_else(|| Arc::new(crate::core::extensions::NoUi))),
            None => self.context(scope)?.ui(),
        }
    }

    pub fn with_scope<T>(&self, scope: u64, read: impl FnOnce(&Scope) -> T) -> Option<T> {
        self.scopes.lock().get(&scope).map(read)
    }

    pub fn api(&self) -> ExtensionAPI {
        self.api.lock().clone()
    }

    pub fn runner_alive(&self) -> bool {
        self.api().runner().is_ok()
    }

    pub fn record(&self, name: &str, arg: Value, id: Option<u64>) {
        if self.recording.load(Ordering::Relaxed) {
            self.recorded.lock().push((name.to_owned(), arg, id));
        }
    }

    pub fn environment(&self) -> SessionEnvironment {
        self.api()
            .context()
            .and_then(|context| context.environment())
            .unwrap_or_else(|_| self.fallback_environment.clone())
    }

    fn rebind(self: &Arc<Self>, api: ExtensionAPI) -> ExtensionResult<()> {
        if let Some(&reset) = self.reset_system_prompt_options.get() {
            futures::executor::block_on(self.host()?.invoke(reset, 0, &Value::Null))?;
        }
        *self.api.lock() = api;
        self.reg.release_model_streams(None);
        let stale: Vec<Subscription> = self.subscriptions.lock().drain().map(|(_, s)| s).collect();
        for subscription in stale {
            subscription.unsubscribe();
        }
        let records = self.recorded.lock().clone();
        for (name, arg, id) in records {
            *self.forced_id.lock() = id;
            bridge::replay(self, &name, arg)?;
            *self.forced_id.lock() = None;
        }
        Ok(())
    }

    pub fn keep(&self, subscription: Subscription) -> u64 {
        let forced = self.forced_id.lock().take();
        let id = forced.unwrap_or_else(|| self.next_subscription.fetch_add(1, Ordering::Relaxed));
        self.subscriptions.lock().insert(id, subscription);
        id
    }

    pub fn release(&self, id: u64) {
        let removed = self.subscriptions.lock().remove(&id);
        if let Some(subscription) = removed {
            subscription.unsubscribe();
        }
    }
}

fn helper_runtime() -> ExtensionResult<(Spawner, tokio::sync::oneshot::Sender<()>)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Cannot start the extension runtime: {error}"))?;
    let handle = runtime.handle().clone();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("pixy-ext-io".to_owned())
        .spawn(move || {
            runtime.block_on(async {
                let _ = stopped.await;
            });
            runtime.shutdown_background();
        })
        .map_err(|error| format!("Cannot start the extension runtime thread: {error}"))?;
    let spawn: Spawner = Arc::new(move |future| {
        handle.spawn(future);
    });
    Ok((spawn, stop))
}

fn virtual_modules() -> Vec<(String, String)> {
    let mut modules = Vec::new();
    for name in ["typebox", "@sinclair/typebox"] {
        modules.push((name.to_owned(), TYPEBOX_SOURCE.to_owned()));
    }
    for scope in ["@earendil-works", "@mariozechner"] {
        modules.push((format!("{scope}/pi-ai"), PI_AI_SOURCE.to_owned()));
        modules.push((
            format!("{scope}/pi-coding-agent"),
            PI_CODING_AGENT_SOURCE.to_owned(),
        ));
    }
    modules
}

fn bridge_for(shared: Weak<ExtShared>) -> Bridge {
    Arc::new(move |name, scope, arg| match shared.upgrade() {
        Some(shared) => bridge::dispatch(&shared, name, scope, arg),
        None => BridgeReply::Ready(Err("The extension is no longer loaded".to_owned())),
    })
}

fn start_extension(
    path: &Path,
    environment: &SessionEnvironment,
    api: ExtensionAPI,
) -> ExtensionResult<Arc<ExtShared>> {
    let (spawn, stop) = helper_runtime()?;
    let shared = Arc::new(ExtShared {
        host: OnceLock::new(),
        reset_system_prompt_options: OnceLock::new(),
        api: Mutex::new(api),
        recorded: Mutex::default(),
        recording: AtomicBool::new(true),
        forced_id: Mutex::new(None),
        stop: Mutex::new(Some(stop)),
        fallback_environment: environment.clone(),
        spawn,
        scopes: Mutex::default(),
        next_scope: AtomicU64::new(1),
        subscriptions: Mutex::default(),
        next_subscription: AtomicU64::new(1),
        reg: register::RegState::default(),
    });
    let host = JsHost::start(HostOptions {
        limits: Limits::default(),
        bootstrap: API_SOURCE.to_owned(),
        modules: virtual_modules(),
        bridge: bridge_for(Arc::downgrade(&shared)),
        spawn: shared.spawn.clone(),
        enter: tokio::runtime::Handle::try_current().ok(),
    })?;
    if shared.host.set(host).is_err() {
        return Err(NO_HOST.to_owned());
    }
    shared.host()?.load(path)?;
    shared.recording.store(false, Ordering::Relaxed);
    Ok(shared)
}

impl Drop for ExtShared {
    fn drop(&mut self) {
        self.reg.release_model_streams(None);
        if let Some(stop) = self.stop.lock().take() {
            let _ = stop.send(());
        }
    }
}

pub fn extension_factory(
    path: std::path::PathBuf,
    environment: SessionEnvironment,
) -> ExtensionFactoryFn {
    let loaded: Arc<Mutex<Option<Arc<ExtShared>>>> = Arc::default();
    Arc::new(move |api| {
        let mut slot = loaded.lock();
        match slot.as_ref() {
            Some(shared) if !shared.runner_alive() => shared.rebind(api),
            Some(_) => {
                start_extension(&path, &environment, api)?;
                Ok(())
            }
            None => {
                *slot = Some(start_extension(&path, &environment, api)?);
                Ok(())
            }
        }
    })
}
