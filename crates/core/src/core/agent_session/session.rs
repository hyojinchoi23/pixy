use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_agent::{
    Agent, PublishedHistory,
    types::{AgentMessage, AgentState, AgentTool, QueueMode, ThinkingLevel},
};
use pixy_ai::{
    models::clamp_thinking_level,
    types::{AssistantMessage, Model},
};
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::core::{
    auth_guidance::{format_no_api_key_found_message, format_no_model_selected_message},
    compaction::{ContextUsageEstimate, estimate_projected_context_tokens},
    extensions::{
        AgentActivityOutcome, ContextUsage, CustomMessage, ExtensionRunner, SessionStartEvent,
        SessionStartReason, ToolDefinition,
    },
    mcp_servers::{ToolNameMatcher, create_tool_name_matcher},
    model_resolver::ScopedModel,
    model_runtime::ModelRuntime,
    resource_loader::ResourceLoader,
    session_environment::SessionEnvironment,
    session_manager::{SessionEntry, SharedSession, get_latest_compaction_entry},
    settings_manager::SettingsManager,
    source_info::SourceInfo,
    system_prompt::{NormalizedBuildSystemPromptOptions, PromptDocsPaths},
};

use super::{
    convert::as_assistant,
    types::{
        AgentLoopDriver, AgentSessionConfig, AgentSessionEvent, AgentSessionEventListener,
        ExtensionBindings, SessionStats, SessionTokens,
    },
};
use crate::core::extensions::{ExtensionCommandContextActions, ExtensionMode, ExtensionUIContext};

#[cfg(test)]
mod tests;

pub(super) struct ToolEntry {
    pub definition: Arc<ToolDefinition>,
    pub source_info: SourceInfo,
}

pub(super) type DeferredAction = Box<dyn FnOnce(AgentSession) -> BoxFuture<'static, ()> + Send>;

pub(super) struct State {
    pub is_agent_run_active: bool,
    pub retired: bool,
    pub draining_deferred_actions: usize,
    pub prompt_preflight_count: usize,
    pub agent_run_abort_requested: bool,
    pub steering_messages: Vec<String>,
    pub follow_up_messages: Vec<String>,
    pub pending_next_turn_messages: Vec<CustomMessage>,
    pub pending_custom_messages: Vec<CustomMessage>,
    pub turn_index: usize,
    pub entry_ids_by_message: HashMap<usize, String>,
    pub boundary_dispatched: HashSet<usize>,
    pub replaced_messages: HashMap<usize, (AgentMessage, AgentMessage)>,
    pub last_assistant_message: Option<Arc<AssistantMessage>>,
    pub last_activity_outcome: AgentActivityOutcome,
    pub is_before_settle: bool,
    pub abort_during_before_settle: bool,
    pub is_emitting_agent_settled: bool,
    pub deferred_settled_actions: Vec<DeferredAction>,
    pub scoped_models: Arc<[ScopedModel]>,
    pub base_tool_definitions: IndexMap<String, Arc<ToolDefinition>>,
    pub tool_definitions: IndexMap<String, ToolEntry>,
    pub tool_registry: IndexMap<String, Arc<AgentTool>>,
    pub bash_command_tools: Vec<Arc<AgentTool>>,
    pub bash_commands_enabled: bool,
    pub tool_prompt_snippets: IndexMap<String, String>,
    pub tool_prompt_guidelines: IndexMap<String, Vec<String>>,
    pub hidden_declarations: HashSet<String>,
    pub declared_tool_names: HashSet<String>,
    pub codemode_model_alias: bool,
    pub base_system_prompt_options: Option<NormalizedBuildSystemPromptOptions>,
    pub run_system_prompt_options: Option<NormalizedBuildSystemPromptOptions>,
    pub pending_tool_names: Vec<String>,
    pub restored_tool_names: HashSet<String>,
    pub mode_default_tool_names: HashSet<String>,
    pub default_tool_modifiers: Vec<String>,
    pub uses_default_tools: bool,
    pub session_start_event: SessionStartEvent,
    pub extension_ui_context: Option<Arc<dyn ExtensionUIContext>>,
    pub extension_mode: ExtensionMode,
    pub extension_command_context_actions: Option<ExtensionCommandContextActions>,
    pub extension_abort_handler: Option<Arc<dyn Fn() + Send + Sync>>,
    pub extension_shutdown_handler: Option<Arc<dyn Fn() + Send + Sync>>,
    pub extension_error_listener: Option<super::types::ExtensionErrorHandler>,
    pub model_change_listener: Option<super::types::ModelChangeListener>,
    pub extension_error_subscription: Option<crate::core::extensions::Subscription>,
    pub extensions_bound: bool,
    pub host_agent_loop: Option<Arc<dyn AgentLoopDriver>>,
    pub next_agent_loop: Option<Arc<dyn AgentLoopDriver>>,
    pub nested_calls: Arc<crate::core::nested_tool_calls::NestedToolCallRunner>,
    pub next_listener_id: u64,
    pub queued_image_messages: HashSet<usize>,
    pub normalized_queued_messages: HashMap<usize, AgentMessage>,
    pub manual_compaction_cancel: Option<Arc<CancellationToken>>,
    pub auto_compaction_cancel: Option<Arc<CancellationToken>>,
    pub overflow_recovery_attempted: bool,
    pub retry_cancel: Option<CancellationToken>,
    pub retry_attempt: u32,
    pub failed_response: Option<Arc<AssistantMessage>>,
    pub pending_bash_messages: Vec<Value>,
    pub bash_cancels: Vec<(u64, CancellationToken)>,
    pub next_bash_id: u64,
    pub branch_summary_cancel: Option<(u64, CancellationToken)>,
    pub next_branch_summary_id: u64,
    pub reload_in_progress: bool,
}

pub(super) struct ReservationGuard {
    inner: Arc<Inner>,
    token: Arc<CancellationToken>,
    release: fn(&mut State, &Arc<CancellationToken>),
}

impl ReservationGuard {
    pub(super) fn new(
        inner: &Arc<Inner>,
        token: Arc<CancellationToken>,
        release: fn(&mut State, &Arc<CancellationToken>),
    ) -> Self {
        Self {
            inner: inner.clone(),
            token,
            release,
        }
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        (self.release)(&mut self.inner.state.lock(), &self.token);
        self.inner.resolve_idle_wait_if_idle();
    }
}

pub(super) struct Inner {
    pub agent: Agent,
    pub session_manager: SharedSession,
    pub settings: Arc<Mutex<SettingsManager>>,
    pub model_runtime: Arc<Mutex<ModelRuntime>>,
    pub resource_loader: Mutex<Box<dyn ResourceLoader + Send>>,
    pub runner_slot: Mutex<Arc<ExtensionRunner>>,
    pub runner_ref: Option<crate::core::sdk::ExtensionRunnerRef>,
    pub environment: SessionEnvironment,
    #[cfg(test)]
    pub prompt_clock: Box<dyn Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync>,
    pub cwd: PathBuf,
    pub docs: PromptDocsPaths,
    pub custom_tools: Vec<ToolDefinition>,
    pub base_tools_override: Option<IndexMap<String, ToolDefinition>>,
    pub detached_children: Option<Arc<crate::utils::shell::DetachedChildTracker>>,
    pub shell_tasks: Arc<super::shell_tasks::ShellTasks>,
    pub bash_commands: std::sync::OnceLock<Arc<super::bash_commands::BashCommands>>,
    pub allowed_tools: Option<ToolNameMatcher>,
    pub allowlist_filters_mcp: bool,
    pub excluded_tools: Option<ToolNameMatcher>,
    pub state: Mutex<State>,
    pub listeners: Mutex<Vec<(u64, AgentSessionEventListener)>>,
    pub idle: Notify,
    pub initial_stream_fn: pixy_agent::types::StreamFn,
    pub custom_stream: bool,
    pub cache_warmer: Option<crate::core::cache_warmer::CacheWarmer>,
    pub unsubscribe_agent: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shell_tasks.shutdown();
    }
}

#[derive(Clone)]
pub struct AgentSession {
    pub(super) inner: Arc<Inner>,
}

pub(super) fn queue_mode_name(mode: QueueMode) -> &'static str {
    match mode {
        QueueMode::All => "all",
        QueueMode::OneAtATime => "one-at-a-time",
    }
}

pub(super) fn run_eagerly(future: impl std::future::Future<Output = ()> + Send + 'static) {
    let mut future = Box::pin(future);
    let waker = futures::task::noop_waker();
    let mut context = std::task::Context::from_waker(&waker);
    if future.as_mut().poll(&mut context).is_pending() {
        spawn_detached(future);
    }
}

pub(super) fn spawn_detached(future: impl std::future::Future<Output = ()> + Send + 'static) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(future);
    } else {
        std::thread::spawn(move || futures::executor::block_on(future));
    }
}

impl AgentSession {
    pub async fn new(config: AgentSessionConfig) -> Self {
        Self::new_inner(
            config,
            #[cfg(test)]
            Box::new(|| chrono::Local::now().fixed_offset()),
        )
        .await
    }

    async fn new_inner(
        config: AgentSessionConfig,
        #[cfg(test)] prompt_clock: Box<
            dyn Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync,
        >,
    ) -> Self {
        let runner = config.resource_loader.get_extensions().runner.clone();
        let allowlist_filters_mcp = config.allowed_tool_names.as_ref().is_some_and(|names| {
            names.is_empty() || names.iter().any(|entry| entry.starts_with("mcp__"))
        });
        let uses_default_tools = config.uses_default_tools
            || (config.initial_active_tool_names.is_none() && config.base_tools_override.is_none());
        let mut mode_default_tool_names = HashSet::new();
        if uses_default_tools {
            let settings = config.settings_manager.lock();
            let explicit = settings.explicit_default_tool_names(&config.default_tool_modifiers);
            let selected = config
                .initial_active_tool_names
                .clone()
                .unwrap_or_else(|| settings.get_default_tool_names());
            mode_default_tool_names.extend(selected.into_iter().filter(|name| {
                settings.tool_mode_defaults().contains(&name.as_str()) && !explicit.contains(name)
            }));
        }
        let state = State {
            is_agent_run_active: false,
            retired: false,
            draining_deferred_actions: 0,
            prompt_preflight_count: 0,
            agent_run_abort_requested: false,
            steering_messages: Vec::new(),
            follow_up_messages: Vec::new(),
            pending_next_turn_messages: Vec::new(),
            pending_custom_messages: Vec::new(),
            turn_index: 0,
            entry_ids_by_message: HashMap::new(),
            boundary_dispatched: HashSet::new(),
            replaced_messages: HashMap::new(),
            last_assistant_message: None,
            last_activity_outcome: AgentActivityOutcome::Completed,
            is_before_settle: false,
            abort_during_before_settle: false,
            is_emitting_agent_settled: false,
            deferred_settled_actions: Vec::new(),
            scoped_models: config.scoped_models.into(),
            base_tool_definitions: IndexMap::new(),
            tool_definitions: IndexMap::new(),
            tool_registry: IndexMap::new(),
            bash_command_tools: Vec::new(),
            bash_commands_enabled: false,
            tool_prompt_snippets: IndexMap::new(),
            tool_prompt_guidelines: IndexMap::new(),
            hidden_declarations: HashSet::new(),
            declared_tool_names: HashSet::new(),
            codemode_model_alias: false,
            base_system_prompt_options: None,
            run_system_prompt_options: None,
            pending_tool_names: Vec::new(),
            restored_tool_names: HashSet::new(),
            mode_default_tool_names,
            default_tool_modifiers: config.default_tool_modifiers,
            uses_default_tools,
            session_start_event: config.session_start_event.unwrap_or(SessionStartEvent {
                reason: SessionStartReason::Startup,
                previous_session_file: None,
            }),
            extension_ui_context: None,
            extension_mode: ExtensionMode::Print,
            extension_command_context_actions: None,
            extension_abort_handler: None,
            extension_shutdown_handler: None,
            extension_error_listener: None,
            model_change_listener: None,
            extension_error_subscription: None,
            extensions_bound: false,
            host_agent_loop: config.agent_loop,
            next_agent_loop: None,
            nested_calls: Arc::default(),
            next_listener_id: 0,
            queued_image_messages: HashSet::new(),
            normalized_queued_messages: HashMap::new(),
            manual_compaction_cancel: None,
            auto_compaction_cancel: None,
            overflow_recovery_attempted: false,
            retry_cancel: None,
            retry_attempt: 0,
            failed_response: None,
            pending_bash_messages: Vec::new(),
            bash_cancels: Vec::new(),
            next_bash_id: 0,
            branch_summary_cancel: None,
            next_branch_summary_id: 0,
            reload_in_progress: false,
        };
        let initial_stream_fn = config.agent.stream_fn();
        let inner = Arc::new(Inner {
            agent: config.agent,
            session_manager: config.session_manager,
            settings: config.settings_manager,
            model_runtime: config.model_runtime,
            resource_loader: Mutex::new(config.resource_loader),
            runner_slot: Mutex::new(runner),
            runner_ref: config.runner_ref,
            environment: config.environment,
            #[cfg(test)]
            prompt_clock,
            cwd: config.cwd,
            docs: config.docs,
            custom_tools: config.custom_tools,
            base_tools_override: config.base_tools_override,
            detached_children: config.detached_children,
            shell_tasks: Arc::default(),
            bash_commands: std::sync::OnceLock::new(),
            allowed_tools: config
                .allowed_tool_names
                .as_deref()
                .map(create_tool_name_matcher),
            allowlist_filters_mcp,
            excluded_tools: config
                .excluded_tool_names
                .as_deref()
                .map(create_tool_name_matcher),
            state: Mutex::new(state),
            listeners: Mutex::new(Vec::new()),
            idle: Notify::new(),
            initial_stream_fn,
            custom_stream: config.custom_stream,
            cache_warmer: config.cache_warmer,
            unsubscribe_agent: Mutex::new(None),
        });
        if let Some(warmer) = &inner.cache_warmer {
            let weak = Arc::downgrade(&inner);
            warmer.set_on_warmed(Some(Arc::new(move |entry| {
                if let Some(inner) = weak.upgrade() {
                    inner.emit(AgentSessionEvent::EntryAppended { entry });
                }
            })));
        }
        let session = Self { inner };
        session.inner.subscribe_agent();
        session.inner.install_agent_hooks();
        session
            .inner
            .build_runtime(config.initial_active_tool_names, true)
            .await;
        let (uses_default_tools, modifiers) = {
            let state = session.inner.state.lock();
            (
                state.uses_default_tools,
                state.default_tool_modifiers.clone(),
            )
        };
        if uses_default_tools {
            session.inner.restore_tools_from_transcript(&modifiers);
        }
        session
    }

    pub(super) fn from_inner(inner: Arc<Inner>) -> Self {
        Self { inner }
    }

    pub fn agent(&self) -> &Agent {
        &self.inner.agent
    }

    pub fn session_manager(&self) -> &SharedSession {
        &self.inner.session_manager
    }

    pub fn settings_manager(&self) -> &Arc<Mutex<SettingsManager>> {
        &self.inner.settings
    }

    pub fn model_runtime(&self) -> &Arc<Mutex<ModelRuntime>> {
        &self.inner.model_runtime
    }

    pub fn extension_runner(&self) -> Arc<ExtensionRunner> {
        self.inner.runner()
    }

    pub fn cwd(&self) -> &Path {
        &self.inner.cwd
    }

    pub fn with_resource_loader<T>(&self, read: impl FnOnce(&dyn ResourceLoader) -> T) -> T {
        let loader = self.inner.resource_loader.lock();
        read(&**loader)
    }

    pub fn state(&self) -> AgentState {
        self.inner.agent.state()
    }

    pub fn messages(&self) -> Vec<AgentMessage> {
        self.inner.agent.messages()
    }

    pub fn message_count(&self) -> usize {
        self.inner.agent.message_count()
    }

    pub fn start_published_history(&self) -> PublishedHistory {
        self.inner.agent.start_published_history()
    }

    pub fn model(&self) -> Option<Arc<Model>> {
        self.inner.current_model()
    }

    pub fn routed_model(&self) -> Option<(Arc<Model>, Option<ThinkingLevel>)> {
        self.inner.routed_model()
    }

    pub fn thinking_level(&self) -> ThinkingLevel {
        self.inner.agent.thinking_level()
    }

    pub fn is_streaming(&self) -> bool {
        self.inner.state.lock().is_agent_run_active
    }

    pub fn is_idle(&self) -> bool {
        self.inner.is_idle()
    }

    pub fn is_compacting(&self) -> bool {
        self.inner.is_compacting()
    }

    pub fn is_retrying(&self) -> bool {
        self.inner.state.lock().retry_cancel.is_some()
    }

    pub fn retry_attempt(&self) -> u32 {
        self.inner.state.lock().retry_attempt
    }

    pub fn steering_mode(&self) -> QueueMode {
        self.inner.agent.steering_mode()
    }

    pub fn follow_up_mode(&self) -> QueueMode {
        self.inner.agent.follow_up_mode()
    }

    pub fn auto_compaction_enabled(&self) -> bool {
        self.inner.settings.lock().get_compaction_enabled()
    }

    pub fn set_auto_compaction_enabled(&self, enabled: bool) {
        self.inner.settings.lock().set_compaction_enabled(enabled);
    }

    pub fn auto_retry_enabled(&self) -> bool {
        self.inner.settings.lock().get_retry_enabled()
    }

    pub fn set_auto_retry_enabled(&self, enabled: bool) {
        self.inner.settings.lock().set_retry_enabled(enabled);
    }

    pub fn session_file(&self) -> Option<PathBuf> {
        self.inner
            .session_manager
            .lock()
            .get_session_file()
            .map(Path::to_owned)
    }

    pub fn session_id(&self) -> String {
        self.inner
            .session_manager
            .lock()
            .get_session_id()
            .to_owned()
    }

    pub fn session_name(&self) -> Option<String> {
        self.inner.session_manager.lock().get_session_name()
    }

    pub fn scoped_models(&self) -> Arc<[ScopedModel]> {
        self.inner.state.lock().scoped_models.clone()
    }

    pub fn set_scoped_models(&self, scoped_models: Vec<ScopedModel>) {
        self.inner.state.lock().scoped_models = scoped_models.into();
    }

    pub fn system_prompt(&self) -> String {
        self.inner.system_prompt()
    }

    pub fn export_to_jsonl(&self, output_path: Option<&Path>) -> std::io::Result<PathBuf> {
        let session = self.inner.session_manager.lock();
        crate::core::session_export::export_session_to_jsonl(
            &**session,
            output_path,
            &self.inner.environment,
            None,
        )
    }

    fn export_theme(&self) -> crate::core::export_html::ExportTheme {
        use crate::modes::interactive::theme::{get_export_theme, system_export_theme};

        let environment = &self.inner.environment;
        let name = self.inner.settings.lock().get_theme().map(str::to_owned);
        get_export_theme(name.as_deref(), environment).unwrap_or_else(|_| system_export_theme())
    }

    pub fn export_to_html(
        &self,
        output_path: Option<&Path>,
        theme: Option<&crate::core::export_html::ExportTheme>,
    ) -> Result<std::path::PathBuf, crate::core::export_html::ExportError> {
        use crate::core::export_html::{
            ExportAgentState, ExportOptions, ExportToolInfo, export_session_to_html,
        };
        use futures::FutureExt;

        let default_theme;
        let theme = match theme {
            Some(theme) => theme,
            None => {
                default_theme = self.export_theme();
                &default_theme
            }
        };
        let mut options = ExportOptions::new(theme);
        options.output_path = output_path.map(Path::to_path_buf);
        let active = self.get_active_tool_names();
        let tools = self
            .get_all_tools()
            .into_iter()
            .filter(|tool| active.contains(&tool.name))
            .map(|tool| ExportToolInfo {
                name: tool.name,
                description: tool.description,
                parameters: tool.parameters,
            })
            .collect();
        let state = ExportAgentState {
            system_prompt: Some(self.system_prompt()),
            tools: Some(tools),
        };
        let manager = self.inner.session_manager.lock();
        // INFALLIBLE: the export future has no await point that can pend.
        export_session_to_html(&self.inner.environment, &**manager, Some(&state), options)
            .now_or_never()
            .expect("export has no pending await")
    }

    pub fn subscribe(
        &self,
        listener: impl Fn(&AgentSessionEvent) + Send + Sync + 'static,
    ) -> Box<dyn Fn() + Send + Sync> {
        let id = {
            let mut state = self.inner.state.lock();
            state.next_listener_id += 1;
            state.next_listener_id
        };
        self.inner.listeners.lock().push((id, Arc::new(listener)));
        let weak = Arc::downgrade(&self.inner);
        Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                inner
                    .listeners
                    .lock()
                    .retain(|(listener_id, _)| *listener_id != id);
            }
        })
    }

    pub fn cache_warming_status(&self) -> Option<crate::core::cache_warmer::CacheWarmingStatus> {
        self.inner
            .cache_warmer
            .as_ref()
            .map(|warmer| warmer.status())
    }

    pub fn set_cache_warming_mode(&self, mode: &str) {
        self.inner.settings.lock().set_cache_warming_mode(mode);
        if let Some(warmer) = &self.inner.cache_warmer {
            warmer.on_mode_changed();
        }
    }

    pub(crate) fn retire(&self) {
        let mut state = self.inner.state.lock();
        state.retired = true;
        state.deferred_settled_actions.clear();
    }

    pub(crate) fn install_extension_bindings(&self, bindings: ExtensionBindings) {
        self.inner.install_extension_bindings(bindings);
    }

    pub(crate) async fn start_bound_extensions(&self) {
        self.inner.start_bound_extensions().await;
    }

    pub(crate) fn shell_task_generation(&self) -> u64 {
        self.inner.shell_tasks.generation()
    }

    pub(crate) fn update_shell_task_generation(&self, generation: u64) {
        self.inner.shell_tasks.set_generation(generation);
    }

    pub(crate) fn transfer_shell_tasks_to(&self, replacement: &Self, generation: u64) {
        if Arc::ptr_eq(&self.inner, &replacement.inner) {
            self.update_shell_task_generation(generation);
        } else {
            self.inner
                .shell_tasks
                .transfer_to(&replacement.inner.shell_tasks, generation);
        }
    }

    pub(crate) fn dispose_for_replacement(&self) {
        self.dispose_inner();
    }

    pub fn dispose(&self) {
        self.inner.shell_tasks.shutdown();
        self.dispose_inner();
    }

    fn dispose_inner(&self) {
        if let Some(warmer) = &self.inner.cache_warmer {
            warmer.set_on_warmed(None);
            warmer.cancel();
        }
        self.abort_retry();
        self.abort_compaction();
        self.abort_branch_summary();
        self.abort_bash();
        self.inner.agent.abort();
        self.inner.runner().invalidate(None);
        if let Some(unsubscribe) = self.inner.unsubscribe_agent.lock().take() {
            unsubscribe();
        }
        self.inner.listeners.lock().clear();
    }

    pub fn refresh_context(&self) {
        self.inner.refresh_finalized_context();
    }

    pub async fn wait_for_idle(&self) {
        loop {
            let notified = self.inner.idle.notified();
            if self.inner.is_idle() {
                return;
            }
            notified.await;
        }
    }

    pub async fn abort(&self) {
        self.begin_abort();
        self.wait_for_idle().await;
    }

    pub(super) fn begin_abort(&self) {
        {
            let mut state = self.inner.state.lock();
            if state.is_agent_run_active {
                state.agent_run_abort_requested = true;
            }
        }
        self.abort_retry();
        self.abort_compaction();
        self.abort_branch_summary();
        {
            let mut state = self.inner.state.lock();
            if state.is_before_settle {
                state.abort_during_before_settle = true;
            }
        }
        self.inner.agent.abort();
    }

    pub fn register_agent_loop(&self, driver: Arc<dyn AgentLoopDriver>) {
        let mut state = self.inner.state.lock();
        if state.is_agent_run_active {
            state.next_agent_loop = Some(driver);
        } else {
            state.host_agent_loop = Some(driver);
            state.next_agent_loop = None;
        }
    }

    pub fn set_session_name(&self, name: &str) {
        let _ = self.try_set_session_name(name);
    }

    /// Like `set_session_name`, but reports a failed write instead of dropping it.
    pub fn try_set_session_name(&self, name: &str) -> Result<(), String> {
        let appended = self.inner.session_manager.lock().append_session_info(name);
        if let Err(error) = appended {
            return Err(error.to_string());
        }
        let name = self.session_name();
        self.inner
            .emit(AgentSessionEvent::SessionInfoChanged { name: name.clone() });
        let runner = self.inner.runner().clone();
        spawn_detached(async move {
            runner
                .emit(crate::core::extensions::SessionInfoChangedEvent { name })
                .await;
        });
        Ok(())
    }

    pub fn get_last_assistant_text(&self) -> Option<String> {
        let messages = self.messages();
        let message = messages.iter().rev().find_map(|message| {
            let assistant = as_assistant(message)?;
            let has_text = assistant.content.iter().any(|content| {
                matches!(content, pixy_ai::types::AssistantContent::Text(text) if !text.text.trim().is_empty())
            });
            (assistant.stop_reason == pixy_ai::types::StopReason::Stop || has_text)
                .then_some(assistant)
        })?;
        let text: String = message
            .content
            .iter()
            .filter_map(|content| match content {
                pixy_ai::types::AssistantContent::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub fn get_user_messages_for_forking(&self) -> Vec<(String, String)> {
        let manager = self.inner.session_manager.lock();
        manager
            .get_entries()
            .iter()
            .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
            .filter_map(|entry| {
                let text = crate::core::messages::content_text(&entry["message"]["content"], "");
                (!text.is_empty())
                    .then(|| (entry["id"].as_str().unwrap_or_default().to_owned(), text))
            })
            .collect()
    }

    pub fn get_context_usage(&self) -> Option<ContextUsage> {
        let model = self.inner.limits_model()?;
        let context_window = model.context_window;
        if context_window <= 0 {
            return None;
        }
        let manager = self.inner.session_manager.lock();
        let projection = manager.build_session_projection();
        let branch = manager.get_branch(None);
        if let Some(latest) = get_latest_compaction_entry(&branch) {
            let latest_id = latest["id"].as_str().unwrap_or_default().to_owned();
            let compaction_index = branch
                .iter()
                .position(|entry| entry["id"].as_str() == Some(latest_id.as_str()))?;
            let projected: HashSet<String> = projection
                .entries
                .iter()
                .filter(|entry| {
                    entry.messages.iter().any(|message| {
                        message["role"] == "assistant"
                            && message["stopReason"] != "aborted"
                            && message["stopReason"] != "error"
                            && message["usage"]["totalTokens"].as_i64().unwrap_or(0) > 0
                    })
                })
                .filter_map(|entry| entry.source_entry["id"].as_str().map(str::to_owned))
                .collect();
            let has_post_usage = branch[compaction_index + 1..].iter().any(|entry| {
                entry["id"]
                    .as_str()
                    .is_some_and(|id| projected.contains(id))
            });
            if !has_post_usage {
                return Some(ContextUsage {
                    tokens: None,
                    context_window: context_window as u64,
                    percent: None,
                });
            }
        }
        let ContextUsageEstimate { tokens, .. } =
            estimate_projected_context_tokens(&projection, &branch);
        Some(ContextUsage {
            tokens: Some(tokens as u64),
            context_window: context_window as u64,
            percent: Some(tokens as f64 / context_window as f64 * 100.0),
        })
    }

    pub fn get_session_stats(&self) -> SessionStats {
        let context_usage = self.get_context_usage();
        let manager = self.inner.session_manager.lock();
        let mut stats = SessionStats {
            session_file: manager.get_session_file().map(Path::to_owned),
            session_id: manager.get_session_id().to_owned(),
            context_usage,
            ..SessionStats::default()
        };
        let mut tokens = SessionTokens::default();
        let mut add_usage = |usage: &Value| {
            tokens.input += usage["input"].as_i64().unwrap_or(0);
            tokens.output += usage["output"].as_i64().unwrap_or(0);
            tokens.cache_read += usage["cacheRead"].as_i64().unwrap_or(0);
            tokens.cache_write += usage["cacheWrite"].as_i64().unwrap_or(0);
            stats.cost += usage["cost"]["total"].as_f64().unwrap_or(0.0);
        };
        for entry in manager.get_entries() {
            match entry["type"].as_str() {
                Some("usage") => add_usage(&entry["usage"]),
                Some("branch_summary" | "compaction") if entry["usage"].is_object() => {
                    add_usage(&entry["usage"]);
                }
                Some("message") => {
                    stats.total_messages += 1;
                    let message = &entry["message"];
                    match message["role"].as_str() {
                        Some("user") => stats.user_messages += 1,
                        Some("toolResult") => {
                            stats.tool_results += 1;
                            if message["usage"].is_object() {
                                add_usage(&message["usage"]);
                            }
                        }
                        Some("assistant") => {
                            stats.assistant_messages += 1;
                            stats.tool_calls += message["content"].as_array().map_or(0, |blocks| {
                                blocks
                                    .iter()
                                    .filter(|block| block["type"] == "toolCall")
                                    .count()
                            });
                            add_usage(&message["usage"]);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        tokens.total = tokens.input + tokens.output + tokens.cache_read + tokens.cache_write;
        stats.tokens = tokens;
        stats
    }

    pub async fn bind_extensions(&self, bindings: ExtensionBindings) {
        self.inner.bind_extensions(bindings).await;
    }
}

impl Inner {
    pub(super) fn runner(&self) -> Arc<ExtensionRunner> {
        self.runner_slot.lock().clone()
    }

    pub(super) fn is_idle(&self) -> bool {
        !self.state.lock().is_agent_run_active && !self.is_compacting()
    }

    pub(super) fn is_compacting(&self) -> bool {
        let state = self.state.lock();
        state.auto_compaction_cancel.is_some()
            || state.manual_compaction_cancel.is_some()
            || state.branch_summary_cancel.is_some()
    }

    pub(super) fn limits_resize_options(
        &self,
    ) -> Option<crate::utils::image_resize::ImageResizeOptions> {
        self.limits_model().and_then(|model| {
            model
                .input_limits
                .as_ref()
                .and_then(|limits| limits.images.as_ref())
                .and_then(|images| images.resize.as_ref())
                .map(crate::core::tools::read::resize_options_from_model)
        })
    }

    pub(super) fn current_model(&self) -> Option<Arc<Model>> {
        self.agent.selected_model()
    }

    pub(super) fn emit(&self, event: AgentSessionEvent) {
        let listeners: Vec<AgentSessionEventListener> = self
            .listeners
            .lock()
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(&event);
        }
    }

    pub(super) fn resolve_idle_wait_if_idle(&self) {
        if self.is_idle() {
            self.idle.notify_waiters();
        }
    }

    pub(super) fn refresh_finalized_context(&self) {
        let projection = self.session_manager.lock().build_session_projection();
        let messages = self.adopt_projection(&projection);
        self.agent.set_messages(messages);
    }

    pub(super) fn system_prompt(&self) -> String {
        let options = {
            let state = self.state.lock();
            state
                .run_system_prompt_options
                .clone()
                .or_else(|| state.base_system_prompt_options.clone())
        };
        options
            .and_then(|options| {
                crate::core::system_prompt::build_normalized_system_prompt(&options).ok()
            })
            .unwrap_or_default()
    }

    pub(super) async fn check_auth(&self, provider: &str) -> bool {
        if self.model_runtime.lock().has_configured_auth(provider) {
            return true;
        }
        self.check_auth_fresh(provider).await.unwrap_or(false)
    }

    pub(super) async fn check_auth_fresh(&self, provider: &str) -> Result<bool, String> {
        let runtime = self.model_runtime.clone();
        let provider = provider.to_owned();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let guard = runtime.lock();
            handle
                .block_on(guard.check_auth(&provider, Default::default()))
                .map(|check| check.is_some())
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub(super) fn clamp_thinking_level(&self, level: ThinkingLevel) -> ThinkingLevel {
        match self.current_model() {
            Some(model) => clamp_thinking_level(&model, level),
            None => ThinkingLevel::Off,
        }
    }

    pub(super) fn no_api_key_message(&self, provider: &str) -> String {
        format_no_api_key_found_message(Some(provider), Path::new(&self.docs.docs))
    }

    pub(super) fn no_model_message(&self) -> String {
        format_no_model_selected_message(Path::new(&self.docs.docs))
    }

    pub(super) fn report_runtime_error(&self, event: &str, error: String) {
        self.runner()
            .emit_error(crate::core::extensions::ExtensionError {
                extension_path: PathBuf::from("<runtime>"),
                event: event.to_owned(),
                error,
            });
    }

    pub(super) fn find_entry(&self, id: &str) -> Option<SessionEntry> {
        self.session_manager.lock().get_entry(id).cloned()
    }
}
