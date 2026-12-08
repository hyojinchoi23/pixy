mod context;
mod dispatch;

use std::{
    any::{Any, TypeId},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::core::session_environment::SessionEnvironment;

use super::registration::{Extension, RuntimeChange};
use super::types::*;

pub use super::registration::ExtensionAPI;

fn stale_context_message() -> String {
    format!(
        "This extension ctx is stale after session replacement or reload. Do not use a captured {} or command ctx after ctx.newSession(), ctx.fork(), ctx.switchSession(), or ctx.reload(). For newSession, fork, and switchSession, move post-replacement work into withSession and use the ctx passed to withSession. For reload, do not use the old ctx after await ctx.reload().",
        pixy_identity::EXTENSION_FACTORY_PARAMETER,
    )
}

const RESERVED_KEYBINDINGS: &[&str] = &[
    "app.interrupt",
    "app.clear",
    "app.exit",
    "app.suspend",
    "app.thinking.cycle",
    "app.model.cycleForward",
    "app.model.cycleBackward",
    "app.model.select",
    "app.tools.expand",
    "app.thinking.toggle",
    "app.editor.external",
    "app.message.copy",
    "app.message.followUp",
    "tui.input.submit",
    "tui.select.confirm",
    "tui.select.cancel",
    "tui.input.copy",
    "tui.editor.deleteToLineEnd",
];

pub(super) type ExtensionHandler<E> = dyn for<'a> Fn(
        &'a mut E,
        &'a <E as ExtensionEvent>::Context,
    ) -> ExtensionFuture<'a, Option<<E as ExtensionEvent>::Output>>
    + Send
    + Sync;

pub(super) struct RegisteredHandler<E: ExtensionEvent>(pub Arc<ExtensionHandler<E>>);

pub(super) type EventBusHandler = dyn Fn(Arc<Value>) -> ExtensionFuture<'static, ()> + Send + Sync;
pub type ExtensionErrorListener = dyn Fn(&ExtensionError) + Send + Sync;
type Notification = Box<dyn FnOnce(ExtensionRunner) -> BoxFuture<'static, ()> + Send>;

pub struct Subscription {
    pub(super) remove: Box<dyn Fn() + Send + Sync>,
}

impl Subscription {
    pub fn unsubscribe(&self) {
        (self.remove)();
    }
}

#[derive(Default)]
pub(super) struct RunnerState {
    pub extensions: IndexMap<u64, Extension>,
    pub next_id: u64,
    pub flag_values: IndexMap<String, FlagValue>,
    pub core: Option<Arc<CoreBindings>>,
    pub commands: Arc<ExtensionCommandContextActions>,
    pub ui: Option<Arc<dyn ExtensionUIContext>>,
    pub mode: ExtensionMode,
    pub stale: Option<String>,
    pub pending_providers: Vec<(PathBuf, RuntimeChange)>,
    pub virtual_models: IndexMap<(String, String), VirtualModelDefinition>,
    pub mcp_servers: IndexMap<String, RegisteredMcpServer>,
    pub mcp_server_names: Vec<String>,
    pub reported_mcp_servers: HashSet<String>,
    pub listeners: IndexMap<u64, Arc<ExtensionErrorListener>>,
    pub bus: HashMap<String, IndexMap<u64, (PathBuf, Arc<EventBusHandler>)>>,
    pub shortcut_diagnostics: Vec<ResourceDiagnostic>,
    ui_prompt: Option<(usize, UiPrompt)>,
    notifications: Option<mpsc::UnboundedSender<Notification>>,
}

impl RunnerState {
    pub(super) fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub(super) fn check_active(&self) -> ExtensionResult<()> {
        match &self.stale {
            Some(message) => Err(message.clone()),
            None => Ok(()),
        }
    }

    fn active_extensions(&self) -> impl Iterator<Item = &Extension> {
        self.extensions
            .values()
            .filter(|extension| !extension.loading)
    }
}

pub(super) struct RunnerInner {
    pub environment: SessionEnvironment,
    pub state: Mutex<RunnerState>,
}

pub struct ExtensionRunner {
    pub(super) inner: Arc<RunnerInner>,
}

impl ExtensionRunner {
    pub(crate) fn mcp_server_names(&self) -> Vec<String> {
        self.inner.state.lock().mcp_server_names.clone()
    }

    pub fn new(environment: SessionEnvironment) -> Self {
        Self {
            inner: Arc::new(RunnerInner {
                environment,
                state: Mutex::default(),
            }),
        }
    }

    pub(super) fn upgrade(inner: &Weak<RunnerInner>) -> ExtensionResult<Self> {
        let inner = inner.upgrade().ok_or_else(stale_context_message)?;
        inner.state.lock().check_active()?;
        Ok(Self { inner })
    }

    pub fn register_extension(
        &self,
        path: impl Into<PathBuf>,
        factory: impl FnOnce(ExtensionAPI) -> ExtensionResult<()>,
    ) -> ExtensionResult<()> {
        let load = self.begin_registration(path.into())?;
        let result = factory(load.api());
        load.finish(result)
    }

    pub async fn register_extension_async<F>(
        &self,
        path: impl Into<PathBuf>,
        factory: impl FnOnce(ExtensionAPI) -> F,
    ) -> ExtensionResult<()>
    where
        F: Future<Output = ExtensionResult<()>>,
    {
        let load = self.begin_registration(path.into())?;
        let result = factory(load.api()).await;
        load.finish(result)
    }

    pub async fn bind_core(&self, bindings: CoreBindings) -> ExtensionResult<()> {
        let mut pending = {
            let mut state = self.inner.state.lock();
            state.check_active()?;
            state.core = Some(Arc::new(bindings));
            std::mem::take(&mut state.pending_providers)
        };
        pending.sort_by_key(|(_, change)| change.bind_order());
        for (path, change) in pending {
            let event = change.event_name();
            if let Err(error) = self.apply_runtime_change(&path, change) {
                self.report(&path, event, error);
            }
        }
        Ok(())
    }

    pub fn bind_command_context(&self, actions: Option<ExtensionCommandContextActions>) {
        self.inner.state.lock().commands = Arc::new(actions.unwrap_or_default());
    }

    pub fn set_ui_context(&self, ui: Option<Arc<dyn ExtensionUIContext>>, mode: ExtensionMode) {
        let mut state = self.inner.state.lock();
        state.ui = ui;
        state.mode = mode;
    }

    pub fn has_ui(&self) -> bool {
        self.inner.state.lock().ui.is_some()
    }

    pub fn invalidate(&self, message: Option<String>) {
        let subscriptions = {
            let mut state = self.inner.state.lock();
            if state.stale.is_some() {
                return;
            }
            state.stale = Some(message.unwrap_or_else(stale_context_message));
            state.notifications = None;
            std::mem::take(&mut state.bus)
        };
        drop(subscriptions);
    }

    pub fn create_context(&self) -> ExtensionContext {
        ExtensionContext {
            inner: Arc::downgrade(&self.inner),
            prompt: None,
        }
    }

    pub fn create_command_context(&self) -> ExtensionCommandContext {
        ExtensionCommandContext {
            session: self.create_context(),
        }
    }

    pub fn create_tool_context(
        &self,
        tool_call_id: impl Into<String>,
        signal: Option<tokio_util::sync::CancellationToken>,
    ) -> ExtensionToolContext {
        ExtensionToolContext {
            session: self.create_context(),
            caller_id: tool_call_id.into(),
            signal,
        }
    }

    pub(super) fn queue_notification<E: SessionEvent>(&self, event: E) {
        let notification: Notification = Box::new(move |runner| {
            Box::pin(async move {
                runner.emit(event).await;
            })
        });
        let mut state = self.inner.state.lock();
        if state.stale.is_some() {
            return;
        }
        let notification = match &state.notifications {
            Some(sender) => match sender.send(notification) {
                Ok(()) => return,
                Err(error) => error.0,
            },
            None => notification,
        };
        let (sender, mut receiver) = mpsc::unbounded_channel::<Notification>();
        if sender.send(notification).is_err() {
            return;
        }
        state.notifications = Some(sender);
        drop(state);

        let inner = Arc::downgrade(&self.inner);
        let worker = async move {
            let mut active = FuturesUnordered::new();
            loop {
                tokio::select! {
                    biased;
                    Some(()) = active.next() => {}
                    notification = receiver.recv() => {
                        let Some(notification) = notification else { break };
                        let Ok(runner) = Self::upgrade(&inner) else { break };
                        active.push(notification(runner));
                    }
                }
            }
            while active.next().await.is_some() {}
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(worker);
        } else {
            std::thread::spawn(|| futures::executor::block_on(worker));
        }
    }

    pub fn on_error(
        &self,
        listener: impl Fn(&ExtensionError) + Send + Sync + 'static,
    ) -> Subscription {
        let mut state = self.inner.state.lock();
        let id = state.next_id();
        state.listeners.insert(id, Arc::new(listener));
        let inner = Arc::downgrade(&self.inner);
        Subscription {
            remove: Box::new(move || {
                if let Some(inner) = inner.upgrade() {
                    let listener = inner.state.lock().listeners.shift_remove(&id);
                    drop(listener);
                }
            }),
        }
    }

    pub fn emit_error(&self, error: ExtensionError) {
        let listeners: Vec<_> = self
            .inner
            .state
            .lock()
            .listeners
            .values()
            .cloned()
            .collect();
        for listener in listeners {
            listener(&error);
        }
    }

    pub(super) fn report(&self, extension_path: &Path, event: &str, error: String) {
        self.emit_error(ExtensionError {
            extension_path: extension_path.into(),
            event: event.into(),
            error,
        });
    }

    pub fn has_handlers<E: ExtensionEvent>(&self) -> bool {
        self.inner
            .state
            .lock()
            .active_extensions()
            .any(|ext| ext.handlers.contains_key(&TypeId::of::<E>()))
    }

    fn snapshot<E: ExtensionEvent>(&self) -> Vec<(PathBuf, Arc<ExtensionHandler<E>>)> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .flat_map(|ext| {
                ext.handlers
                    .get(&TypeId::of::<E>())
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, handler)| {
                        let handler: &dyn Any = handler.as_ref();
                        let handler = handler.downcast_ref::<RegisteredHandler<E>>()?;
                        Some((ext.path.clone(), handler.0.clone()))
                    })
            })
            .collect()
    }

    pub fn get_extension_paths(&self) -> Vec<PathBuf> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .map(|ext| ext.path.clone())
            .collect()
    }

    pub fn get_all_registered_tools(&self) -> Vec<RegisteredTool> {
        let state = self.inner.state.lock();
        let mut tools = IndexMap::new();
        for (name, tool) in state.active_extensions().flat_map(|ext| &ext.tools) {
            tools.entry(name).or_insert(tool);
        }
        tools.into_values().cloned().collect()
    }

    pub fn get_agent_loop(&self) -> Option<Arc<dyn AgentLoopDriver>> {
        let state = self.inner.state.lock();
        let first = |builtin: bool| {
            state
                .active_extensions()
                .filter(|ext| ext.builtin == builtin)
                .find_map(|ext| ext.agent_loop.clone())
        };
        first(false).or_else(|| first(true))
    }

    pub fn get_tool_definition(&self, name: &str) -> Option<Arc<ToolDefinition>> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .find_map(|ext| ext.tools.get(name).map(|tool| tool.definition.clone()))
    }

    pub fn get_flags(&self) -> IndexMap<String, ExtensionFlag> {
        let state = self.inner.state.lock();
        let mut flags = IndexMap::new();
        for (name, flag) in state.active_extensions().flat_map(|ext| &ext.flags) {
            flags.entry(name.clone()).or_insert_with(|| flag.clone());
        }
        flags
    }

    pub fn set_flag_value(&self, name: impl Into<String>, value: FlagValue) {
        self.inner
            .state
            .lock()
            .flag_values
            .insert(name.into(), value);
    }

    pub fn get_flag_values(&self) -> IndexMap<String, FlagValue> {
        self.inner.state.lock().flag_values.clone()
    }

    pub fn get_shortcuts(
        &self,
        resolved: &KeybindingsConfig,
    ) -> IndexMap<String, ExtensionShortcut> {
        let mut builtins = HashMap::new();
        for (action, keys) in resolved {
            let reserved = RESERVED_KEYBINDINGS.contains(&action.as_str());
            for key in keys {
                let binding = builtins
                    .entry(key.to_lowercase())
                    .or_insert((action, reserved));
                if !binding.1 || reserved {
                    *binding = (action, reserved);
                }
            }
        }
        let mut state = self.inner.state.lock();
        let mut diagnostics = Vec::new();
        let mut shortcuts: IndexMap<String, ExtensionShortcut> = IndexMap::new();
        for shortcut in state
            .active_extensions()
            .flat_map(|ext| ext.shortcuts.values())
        {
            let key = &shortcut.shortcut;
            let path = shortcut.extension_path.display();
            let normalized = key.to_lowercase();
            let mut warn = |message| {
                diagnostics.push(ResourceDiagnostic {
                    message,
                    path: shortcut.extension_path.clone(),
                })
            };
            if let Some((action, reserved)) = builtins.get(&normalized) {
                if *reserved {
                    warn(format!(
                        "Extension shortcut '{key}' from {path} conflicts with built-in shortcut. Skipping."
                    ));
                    continue;
                }
                warn(format!(
                    "Extension shortcut conflict: '{key}' is built-in shortcut for {action} and {path}. Using {path}."
                ));
            }
            if let Some(previous) = shortcuts.get(&normalized) {
                warn(format!(
                    "Extension shortcut conflict: '{key}' registered by both {} and {path}. Using {path}.",
                    previous.extension_path.display()
                ));
            }
            shortcuts.insert(normalized, shortcut.clone());
        }
        if state.ui.is_none() {
            for diagnostic in &diagnostics {
                eprintln!("{}", diagnostic.message);
            }
        }
        state.shortcut_diagnostics = diagnostics;
        shortcuts
    }

    pub fn get_shortcut_diagnostics(&self) -> Vec<ResourceDiagnostic> {
        self.inner.state.lock().shortcut_diagnostics.clone()
    }

    pub fn get_registered_commands(&self) -> Vec<ResolvedCommand> {
        let state = self.inner.state.lock();
        let commands: Vec<_> = state
            .active_extensions()
            .flat_map(|ext| ext.commands.values())
            .collect();
        let mut counts = HashMap::new();
        for command in &commands {
            *counts.entry(command.name.as_str()).or_insert(0) += 1;
        }
        let mut seen = HashMap::new();
        let mut taken = HashSet::new();
        commands
            .into_iter()
            .map(|command| {
                let name = command.name.as_str();
                let occurrence = seen.entry(name).or_insert(0);
                *occurrence += 1;
                let mut suffix = *occurrence;
                let mut invocation_name = if counts[name] > 1 {
                    format!("{name}:{suffix}")
                } else {
                    name.to_owned()
                };
                while !taken.insert(invocation_name.clone()) {
                    suffix += 1;
                    invocation_name = format!("{name}:{suffix}");
                }
                ResolvedCommand {
                    command: command.clone(),
                    invocation_name,
                }
            })
            .collect()
    }

    pub fn get_command(&self, name: &str) -> Option<ResolvedCommand> {
        self.get_registered_commands()
            .into_iter()
            .find(|command| command.invocation_name == name)
    }

    pub fn get_command_diagnostics(&self) -> Vec<ResourceDiagnostic> {
        Vec::new()
    }

    pub fn get_message_renderer(&self, custom_type: &str) -> Option<MessageRenderer> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .find_map(|ext| ext.message_renderers.get(custom_type).cloned())
    }

    pub fn get_entry_renderer(&self, custom_type: &str) -> Option<EntryRenderer> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .find_map(|ext| ext.entry_renderers.get(custom_type).cloned())
    }

    pub fn get_markdown_transformers(&self) -> Vec<MarkdownTransformer> {
        self.inner
            .state
            .lock()
            .active_extensions()
            .filter_map(|ext| {
                let (transformer, message_types) = ext.markdown_transformer.clone()?;
                let transformer: MarkdownTransformer = Arc::new(move |markdown, context| {
                    if message_types.contains(&context.message_type) {
                        transformer(markdown, context)
                    } else {
                        markdown.to_owned()
                    }
                });
                Some(transformer)
            })
            .collect()
    }

    pub fn resolve_tool_renderers(
        &self,
        tool_name: &str,
        base: impl Fn() -> Option<ToolRenderers>,
    ) -> Option<ToolRenderers> {
        fn resolve(
            resolvers: &[ToolRendererResolver],
            tool_name: &str,
            base: &dyn Fn() -> Option<ToolRenderers>,
        ) -> Option<ToolRenderers> {
            match resolvers.split_first() {
                Some((resolver, rest)) => resolver(tool_name, &|| resolve(rest, tool_name, base)),
                None => base(),
            }
        }
        let resolvers: Vec<_> = self
            .inner
            .state
            .lock()
            .active_extensions()
            .flat_map(|ext| ext.tool_renderers.iter().cloned())
            .collect();
        resolve(&resolvers, tool_name, &base)
    }

    pub fn get_mcp_servers(&self) -> Vec<RegisteredMcpServer> {
        self.inner
            .state
            .lock()
            .mcp_servers
            .values()
            .cloned()
            .collect()
    }

    pub fn report_unhandled_mcp_servers(&self) {
        if self.has_handlers::<McpServersChangeEvent>() {
            return;
        }
        for server in self.get_mcp_servers() {
            if self
                .inner
                .state
                .lock()
                .reported_mcp_servers
                .insert(server.name.clone())
            {
                self.report(&server.extension_path, "register_mcp_server", format!(
                    "MCP server \"{}\" is registered, but no loaded extension connects MCP servers; another extension may have replaced the built-in MCP support", server.name
                ));
            }
        }
    }

    pub fn pending_virtual_models(&self) -> Vec<VirtualModelDefinition> {
        self.inner
            .state
            .lock()
            .pending_providers
            .iter()
            .filter_map(|(_, change)| match change {
                RuntimeChange::VirtualModel(model) => Some(model.clone()),
                _ => None,
            })
            .collect()
    }

    pub async fn route_pending_virtual_model(
        &self,
        definition: &VirtualModelDefinition,
        request: ModelRouteRequest,
    ) -> ExtensionResult<ModelRoute> {
        self.inner.state.lock().check_active()?;
        (definition.route)((request, self.create_context())).await
    }

    pub fn get_virtual_model(&self, provider: &str, id: &str) -> Option<VirtualModelDefinition> {
        self.inner
            .state
            .lock()
            .virtual_models
            .get(&(provider.to_owned(), id.to_owned()))
            .cloned()
    }

    pub async fn route_virtual_model(
        &self,
        request: ModelRouteRequest,
    ) -> ExtensionResult<ModelRoute> {
        self.inner.state.lock().check_active()?;
        let model = self
            .get_virtual_model(&request.model.provider, &request.model.id)
            .ok_or_else(|| {
                format!(
                    "Virtual model {}/{} is not registered",
                    request.model.provider, request.model.id
                )
            })?;
        (model.route)((request, self.create_context())).await
    }

    pub fn get_active_tools(&self) -> ExtensionResult<Vec<String>> {
        self.create_context().core_get_active_tools()
    }

    pub fn shutdown(&self) -> ExtensionResult<()> {
        self.create_context().shutdown()
    }
}

pub async fn emit_session_shutdown_event(
    runner: &ExtensionRunner,
    event: SessionShutdownEvent,
) -> bool {
    if !runner.has_handlers::<SessionShutdownEvent>() {
        return false;
    }
    runner.emit(event).await;
    true
}

pub async fn emit_project_trust_event(
    runner: &ExtensionRunner,
    event: ProjectTrustEvent,
    context: &ProjectTrustContext,
) -> (Option<ProjectTrustEventResult>, Vec<ExtensionError>) {
    runner.emit_project_trust(event, context).await
}
