mod mcp;

use std::{
    any::{Any, TypeId},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use indexmap::IndexMap;
use serde_json::Value;

use crate::core::{
    model_registry::ModelRegistry, source_info::BUILTIN_PATH_PREFIX,
    virtual_models::is_virtual_model,
};

use super::runner::{
    EventBusHandler, ExtensionHandler, ExtensionRunner, RegisteredHandler, RunnerInner,
    RunnerState, Subscription,
};
use super::types::*;

type HandlerList = IndexMap<u64, Arc<dyn Any + Send + Sync>>;
type MarkdownRegistration = (MarkdownTransformer, HashSet<MarkdownMessageType>);

#[derive(Default)]
pub(super) struct Extension {
    pub path: PathBuf,
    pub loading: bool,
    pub builtin: bool,
    pub handlers: HashMap<TypeId, HandlerList>,
    pub tools: IndexMap<String, RegisteredTool>,
    pub shortcuts: IndexMap<String, ExtensionShortcut>,
    pub flags: IndexMap<String, ExtensionFlag>,
    pub commands: IndexMap<String, RegisteredCommand>,
    pub message_renderers: IndexMap<String, MessageRenderer>,
    pub entry_renderers: IndexMap<String, EntryRenderer>,
    pub markdown_transformer: Option<MarkdownRegistration>,
    pub tool_renderers: Vec<ToolRendererResolver>,
    pub agent_loop: Option<Arc<dyn AgentLoopDriver>>,
    flag_defaults: IndexMap<String, FlagValue>,
    runtime_changes: Vec<RuntimeChange>,
    bus_subscriptions: Vec<(String, u64)>,
}

pub(super) enum RuntimeChange {
    Provider(String, Box<ProviderConfig>),
    NativeProvider(Box<NativeProvider>),
    UnregisterProvider(String),
    VirtualModel(VirtualModelDefinition),
    UnregisterVirtualModel(String, String),
    Mcp(RegisteredMcpServer),
    UnregisterMcp(String),
}

impl RuntimeChange {
    pub(super) fn event_name(&self) -> &'static str {
        match self {
            Self::Provider(..) | Self::NativeProvider(_) | Self::UnregisterProvider(_) => {
                "register_provider"
            }
            Self::VirtualModel(_) | Self::UnregisterVirtualModel(..) => "register_virtual_model",
            Self::Mcp(_) | Self::UnregisterMcp(_) => "register_mcp_server",
        }
    }

    pub(super) fn bind_order(&self) -> u8 {
        match self {
            Self::Provider(..) => 0,
            Self::NativeProvider(_) => 1,
            _ => 2,
        }
    }
}

#[derive(Clone)]
pub struct ExtensionAPI {
    inner: Weak<RunnerInner>,
    id: u64,
    path: PathBuf,
}

pub(super) struct ExtensionLoad<'a> {
    runner: &'a ExtensionRunner,
    api: ExtensionAPI,
    committed: bool,
}

impl ExtensionRunner {
    pub(super) fn begin_registration(&self, path: PathBuf) -> ExtensionResult<ExtensionLoad<'_>> {
        let mut state = self.inner.state.lock();
        state.check_active()?;
        let id = state.next_id();
        state.extensions.insert(
            id,
            Extension {
                builtin: path.to_string_lossy().starts_with(BUILTIN_PATH_PREFIX),
                path: path.clone(),
                loading: true,
                ..Extension::default()
            },
        );
        Ok(ExtensionLoad {
            runner: self,
            api: ExtensionAPI {
                inner: Arc::downgrade(&self.inner),
                id,
                path,
            },
            committed: false,
        })
    }

    pub(super) fn apply_runtime_change(
        &self,
        path: &Path,
        change: RuntimeChange,
    ) -> ExtensionResult<()> {
        let core = {
            let mut state = self.inner.state.lock();
            state.check_active()?;
            match change {
                RuntimeChange::Mcp(server) => {
                    mcp::check_owner(&state.mcp_servers, &server)?;
                    state.mcp_servers.insert(server.name.clone(), server);
                    let bound = state.core.is_some();
                    drop(state);
                    if bound {
                        self.mcp_changed();
                    }
                    return Ok(());
                }
                RuntimeChange::UnregisterMcp(ref name) => {
                    let removed = state
                        .mcp_servers
                        .get(name)
                        .is_some_and(|server| server.extension_path == path);
                    if removed {
                        state.mcp_servers.shift_remove(name);
                    }
                    let bound = state.core.is_some();
                    drop(state);
                    if bound && removed {
                        self.mcp_changed();
                    }
                    return Ok(());
                }
                _ => {}
            }

            if let Some(core) = &state.core {
                core.clone()
            } else {
                match change {
                    RuntimeChange::UnregisterProvider(name) => state.pending_providers.retain(|(_, item)| {
                        match item {
                            RuntimeChange::Provider(id, _) => id != &name,
                            RuntimeChange::NativeProvider(provider) => provider.id != name,
                            _ => true,
                        }
                    }),
                    RuntimeChange::UnregisterVirtualModel(provider, id) => state.pending_providers.retain(|(_, item)| {
                        !matches!(item, RuntimeChange::VirtualModel(model) if model.provider == provider && model.id == id)
                    }),
                    _ => state.pending_providers.push((path.to_owned(), change)),
                }
                return Ok(());
            }
        };

        let actions = &core.providers;
        match change {
            RuntimeChange::Provider(name, config) => match &actions.register_provider {
                Some(register) => register(&name, *config),
                None => {
                    model_registry(&core, |registry| registry.register_provider(&name, *config))?
                }
            },
            RuntimeChange::NativeProvider(provider) => match &actions.register_native_provider {
                Some(register) => register(*provider),
                None => model_registry(&core, |registry| {
                    registry.register_native_provider(*provider)
                })?,
            },
            RuntimeChange::UnregisterProvider(name) => match &actions.unregister_provider {
                Some(unregister) => unregister(&name),
                None => {
                    model_registry(&core, |registry| registry.unregister_provider(&name))?;
                    if let Some(runtime) = &core.model_runtime {
                        crate::core::model_runtime::spawn_pending_modifications(runtime, || {});
                    }
                    Ok(())
                }
            },
            RuntimeChange::VirtualModel(model) => {
                if crate::utils::text::trim_js(&model.provider).is_empty()
                    || crate::utils::text::trim_js(&model.id).is_empty()
                {
                    return Err("Virtual model provider and id must not be empty.".into());
                }
                if let Some(runtime) = &core.model_runtime
                    && runtime
                        .lock()
                        .get_model(&model.provider, &model.id)
                        .is_some_and(|model| !is_virtual_model(&model.api))
                {
                    return Err(format!(
                        "Virtual model {}/{} conflicts with a physical model.",
                        model.provider, model.id
                    ));
                }
                if let Some(register) = &actions.register_virtual_model {
                    register(model.clone())?;
                }
                self.inner
                    .state
                    .lock()
                    .virtual_models
                    .insert((model.provider.clone(), model.id.clone()), model);
                Ok(())
            }
            RuntimeChange::UnregisterVirtualModel(provider, id) => {
                if let Some(unregister) = &actions.unregister_virtual_model {
                    unregister(&provider, &id)?;
                }
                let model = self
                    .inner
                    .state
                    .lock()
                    .virtual_models
                    .shift_remove(&(provider, id));
                drop(model);
                Ok(())
            }
            RuntimeChange::Mcp(_) | RuntimeChange::UnregisterMcp(_) => Ok(()),
        }
    }

    fn mcp_changed(&self) {
        let event = McpServersChangeEvent {
            servers: self.get_mcp_servers(),
        };
        if self.has_handlers::<McpServersChangeEvent>() {
            self.queue_notification(event);
        } else {
            self.report_unhandled_mcp_servers();
        }
    }
}

pub(super) fn model_registry<T>(
    core: &CoreBindings,
    f: impl FnOnce(&mut ModelRegistry<'_>) -> T,
) -> ExtensionResult<T> {
    let runtime = core
        .model_runtime
        .as_ref()
        .ok_or("Extension model registry is not bound")?;
    Ok(f(&mut ModelRegistry::new(&mut runtime.lock())))
}

impl ExtensionLoad<'_> {
    pub(super) fn api(&self) -> ExtensionAPI {
        self.api.clone()
    }

    pub(super) fn finish(mut self, result: ExtensionResult<()>) -> ExtensionResult<()> {
        result.map_err(|error| format!("Failed to load extension: {error}"))?;
        let (changes, defaults) = self.api.modify(|_, extension| {
            Ok((
                std::mem::take(&mut extension.runtime_changes),
                std::mem::take(&mut extension.flag_defaults),
            ))
        })?;
        {
            let mut state = self.runner.inner.state.lock();
            let mut servers = state.mcp_servers.clone();
            for change in &changes {
                match change {
                    RuntimeChange::Mcp(server) => {
                        mcp::check_owner(&servers, server)?;
                        servers.insert(server.name.clone(), server.clone());
                    }
                    RuntimeChange::UnregisterMcp(name)
                        if servers
                            .get(name)
                            .is_some_and(|server| server.extension_path == self.api.path) =>
                    {
                        servers.shift_remove(name);
                    }
                    _ => {}
                }
            }
            for (name, value) in defaults {
                state.flag_values.entry(name).or_insert(value);
            }
        }
        for change in changes {
            self.runner.apply_runtime_change(&self.api.path, change)?;
        }
        self.api.modify(|_, extension| {
            extension.loading = false;
            Ok(())
        })?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for ExtensionLoad<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let removed = {
            let mut state = self.runner.inner.state.lock();
            let removed = state.extensions.shift_remove(&self.api.id);
            if let Some(extension) = &removed {
                for (channel, id) in &extension.bus_subscriptions {
                    remove_bus(&mut state, channel, *id);
                }
            }
            removed
        };
        drop(removed);
    }
}

fn remove_bus(state: &mut RunnerState, channel: &str, id: u64) -> Option<Arc<EventBusHandler>> {
    let handlers = state.bus.get_mut(channel)?;
    let removed = handlers.shift_remove(&id).map(|(_, handler)| handler);
    if handlers.is_empty() {
        state.bus.remove(channel);
    }
    removed
}

impl ExtensionAPI {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn env(&self, name: &str) -> ExtensionResult<Option<String>> {
        Ok(self.runner()?.inner.environment.env(name))
    }

    pub(super) fn runner(&self) -> ExtensionResult<ExtensionRunner> {
        let runner = ExtensionRunner::upgrade(&self.inner)?;
        if !runner.inner.state.lock().extensions.contains_key(&self.id) {
            return Err(self.failed());
        }
        Ok(runner)
    }

    fn failed(&self) -> String {
        format!(
            "Extension \"{}\" failed to load and its API is no longer active.",
            self.path.display()
        )
    }

    fn modify<T>(
        &self,
        f: impl FnOnce(&mut RunnerState, &mut Extension) -> ExtensionResult<T>,
    ) -> ExtensionResult<T> {
        let runner = self.runner()?;
        let mut state = runner.inner.state.lock();
        state.check_active()?;
        let (index, id, mut ext) = state
            .extensions
            .swap_remove_full(&self.id)
            .ok_or_else(|| self.failed())?;
        let result = f(&mut state, &mut ext);
        let last = state.extensions.len();
        state.extensions.insert(id, ext);
        if index != last {
            state.extensions.swap_indices(index, last);
        }
        result
    }

    pub fn on<E: ExtensionEvent>(
        &self,
        handler: impl for<'a> Fn(&'a mut E, &'a E::Context) -> ExtensionFuture<'a, Option<E::Output>>
        + Send
        + Sync
        + 'static,
    ) -> ExtensionResult<Subscription> {
        self.register_handler::<E>(Arc::new(handler))
    }

    pub fn on_sync<E: ExtensionEvent>(
        &self,
        handler: impl Fn(&mut E, &E::Context) -> ExtensionResult<Option<E::Output>>
        + Send
        + Sync
        + 'static,
    ) -> ExtensionResult<Subscription> {
        self.on::<E>(move |event, ctx| Box::pin(std::future::ready(handler(event, ctx))))
    }

    fn register_handler<E: ExtensionEvent>(
        &self,
        handler: Arc<ExtensionHandler<E>>,
    ) -> ExtensionResult<Subscription> {
        let event = TypeId::of::<E>();
        let id = self.modify(|state, extension| {
            let id = state.next_id();
            extension
                .handlers
                .entry(event)
                .or_default()
                .insert(id, Arc::new(RegisteredHandler::<E>(handler)));
            Ok(id)
        })?;
        let inner = self.inner.clone();
        let extension_id = self.id;
        Ok(Subscription {
            remove: Box::new(move || {
                let Some(inner) = inner.upgrade() else { return };
                let removed = {
                    let mut state = inner.state.lock();
                    let Some(extension) = state.extensions.get_mut(&extension_id) else {
                        return;
                    };
                    let Some(list) = extension.handlers.get_mut(&event) else {
                        return;
                    };
                    let removed = list.shift_remove(&id);
                    if list.is_empty() {
                        extension.handlers.remove(&event);
                    }
                    removed
                };
                drop(removed);
            }),
        })
    }

    pub fn register_tool(&self, tool: ToolDefinition) -> ExtensionResult<()> {
        self.register_tool_definition(tool.into_ordinary_tool())
    }

    pub(crate) fn register_mcp_tool(&self, tool: ToolDefinition) -> ExtensionResult<()> {
        self.register_tool_definition(tool)
    }

    fn register_tool_definition(&self, tool: ToolDefinition) -> ExtensionResult<()> {
        if !tool.declaration.parameters.is_object() {
            return Err(format!(
                "Tool \"{}\" registered by extension \"{}\" must define an object parameter schema.",
                tool.name(),
                self.path.display(),
            ));
        }
        let refresh = self.modify(|state, ext| {
            ext.tools.insert(
                tool.name().to_owned(),
                RegisteredTool {
                    definition: Arc::new(tool),
                    extension_path: self.path.clone(),
                },
            );
            Ok(state
                .core
                .as_ref()
                .and_then(|core| core.actions.refresh_tools.clone()))
        })?;
        if let Some(refresh) = refresh {
            refresh();
        }
        Ok(())
    }

    pub fn register_command(
        &self,
        name: impl Into<String>,
        options: CommandOptions,
    ) -> ExtensionResult<()> {
        let name = name.into();
        if name.is_empty() {
            return Err(format!(
                "Command registered by extension \"{}\" must have a non-empty string name. Use {}(\"name\", {{ description, handler }}).",
                self.path.display(),
                pixy_identity::EXTENSION_REGISTER_COMMAND_USAGE,
            ));
        }
        self.modify(|_, ext| {
            ext.commands.insert(
                name.clone(),
                RegisteredCommand {
                    name,
                    extension_path: self.path.clone(),
                    options,
                },
            );
            Ok(())
        })
    }

    pub fn register_shortcut(
        &self,
        shortcut: impl Into<String>,
        description: Option<String>,
        handler: pixy_agent::types::AsyncCallback<ExtensionContext, ExtensionResult<()>>,
    ) -> ExtensionResult<()> {
        let shortcut = shortcut.into();
        self.modify(|_, ext| {
            ext.shortcuts.insert(
                shortcut.clone(),
                ExtensionShortcut {
                    shortcut,
                    description,
                    handler,
                    extension_path: self.path.clone(),
                },
            );
            Ok(())
        })
    }

    pub fn register_flag(
        &self,
        name: impl Into<String>,
        kind: FlagType,
        description: Option<String>,
        default: Option<FlagValue>,
    ) -> ExtensionResult<()> {
        let name = name.into();
        if let Some(value) = &default
            && value.kind() != kind
        {
            return Err(format!(
                "Invalid default for flag \"{name}\": expected {}, got {}",
                kind.name(),
                value.kind().name()
            ));
        }
        self.modify(|state, ext| {
            ext.flags.insert(
                name.clone(),
                ExtensionFlag {
                    name: name.clone(),
                    extension_path: self.path.clone(),
                    description,
                    kind,
                    default: default.clone(),
                },
            );
            if let Some(value) = default {
                if ext.loading {
                    if !state.flag_values.contains_key(&name) {
                        ext.flag_defaults.entry(name).or_insert(value);
                    }
                } else {
                    state.flag_values.entry(name).or_insert(value);
                }
            }
            Ok(())
        })
    }

    pub fn get_flag(&self, name: &str) -> ExtensionResult<Option<FlagValue>> {
        self.modify(|state, ext| {
            Ok(ext
                .flags
                .contains_key(name)
                .then(|| {
                    state
                        .flag_values
                        .get(name)
                        .or_else(|| ext.flag_defaults.get(name))
                        .cloned()
                })
                .flatten())
        })
    }

    pub fn register_message_renderer(
        &self,
        custom_type: impl Into<String>,
        renderer: MessageRenderer,
    ) -> ExtensionResult<()> {
        self.modify(|_, ext| {
            ext.message_renderers.insert(custom_type.into(), renderer);
            Ok(())
        })
    }

    pub fn register_entry_renderer(
        &self,
        custom_type: impl Into<String>,
        renderer: EntryRenderer,
    ) -> ExtensionResult<()> {
        self.modify(|_, ext| {
            ext.entry_renderers.insert(custom_type.into(), renderer);
            Ok(())
        })
    }

    pub fn register_markdown_transformer(
        &self,
        transformer: MarkdownTransformer,
        message_types: Option<&[MarkdownMessageType]>,
    ) -> ExtensionResult<()> {
        use MarkdownMessageType::{Assistant, AssistantThinking, User};
        let message_types = message_types
            .unwrap_or(&[User, Assistant, AssistantThinking])
            .iter()
            .copied()
            .collect();
        self.modify(|_, ext| {
            ext.markdown_transformer = Some((transformer, message_types));
            Ok(())
        })
    }

    pub fn register_agent_loop(&self, driver: Arc<dyn AgentLoopDriver>) -> ExtensionResult<()> {
        self.modify(|_, ext| {
            ext.agent_loop = Some(driver);
            Ok(())
        })
    }

    pub fn register_tool_renderer(&self, resolver: ToolRendererResolver) -> ExtensionResult<()> {
        self.modify(|_, ext| {
            ext.tool_renderers.push(resolver);
            Ok(())
        })
    }

    fn runtime_change(&self, change: RuntimeChange) -> ExtensionResult<()> {
        let change = self.modify(|_, ext| {
            if ext.loading {
                ext.runtime_changes.push(change);
                Ok(None)
            } else {
                Ok(Some(change))
            }
        })?;
        if let Some(change) = change {
            self.runner()?.apply_runtime_change(&self.path, change)?;
        }
        Ok(())
    }

    pub fn register_provider(
        &self,
        name: impl Into<String>,
        config: ProviderConfig,
    ) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::Provider(name.into(), Box::new(config)))
    }

    pub fn register_native_provider(&self, provider: NativeProvider) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::NativeProvider(Box::new(provider)))
    }

    pub fn unregister_provider(&self, name: impl Into<String>) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::UnregisterProvider(name.into()))
    }

    pub fn register_virtual_model(&self, model: VirtualModelDefinition) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::VirtualModel(model))
    }

    pub fn unregister_virtual_model(
        &self,
        provider: impl Into<String>,
        id: impl Into<String>,
    ) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::UnregisterVirtualModel(
            provider.into(),
            id.into(),
        ))
    }

    pub fn register_mcp_server(
        &self,
        name: impl Into<String>,
        config: Value,
    ) -> ExtensionResult<()> {
        let name = name.into();
        let config = mcp::validate(&name, config).map_err(|error| {
            format!(
                "Invalid MCP server registered by extension \"{}\": {error}",
                self.path.display()
            )
        })?;
        let server = RegisteredMcpServer {
            name,
            config,
            extension_path: self.path.clone(),
        };
        self.runtime_change(RuntimeChange::Mcp(server))
    }

    pub fn unregister_mcp_server(&self, name: impl Into<String>) -> ExtensionResult<()> {
        self.runtime_change(RuntimeChange::UnregisterMcp(name.into()))
    }

    pub fn get_mcp_servers(&self) -> ExtensionResult<Vec<RegisteredMcpServer>> {
        Ok(self.runner()?.get_mcp_servers())
    }

    pub(crate) fn set_mcp_server_names(&self, names: Vec<String>) -> ExtensionResult<()> {
        self.runner()?.inner.state.lock().mcp_server_names = names;
        Ok(())
    }

    pub fn on_event(
        &self,
        channel: impl Into<String>,
        handler: impl Fn(Arc<Value>) -> ExtensionFuture<'static, ()> + Send + Sync + 'static,
    ) -> ExtensionResult<Subscription> {
        let channel = channel.into();
        let id = self.modify(|state, ext| {
            let id = state.next_id();
            state
                .bus
                .entry(channel.clone())
                .or_default()
                .insert(id, (self.path.clone(), Arc::new(handler)));
            if ext.loading {
                ext.bus_subscriptions.push((channel.clone(), id));
            }
            Ok(id)
        })?;
        let inner = self.inner.clone();
        Ok(Subscription {
            remove: Box::new(move || {
                if let Some(inner) = inner.upgrade() {
                    let removed = remove_bus(&mut inner.state.lock(), &channel, id);
                    drop(removed);
                }
            }),
        })
    }

    pub fn emit_event_deferred(
        &self,
        channel: &str,
        data: Value,
        exclude: &Path,
    ) -> ExtensionResult<futures::future::BoxFuture<'static, ()>> {
        let runner = self.runner()?;
        let handlers: Vec<_> = runner
            .inner
            .state
            .lock()
            .bus
            .get(channel)
            .into_iter()
            .flat_map(|handlers| handlers.values().cloned())
            .filter(|(path, _)| path != exclude)
            .collect();
        let data = Arc::new(data);
        let pending: Vec<_> = handlers
            .into_iter()
            .map(|(path, handler)| (path, handler(data.clone())))
            .collect();
        let inner = self.inner.clone();
        let channel = channel.to_owned();
        Ok(Box::pin(async move {
            for (path, future) in pending {
                if let Err(error) = future.await
                    && let Ok(runner) = ExtensionRunner::upgrade(&inner)
                {
                    runner.report(&path, &format!("events:{channel}"), error);
                }
            }
        }))
    }

    pub async fn emit_event(&self, channel: &str, data: Value) -> ExtensionResult<()> {
        let runner = self.runner()?;
        let handlers: Vec<_> = runner
            .inner
            .state
            .lock()
            .bus
            .get(channel)
            .into_iter()
            .flat_map(|handlers| handlers.values().cloned())
            .collect();
        let data = Arc::new(data);
        futures::future::join_all(handlers.into_iter().map(|(path, handler)| {
            let data = data.clone();
            let runner = &runner;
            async move {
                if let Err(error) = handler(data).await
                    && ExtensionRunner::upgrade(&self.inner).is_ok()
                {
                    runner.report(&path, &format!("events:{channel}"), error);
                }
            }
        }))
        .await;
        Ok(())
    }
}
