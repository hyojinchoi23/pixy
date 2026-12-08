use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_agent::types::{AgentToolCallOutcome, AgentToolResult};
use pixy_ai::types::{InputContent, Model, ToolCall};
use serde_json::{Map, Value};

use crate::core::{
    extensions::{
        AppendEntryAction, AppendUsageAction, CallableTool, CompactOptions, CoreBindings,
        CustomMessage, ExtensionActions, ExtensionContextActions, ExtensionMode, MessageContent,
        NestedToolRequest, ProviderActions, RegisterNativeProvider, RegisterProvider,
        RegisterVirtualModel, RegisteredTool, ResourcesDiscoverEvent, SendMessageOptions,
        SendUserMessageOptions, SessionStartEvent, SlashCommandInfo, ToolLoadoutAction,
        UnregisterProvider, UnregisterVirtualModel,
    },
    model_config::ConfiguredModel,
    model_registry::ModelRegistry,
    model_runtime::{SharedRefreshOptions, VirtualRoute, refresh_shared_with_notification},
    package_manager::PathMetadata,
    resource_loader::ResourceExtensionPaths,
    source_info::{SourceOrigin, SourceScope, is_synthetic_path},
};

use super::{
    session::{AgentSession, Inner, State, run_eagerly, spawn_detached},
    tools::RefreshOptions,
    types::{AgentSessionEvent, ExtensionBindings},
};

impl State {
    pub(super) fn has_answering_ui(&self) -> bool {
        self.extension_ui_context.is_some()
            && matches!(self.extension_mode, ExtensionMode::Tui | ExtensionMode::Rpc)
    }
}

fn extension_source_label(path: &Path) -> String {
    if is_synthetic_path(path) {
        let text = path.to_string_lossy().replace(['<', '>'], "");
        return format!("extension:{text}");
    }
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = base
        .strip_suffix(".ts")
        .or_else(|| base.strip_suffix(".js"))
        .unwrap_or(&base);
    format!("extension:{name}")
}

fn check_provisional_providers(inner: &Arc<Inner>) {
    let providers = inner.model_runtime.lock().take_provisional_providers();
    if providers.is_empty() {
        return;
    }
    let runtime = inner.model_runtime.clone();
    let session = Arc::downgrade(inner);
    spawn_detached(async move {
        refresh_shared_with_notification(
            &runtime,
            SharedRefreshOptions {
                providers: Some(providers),
                ..Default::default()
            },
            move |runtime| {
                let previous = session.upgrade().and_then(|inner| {
                    let current = inner.current_model()?;
                    runtime.get_model(&current.provider, &current.id)
                });
                let session = session.clone();
                move || {
                    if let Some(inner) = session.upgrade() {
                        inner.apply_registry_model_update(previous.as_ref());
                    }
                }
            },
        )
        .await;
    });
}

impl Inner {
    pub(super) fn publish_model_change(self: &Arc<Self>) {
        let listener = self.state.lock().model_change_listener.clone();
        if let Some(listener) = listener {
            listener(&AgentSession::from_inner(self.clone()));
        }
    }

    pub(super) async fn bind_extensions(self: &Arc<Self>, bindings: ExtensionBindings) {
        self.install_extension_bindings(bindings);
        self.start_bound_extensions().await;
    }

    pub(super) fn install_extension_bindings(self: &Arc<Self>, bindings: ExtensionBindings) {
        let ui_availability_changed = {
            let mut state = self.state.lock();
            let had_ui = state.has_answering_ui();
            if let Some(ui) = bindings.ui_context {
                state.extension_ui_context = Some(ui);
            }
            if let Some(mode) = bindings.mode {
                state.extension_mode = mode;
            }
            if let Some(actions) = bindings.command_context_actions {
                state.extension_command_context_actions = Some(actions);
            }
            if let Some(handler) = bindings.abort_handler {
                state.extension_abort_handler = Some(handler);
            }
            if let Some(handler) = bindings.shutdown_handler {
                state.extension_shutdown_handler = Some(handler);
            }
            if let Some(listener) = bindings.on_error {
                state.extension_error_listener = Some(listener);
            }
            if let Some(listener) = bindings.on_model_changed {
                state.model_change_listener = Some(listener);
            }
            state.extensions_bound = true;
            had_ui != state.has_answering_ui()
        };
        self.apply_extension_bindings();
        if ui_availability_changed {
            self.refresh_tool_registry(RefreshOptions {
                active_tool_names: None,
                include_all_extension_tools: false,
            });
        }
    }

    pub(super) async fn start_bound_extensions(self: &Arc<Self>) {
        let (reason, previous) = {
            let state = self.state.lock();
            (
                state.session_start_event.reason,
                state.session_start_event.previous_session_file.clone(),
            )
        };
        self.runner()
            .emit(SessionStartEvent {
                reason,
                previous_session_file: previous,
            })
            .await;
        self.runner().report_unhandled_mcp_servers();
        self.extend_resources_from_extensions(
            if reason == crate::core::extensions::SessionStartReason::Reload {
                crate::core::extensions::DiscoveryReason::Reload
            } else {
                crate::core::extensions::DiscoveryReason::Startup
            },
        )
        .await;
    }

    pub(super) async fn extend_resources_from_extensions(
        self: &Arc<Self>,
        reason: crate::core::extensions::DiscoveryReason,
    ) {
        if !self.runner().has_handlers::<ResourcesDiscoverEvent>() {
            return;
        }
        let discovered = self
            .runner()
            .emit_resources_discover(ResourcesDiscoverEvent {
                cwd: self.cwd.clone(),
                reason,
            })
            .await;
        if discovered.skill_paths.is_empty()
            && discovered.prompt_paths.is_empty()
            && discovered.theme_paths.is_empty()
        {
            return;
        }
        let convert = |entries: Vec<crate::core::extensions::ExtensionResourcePath>| {
            entries
                .into_iter()
                .map(|entry| {
                    let mut metadata = PathMetadata::new(
                        extension_source_label(&entry.extension_path),
                        SourceScope::Temporary,
                        SourceOrigin::TopLevel,
                    );
                    if !is_synthetic_path(&entry.extension_path) {
                        metadata.base_dir = entry.extension_path.parent().map(Path::to_owned);
                    }
                    (entry.path, metadata)
                })
                .collect::<Vec<_>>()
        };
        let paths = ResourceExtensionPaths {
            skill_paths: convert(discovered.skill_paths),
            prompt_paths: convert(discovered.prompt_paths),
            theme_paths: convert(discovered.theme_paths),
        };
        self.resource_loader.lock().extend_resources(paths);
        self.rebuild_system_prompt();
    }

    pub(super) fn refresh_current_model_from_registry(self: &Arc<Self>) {
        self.apply_registry_model_update(None);
    }

    fn apply_registry_model_update(self: &Arc<Self>, previous: Option<&Arc<ConfiguredModel>>) {
        let (current, refreshed, replaced) = loop {
            let Some(current) = self.current_model() else {
                return;
            };
            let refreshed = self
                .model_runtime
                .lock()
                .get_model(&current.provider, &current.id);
            let Some(refreshed) = refreshed else {
                return;
            };
            if Arc::ptr_eq(&refreshed.model, &current) {
                break (current, refreshed, false);
            }
            if self
                .agent
                .replace_selected_model(&current, refreshed.model.clone())
            {
                break (current, refreshed, true);
            }
        };
        if replaced {
            let session = AgentSession::from_inner(self.clone());
            session.set_thinking_level(session.thinking_level());
        }
        let changed = match previous.filter(|previous| Arc::ptr_eq(&previous.model, &current)) {
            Some(previous) => {
                !Arc::ptr_eq(previous, &refreshed)
                    && !serde_json::to_value(&**previous).is_ok_and(|previous| {
                        serde_json::to_value(&*refreshed)
                            .is_ok_and(|refreshed| previous == refreshed)
                    })
            }
            None => replaced,
        };
        if changed {
            self.publish_model_change();
        }
    }

    pub(super) fn apply_extension_bindings(&self) {
        let (ui, mode, actions, listener) = {
            let state = self.state.lock();
            (
                state.extension_ui_context.clone(),
                state.extension_mode,
                state.extension_command_context_actions.clone(),
                state.extension_error_listener.clone(),
            )
        };
        self.runner().set_ui_context(ui, mode);
        self.runner().bind_command_context(actions);
        let previous = self.state.lock().extension_error_subscription.take();
        if let Some(previous) = previous {
            previous.unsubscribe();
        }
        let subscription =
            listener.map(|listener| self.runner().on_error(move |error| listener(error)));
        self.state.lock().extension_error_subscription = subscription;
    }

    pub(super) async fn bind_extension_core(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let session = |weak: &std::sync::Weak<Inner>| weak.upgrade().map(AgentSession::from_inner);

        let w = weak.clone();
        let send_message: Arc<dyn Fn((CustomMessage, SendMessageOptions)) + Send + Sync> =
            Arc::new(move |(message, options)| {
                let Some(session) = session(&w) else { return };
                run_eagerly(async move {
                    if let Err(error) = session.send_custom_message(message, options).await {
                        session.inner.report_runtime_error("send_message", error);
                    }
                });
            });
        let w = weak.clone();
        let send_user_message: Arc<dyn Fn((MessageContent, SendUserMessageOptions)) + Send + Sync> =
            Arc::new(move |(content, options)| {
                let Some(session) = session(&w) else { return };
                run_eagerly(async move {
                    if let Err(error) = session.send_user_message(content, options).await {
                        session
                            .inner
                            .report_runtime_error("send_user_message", error);
                    }
                });
            });
        let w = weak.clone();
        let append_entry: AppendEntryAction = Arc::new(move |(custom_type, data)| {
            let Some(inner) = w.upgrade() else {
                return Ok(());
            };
            let id = inner
                .session_manager
                .lock()
                .append_custom_entry(&custom_type, data)
                .map_err(|error| error.to_string())?;
            if let Some(entry) = inner.find_entry(&id) {
                inner.emit(AgentSessionEvent::EntryAppended { entry });
            }
            Ok(())
        });
        let w = weak.clone();
        let append_usage: AppendUsageAction = Arc::new(move |record| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "The session is no longer running".to_owned())?;
            let entry = inner
                .session_manager
                .lock()
                .append_usage(
                    &record.kind,
                    &record.provider,
                    &record.model,
                    &record.usage,
                    record.note.as_deref(),
                )
                .map_err(|error| error.to_string())?;
            inner.emit(AgentSessionEvent::EntryAppended { entry });
            Ok(())
        });
        let w = weak.clone();
        let set_session_name: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |name| {
            if let Some(session) = session(&w) {
                session.set_session_name(&name);
            }
        });
        let w = weak.clone();
        let get_session_name: Arc<dyn Fn() -> Option<String> + Send + Sync> = Arc::new(move || {
            w.upgrade()
                .and_then(|inner| inner.session_manager.lock().get_session_name())
        });
        let w = weak.clone();
        let set_label: Arc<dyn Fn((String, Option<String>)) + Send + Sync> =
            Arc::new(move |(entry_id, label)| {
                if let Some(inner) = w.upgrade() {
                    let _ = inner
                        .session_manager
                        .lock()
                        .append_label_change(&entry_id, label.as_deref());
                }
            });
        let w = weak.clone();
        let get_active_tools: Arc<dyn Fn() -> Vec<String> + Send + Sync> = Arc::new(move || {
            w.upgrade()
                .map(|inner| inner.active_tool_names())
                .unwrap_or_default()
        });
        let w = weak.clone();
        let get_all_tools: Arc<dyn Fn() -> Vec<RegisteredTool> + Send + Sync> =
            Arc::new(move || {
                w.upgrade()
                    .map(|inner| {
                        inner
                            .state
                            .lock()
                            .tool_definitions
                            .values()
                            .map(|entry| RegisteredTool {
                                definition: entry.definition.clone(),
                                extension_path: entry.source_info.path.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
        let w = weak.clone();
        let get_settings: Arc<dyn Fn() -> crate::core::settings_schema::Settings + Send + Sync> =
            Arc::new(move || {
                w.upgrade()
                    .map(|inner| inner.settings.lock().get_settings())
                    .unwrap_or_default()
            });
        let w = weak.clone();
        let set_active_tools: Arc<dyn Fn(Vec<String>) + Send + Sync> = Arc::new(move |names| {
            if let Some(session) = session(&w) {
                session.set_active_tools_by_name(&names);
            }
        });
        let w = weak.clone();
        let refresh_tools: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(inner) = w.upgrade() {
                inner.refresh_tool_registry(RefreshOptions {
                    active_tool_names: None,
                    include_all_extension_tools: false,
                });
            }
        });
        let w = weak.clone();
        let tool_loadout: ToolLoadoutAction = Arc::new(move |request| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "The session is no longer running".to_owned())?;
            Ok(inner.transition_extension_loadout(request))
        });
        let w = weak.clone();
        let get_commands: Arc<dyn Fn() -> Vec<SlashCommandInfo> + Send + Sync> =
            Arc::new(move || {
                let Some(inner) = w.upgrade() else {
                    return Vec::new();
                };
                let mut commands: Vec<SlashCommandInfo> = inner
                    .runner()
                    .get_registered_commands()
                    .into_iter()
                    .map(|command| SlashCommandInfo {
                        name: command.invocation_name,
                        description: command.command.options.description.clone(),
                        source: "extension".into(),
                    })
                    .collect();
                let loader = inner.resource_loader.lock();
                commands.extend(loader.get_prompts().prompts.into_iter().map(|template| {
                    SlashCommandInfo {
                        name: template.name,
                        description: Some(template.description),
                        source: "prompt".into(),
                    }
                }));
                commands.extend(loader.get_skills().skills.into_iter().map(|skill| {
                    SlashCommandInfo {
                        name: format!("skill:{}", skill.name),
                        description: Some(skill.description),
                        source: "skill".into(),
                    }
                }));
                commands
            });
        let w = weak.clone();
        let set_model: pixy_agent::types::AsyncCallback<Arc<Model>, bool> =
            Arc::new(move |model: Arc<Model>| {
                let session = session(&w);
                Box::pin(async move {
                    let Some(session) = session else { return false };
                    if !session
                        .inner
                        .model_runtime
                        .lock()
                        .has_configured_auth(&model.provider)
                    {
                        return false;
                    }
                    session.set_model(model).await.is_ok()
                })
            });
        let w = weak.clone();
        let get_thinking_level: Arc<dyn Fn() -> pixy_agent::types::ThinkingLevel + Send + Sync> =
            Arc::new(move || {
                w.upgrade()
                    .map_or(pixy_agent::types::ThinkingLevel::Off, |inner| {
                        inner.agent.state().thinking_level
                    })
            });
        let w = weak.clone();
        let set_thinking_level: Arc<dyn Fn(pixy_agent::types::ThinkingLevel) + Send + Sync> =
            Arc::new(move |level| {
                if let Some(session) = session(&w) {
                    session.set_thinking_level(level);
                }
            });

        let w = weak.clone();
        let exec: pixy_agent::types::AsyncCallback<
            crate::core::extensions::ExecRequest,
            crate::core::extensions::ExtensionResult<crate::core::extensions::ExecResult>,
        > = Arc::new(move |request| {
            let w = w.clone();
            Box::pin(async move {
                let Some(inner) = w.upgrade() else {
                    return Err("The session is no longer running".to_owned());
                };
                crate::core::exec::exec_command(&inner.environment, request).await
            })
        });

        let actions = ExtensionActions {
            send_message: Some(send_message),
            send_user_message: Some(send_user_message),
            append_entry: Some(append_entry),
            append_usage: Some(append_usage),
            set_session_name: Some(set_session_name),
            get_session_name: Some(get_session_name),
            set_label: Some(set_label),
            get_active_tools: Some(get_active_tools),
            get_all_tools: Some(get_all_tools),
            get_settings: Some(get_settings),
            set_active_tools: Some(set_active_tools),
            refresh_tools: Some(refresh_tools),
            tool_loadout: Some(tool_loadout),
            get_commands: Some(get_commands),
            set_model: Some(set_model),
            get_thinking_level: Some(get_thinking_level),
            set_thinking_level: Some(set_thinking_level),
            exec: Some(exec),
        };

        let w = weak.clone();
        let get_model: Arc<dyn Fn() -> Option<Arc<Model>> + Send + Sync> =
            Arc::new(move || w.upgrade().and_then(|inner| inner.current_model()));
        let w = weak.clone();
        let get_scoped_models: Arc<
            dyn Fn() -> Arc<[crate::core::model_resolver::ScopedModel]> + Send + Sync,
        > = Arc::new(move || {
            w.upgrade()
                .map(|inner| inner.state.lock().scoped_models.clone())
                .unwrap_or_default()
        });
        let w = weak.clone();
        let is_idle: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(move || w.upgrade().is_none_or(|inner| inner.is_idle()));
        let w = weak.clone();
        let is_project_trusted: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            w.upgrade()
                .is_none_or(|inner| inner.settings.lock().is_project_trusted())
        });
        let w = weak.clone();
        let get_signal: Arc<dyn Fn() -> Option<tokio_util::sync::CancellationToken> + Send + Sync> =
            Arc::new(move || w.upgrade().and_then(|inner| inner.agent.signal()));
        let w = weak.clone();
        let abort: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let Some(session) = session(&w) else { return };
            let handler = session.inner.state.lock().extension_abort_handler.clone();
            match handler {
                Some(handler) => handler(),
                None => session.begin_abort(),
            }
        });
        let w = weak.clone();
        let shutdown: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(inner) = w.upgrade() {
                let handler = inner.state.lock().extension_shutdown_handler.clone();
                if let Some(handler) = handler {
                    handler();
                }
            }
        });
        let w = weak.clone();
        let has_pending_messages: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
            w.upgrade().is_some_and(|inner| {
                let state = inner.state.lock();
                !state.steering_messages.is_empty() || !state.follow_up_messages.is_empty()
            })
        });
        let w = weak.clone();
        let get_context_usage: Arc<
            dyn Fn() -> Option<crate::core::extensions::ContextUsage> + Send + Sync,
        > = Arc::new(move || session(&w).and_then(|session| session.get_context_usage()));
        let w = weak.clone();
        let get_system_prompt: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(move || {
            w.upgrade()
                .map(|inner| inner.system_prompt())
                .unwrap_or_default()
        });
        let w = weak.clone();
        let get_system_prompt_options: Arc<
            dyn Fn() -> crate::core::extensions::SystemPromptOptions + Send + Sync,
        > = Arc::new(move || {
            w.upgrade().map_or_else(
                || crate::core::extensions::SystemPromptOptions::for_cwd(PathBuf::new()),
                |inner| inner.public_prompt_options(),
            )
        });
        let w = weak.clone();
        let set_system_prompt_options: Arc<
            dyn Fn(crate::core::extensions::SystemPromptOptions) + Send + Sync,
        > = Arc::new(move |options| {
            if let Some(inner) = w.upgrade() {
                inner.apply_public_prompt_options(options);
            }
        });
        let w = weak.clone();
        let execute_tool: pixy_agent::types::AsyncCallback<
            NestedToolRequest,
            AgentToolCallOutcome,
        > = Arc::new(move |request: NestedToolRequest| {
            let inner = w.upgrade();
            Box::pin(async move {
                match inner {
                    Some(inner) => {
                        inner
                            .execute_nested_tool_call(
                                &request.caller_id,
                                &request.name,
                                request.args,
                                request.options,
                                None,
                            )
                            .await
                    }
                    None => stale_outcome(&request),
                }
            })
        });
        let w = weak.clone();
        let get_callable_tools: Arc<dyn Fn() -> Vec<CallableTool> + Send + Sync> =
            Arc::new(move || {
                w.upgrade()
                    .and_then(|inner| inner.tool_loadout())
                    .map_or_else(Vec::new, |loadout| loadout.callable_tools().to_vec())
            });
        let w = weak.clone();
        let get_codemode_tools: Arc<dyn Fn() -> Vec<CallableTool> + Send + Sync> =
            Arc::new(move || {
                w.upgrade()
                    .and_then(|inner| inner.tool_loadout())
                    .map_or_else(Vec::new, |loadout| loadout.codemode_tools().to_vec())
            });

        let w = weak.clone();
        let compact: Arc<dyn Fn(CompactOptions) + Send + Sync> = Arc::new(move |options| {
            let Some(session) = session(&w) else { return };
            run_eagerly(async move {
                match session
                    .compact(options.custom_instructions.as_deref())
                    .await
                {
                    Ok(result) => {
                        if let Some(on_complete) = options.on_complete {
                            on_complete(crate::core::extensions::CompactionResult {
                                summary: result.summary,
                                first_kept_entry_id: (!result.first_kept_entry_id.is_empty())
                                    .then_some(result.first_kept_entry_id),
                                tokens_before: result.tokens_before.max(0) as u64,
                                details: result.details,
                                usage: result.usage,
                            });
                        }
                    }
                    Err(error) => {
                        if let Some(on_error) = options.on_error {
                            on_error(error);
                        }
                    }
                }
            });
        });
        let w = weak.clone();
        let register_provider: RegisterProvider = Arc::new(move |name, config| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "Session is no longer active".to_owned())?;
            ModelRegistry::new(&mut inner.model_runtime.lock()).register_provider(name, config)?;
            inner.refresh_current_model_from_registry();
            check_provisional_providers(&inner);
            Ok(())
        });
        let w = weak.clone();
        let register_native_provider: RegisterNativeProvider = Arc::new(move |provider| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "Session is no longer active".to_owned())?;
            ModelRegistry::new(&mut inner.model_runtime.lock())
                .register_native_provider(provider)?;
            inner.refresh_current_model_from_registry();
            check_provisional_providers(&inner);
            Ok(())
        });
        let w = weak.clone();
        let unregister_provider: UnregisterProvider = Arc::new(move |name| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "Session is no longer active".to_owned())?;
            ModelRegistry::new(&mut inner.model_runtime.lock()).unregister_provider(name);
            inner.refresh_current_model_from_registry();
            let refreshed = inner.clone();
            crate::core::model_runtime::spawn_pending_modifications(
                &inner.model_runtime,
                move || {
                    refreshed.refresh_current_model_from_registry();
                },
            );
            Ok(())
        });
        let w = weak.clone();
        let register_virtual_model: RegisterVirtualModel = Arc::new(move |definition| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "Session is no longer active".to_owned())?;
            let routing = w.clone();
            let route: VirtualRoute = Arc::new(move |request| {
                let routing = routing.clone();
                Box::pin(async move {
                    let inner = routing
                        .upgrade()
                        .ok_or_else(|| "Session is no longer active".to_owned())?;
                    inner.runner().route_virtual_model(request).await
                })
            });
            inner
                .model_runtime
                .lock()
                .register_virtual_model(&definition, route)?;
            inner.refresh_current_model_from_registry();
            Ok(())
        });
        let w = weak.clone();
        let unregister_virtual_model: UnregisterVirtualModel = Arc::new(move |provider, id| {
            let inner = w
                .upgrade()
                .ok_or_else(|| "Session is no longer active".to_owned())?;
            inner
                .model_runtime
                .lock()
                .unregister_virtual_model(provider, id);
            inner.refresh_current_model_from_registry();
            Ok(())
        });
        let providers = ProviderActions {
            register_provider: Some(register_provider),
            register_native_provider: Some(register_native_provider),
            unregister_provider: Some(unregister_provider),
            register_virtual_model: Some(register_virtual_model),
            unregister_virtual_model: Some(unregister_virtual_model),
        };

        let context = ExtensionContextActions {
            get_model: Some(get_model),
            get_scoped_models: Some(get_scoped_models),
            is_idle: Some(is_idle),
            is_project_trusted: Some(is_project_trusted),
            get_signal: Some(get_signal),
            abort: Some(abort),
            shutdown: Some(shutdown),
            has_pending_messages: Some(has_pending_messages),
            get_context_usage: Some(get_context_usage),
            compact: Some(compact),
            get_system_prompt: Some(get_system_prompt),
            get_system_prompt_options: Some(get_system_prompt_options),
            set_system_prompt_options: Some(set_system_prompt_options),
            execute_tool: Some(execute_tool),
            get_callable_tools: Some(get_callable_tools),
            get_codemode_tools: Some(get_codemode_tools),
        };

        let _ = self
            .runner()
            .bind_core(CoreBindings {
                actions,
                context,
                providers,
                session_manager: Some(self.session_manager.clone()),
                model_runtime: Some(self.model_runtime.clone()),
            })
            .await;
    }
}

fn stale_outcome(request: &NestedToolRequest) -> AgentToolCallOutcome {
    AgentToolCallOutcome {
        tool_call: ToolCall {
            id: format!("{}/0", request.caller_id),
            name: request.name.clone(),
            arguments: Value::Object(Map::new()),
            thought_signature: None,
            namespace: None,
            arguments_error: None,
        },
        result: AgentToolResult {
            content: Some(vec![InputContent::Text(
                "Nested tool calls are not available in this context".into(),
            )]),
            details: Some(Value::Object(Map::new())),
            ..Default::default()
        },
        is_error: true,
        duration_ms: None,
    }
}
