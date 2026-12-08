use std::sync::Arc;

use pixy_agent::types::{AgentTool, AgentToolCallOutcome, AgentToolResult};
use pixy_ai::types::{InputContent, Model, StreamError, ThinkingLevel, ToolCall};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::core::{
    agent_session::tool_loadout::{ExtensionToolLoadout, ExtensionToolLoadoutRequest},
    model_registry::ModelRegistry,
    model_resolver::ScopedModel,
    session_manager::SessionStorage,
    settings_schema::Settings,
};

use super::super::registration::model_registry;
use super::*;

const UNBOUND: &str =
    "Extension runtime not initialized. Action methods cannot be called during extension loading.";

impl ExtensionRunner {
    pub fn get_ui_context(&self) -> Arc<dyn ExtensionUIContext> {
        self.create_context()
            .ui()
            .unwrap_or_else(|_| Arc::new(NoUi))
    }

    fn ui_binding(&self) -> ExtensionResult<Option<Arc<dyn ExtensionUIContext>>> {
        let state = self.inner.state.lock();
        state.check_active()?;
        Ok(state.ui.clone())
    }

    fn core_binding(&self) -> ExtensionResult<Option<Arc<CoreBindings>>> {
        let state = self.inner.state.lock();
        state.check_active()?;
        Ok(state.core.clone())
    }

    async fn prompt_ui(&self, request: UiRequest) -> ExtensionResult<UiResponse> {
        let Some(ui) = self.ui_binding()? else {
            return Ok(UiResponse::None);
        };
        let prompt = match &request {
            UiRequest::Select { title, .. } => (UiPromptKind::Select, Some(title.clone())),
            UiRequest::Confirm { title, .. } => (UiPromptKind::Confirm, Some(title.clone())),
            UiRequest::Input { title, .. } => (UiPromptKind::Input, Some(title.clone())),
            UiRequest::Editor { title, .. } => (UiPromptKind::Editor, Some(title.clone())),
            UiRequest::Custom { .. } => (UiPromptKind::Custom, None),
        };
        let _guard = self.begin_ui_prompt(UiPrompt {
            kind: prompt.0,
            title: prompt.1.filter(|title| !title.is_empty()),
        });
        ui.prompt(request).await
    }

    async fn ask_ui(
        &self,
        questions: Vec<AskQuestion>,
        signal: Option<CancellationToken>,
    ) -> ExtensionResult<Option<Vec<AskAnswer>>> {
        let Some(ui) = self.ui_binding()? else {
            return Ok(None);
        };
        let _guard = self.begin_ui_prompt(UiPrompt {
            kind: UiPromptKind::Custom,
            title: questions.first().map(|question| question.question.clone()),
        });
        ui.ask(questions, signal).await
    }

    fn begin_ui_prompt(&self, prompt: UiPrompt) -> UiPromptGuard<'_> {
        let outer = {
            let mut state = self.inner.state.lock();
            match &mut state.ui_prompt {
                Some((depth, _)) => {
                    *depth += 1;
                    false
                }
                slot @ None => {
                    *slot = Some((1, prompt.clone()));
                    true
                }
            }
        };
        if outer {
            self.queue_notification(UiPromptStartEvent(prompt));
        }
        UiPromptGuard { runner: self }
    }

    pub fn wrap_registered_tool(&self, registered: &RegisteredTool) -> AgentTool {
        let definition = &registered.definition;
        let execute = definition.execute.clone();
        let inner = Arc::downgrade(&self.inner);
        let mut tool = AgentTool::new(
            (*definition.declaration).clone(),
            &definition.label,
            Arc::new(move |execution| {
                let inner = inner.clone();
                let execute = execute.clone();
                Box::pin(async move {
                    let runner = Self::upgrade(&inner).map_err(StreamError::new)?;
                    let ctx = runner
                        .create_tool_context(&execution.tool_call_id, execution.signal.clone());
                    execute((execution, ctx)).await.map_err(StreamError::new)
                })
            }),
        );
        tool.output_schema = definition.options.output_schema.clone();
        tool.execution_mode = definition.options.execution_mode;
        tool.prepare_arguments = definition.options.prepare_arguments.clone();
        tool
    }
}

struct UiPromptGuard<'a> {
    runner: &'a ExtensionRunner,
}

impl UiPromptGuard<'_> {
    fn finish(&self) -> Option<UiPrompt> {
        let mut state = self.runner.inner.state.lock();
        let (depth, _) = state.ui_prompt.as_mut()?;
        *depth -= 1;
        if *depth == 0 {
            state.ui_prompt.take().map(|(_, prompt)| prompt)
        } else {
            None
        }
    }
}

impl Drop for UiPromptGuard<'_> {
    fn drop(&mut self) {
        if let Some(prompt) = self.finish() {
            self.runner.queue_notification(UiPromptEndEvent(prompt));
        }
    }
}

impl ExtensionContext {
    pub(super) fn runner(&self) -> ExtensionResult<ExtensionRunner> {
        ExtensionRunner::upgrade(&self.inner)
    }

    fn core(&self) -> ExtensionResult<Arc<CoreBindings>> {
        self.runner()?.core_binding()?.ok_or_else(|| UNBOUND.into())
    }

    fn context_action<T>(
        &self,
        f: impl FnOnce(&ExtensionContextActions) -> Option<T>,
        default: T,
    ) -> ExtensionResult<T> {
        let core = self.runner()?.core_binding()?;
        Ok(core
            .as_ref()
            .and_then(|core| f(&core.context))
            .unwrap_or(default))
    }

    pub fn mode(&self) -> ExtensionResult<ExtensionMode> {
        Ok(self.runner()?.inner.state.lock().mode)
    }

    pub fn has_ui(&self) -> ExtensionResult<bool> {
        Ok(self.runner()?.has_ui())
    }

    pub fn ui(&self) -> ExtensionResult<Arc<dyn ExtensionUIContext>> {
        let runner = self.runner()?;
        let Some(ui) = runner.ui_binding()? else {
            return Ok(Arc::new(NoUi));
        };
        Ok(Arc::new(BoundUi {
            session: self.clone(),
            ui,
        }))
    }

    pub fn env(&self, name: &str) -> ExtensionResult<Option<String>> {
        Ok(self.runner()?.inner.environment.env(name))
    }

    pub fn cwd(&self) -> ExtensionResult<PathBuf> {
        Ok(self.runner()?.inner.environment.cwd().to_owned())
    }

    pub fn environment(&self) -> ExtensionResult<SessionEnvironment> {
        Ok(self.runner()?.inner.environment.clone())
    }

    pub(crate) fn settings(&self) -> ExtensionResult<Settings> {
        Ok(self.core()?.actions.get_settings.as_ref().ok_or(UNBOUND)?())
    }

    pub fn home_dir(&self) -> ExtensionResult<PathBuf> {
        Ok(self.runner()?.inner.environment.home_dir().to_owned())
    }

    pub fn with_session_manager<T>(
        &self,
        read: impl FnOnce(&dyn SessionStorage) -> T,
    ) -> ExtensionResult<T> {
        let core = self.core()?;
        let manager = core
            .session_manager
            .as_ref()
            .ok_or("Extension session manager is not bound")?;
        Ok(read(&**manager.lock()))
    }

    pub fn with_model_registry<T>(
        &self,
        f: impl FnOnce(&mut ModelRegistry<'_>) -> T,
    ) -> ExtensionResult<T> {
        model_registry(&*self.core()?, f)
    }

    pub fn model(&self) -> ExtensionResult<Option<Arc<Model>>> {
        self.context_action(|ctx| ctx.get_model.as_ref().map(|get| get()), None)
    }

    pub fn scoped_models(&self) -> ExtensionResult<Arc<[ScopedModel]>> {
        self.context_action(
            |ctx| ctx.get_scoped_models.as_ref().map(|get| get()),
            Arc::default(),
        )
    }

    pub fn thinking_level(&self) -> ExtensionResult<Option<ThinkingLevel>> {
        Ok(self
            .runner()?
            .core_binding()?
            .and_then(|core| core.actions.get_thinking_level.as_ref().map(|get| get())))
    }

    pub fn is_idle(&self) -> ExtensionResult<bool> {
        self.context_action(|ctx| ctx.is_idle.as_ref().map(|get| get()), true)
    }

    pub fn is_project_trusted(&self) -> ExtensionResult<bool> {
        self.context_action(|ctx| ctx.is_project_trusted.as_ref().map(|get| get()), true)
    }

    pub fn signal(&self) -> ExtensionResult<Option<CancellationToken>> {
        self.context_action(|ctx| ctx.get_signal.as_ref().map(|get| get()), None)
    }

    pub fn abort(&self) -> ExtensionResult<()> {
        self.context_action(|ctx| ctx.abort.as_ref().map(|abort| abort()), ())
    }

    pub fn has_pending_messages(&self) -> ExtensionResult<bool> {
        self.context_action(
            |ctx| ctx.has_pending_messages.as_ref().map(|get| get()),
            false,
        )
    }

    pub fn shutdown(&self) -> ExtensionResult<()> {
        self.context_action(|ctx| ctx.shutdown.as_ref().map(|shutdown| shutdown()), ())
    }

    pub fn get_context_usage(&self) -> ExtensionResult<Option<ContextUsage>> {
        self.context_action(|ctx| ctx.get_context_usage.as_ref().map(|get| get()), None)
    }

    pub fn compact(&self, options: CompactOptions) -> ExtensionResult<()> {
        self.context_action(
            |ctx| ctx.compact.as_ref().map(|compact| compact(options)),
            (),
        )
    }

    pub fn get_system_prompt(&self) -> ExtensionResult<String> {
        if let Some(prompt) = &self.prompt {
            self.runner()?;
            return Ok(prompt.render());
        }
        self.context_action(
            |ctx| ctx.get_system_prompt.as_ref().map(|get| get()),
            String::new(),
        )
    }

    pub async fn emit<E: SessionEvent>(&self, event: E) -> ExtensionResult<Option<E::Output>> {
        Ok(self.runner()?.emit(event).await)
    }

    pub(super) fn core_get_active_tools(&self) -> ExtensionResult<Vec<String>> {
        let core = self.core()?;
        Ok(core
            .actions
            .get_active_tools
            .as_ref()
            .map_or_else(Vec::new, |get| get()))
    }

    fn send_message(
        &self,
        message: CustomMessage,
        options: SendMessageOptions,
    ) -> ExtensionResult<()> {
        self.core()?.actions.send_message.as_ref().ok_or(UNBOUND)?((message, options));
        Ok(())
    }

    fn send_user_message(
        &self,
        content: MessageContent,
        options: SendUserMessageOptions,
    ) -> ExtensionResult<()> {
        self.core()?
            .actions
            .send_user_message
            .as_ref()
            .ok_or(UNBOUND)?((content, options));
        Ok(())
    }
}

struct BoundUi {
    session: ExtensionContext,
    ui: Arc<dyn ExtensionUIContext>,
}

impl ExtensionUIContext for BoundUi {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            let runner = self.session.runner()?;
            runner.prompt_ui(request).await
        })
    }

    fn ask(
        &self,
        questions: Vec<AskQuestion>,
        signal: Option<CancellationToken>,
    ) -> ExtensionFuture<'_, Option<Vec<AskAnswer>>> {
        Box::pin(async move {
            let runner = self.session.runner()?;
            runner.ask_ui(questions, signal).await
        })
    }

    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        if self.session.runner().is_ok() {
            self.ui.notify(message, level);
        }
    }

    fn terminal_input(&self, handler: TerminalInputHandler) -> Box<dyn FnOnce() + Send> {
        if self.session.runner().is_ok() {
            self.ui.terminal_input(handler)
        } else {
            Box::new(|| {})
        }
    }

    fn update(&self, update: UiUpdate) {
        if self.session.runner().is_ok() {
            self.ui.update(update);
        }
    }

    fn editor_text(&self) -> String {
        self.session
            .runner()
            .map(|_| self.ui.editor_text())
            .unwrap_or_default()
    }

    fn editor_component(&self) -> Option<RenderComponent> {
        self.session
            .runner()
            .ok()
            .and_then(|_| self.ui.editor_component())
    }

    fn theme(&self) -> Option<RenderComponent> {
        self.session.runner().ok().and_then(|_| self.ui.theme())
    }

    fn themes(&self) -> Vec<ThemeInfo> {
        self.session
            .runner()
            .map(|_| self.ui.themes())
            .unwrap_or_default()
    }

    fn get_theme(&self, name: &str) -> Option<RenderComponent> {
        self.session
            .runner()
            .ok()
            .and_then(|_| self.ui.get_theme(name))
    }

    fn set_theme(&self, theme: ThemeSelection) -> ExtensionResult<()> {
        self.session.runner()?;
        self.ui.set_theme(theme)
    }

    fn tools_expanded(&self) -> bool {
        self.session.runner().is_ok() && self.ui.tools_expanded()
    }
}

impl ExtensionToolContext {
    pub(crate) fn codemode_tools(&self) -> ExtensionResult<Vec<CallableTool>> {
        self.session.context_action(
            |ctx| ctx.get_codemode_tools.as_ref().map(|get| get()),
            Vec::new(),
        )
    }

    pub fn tools(&self) -> ExtensionResult<Vec<Arc<AgentTool>>> {
        Ok(self
            .callable_tools()?
            .into_iter()
            .map(|entry| entry.tool)
            .collect())
    }

    pub(crate) fn callable_tools(&self) -> ExtensionResult<Vec<CallableTool>> {
        self.session.context_action(
            |ctx| ctx.get_callable_tools.as_ref().map(|get| get()),
            Vec::new(),
        )
    }

    pub async fn execute_tool(
        &self,
        name: impl Into<String>,
        args: Value,
        mut options: ExecuteToolOptions,
    ) -> ExtensionResult<AgentToolCallOutcome> {
        let name = name.into();
        let core = self.session.runner()?.core_binding()?;
        if let Some(exec) = core
            .as_ref()
            .and_then(|core| core.context.execute_tool.as_ref())
        {
            if options.signal.is_none() {
                options.signal = self.signal.clone();
            }
            return Ok(exec(NestedToolRequest {
                caller_id: self.caller_id.clone(),
                name,
                args,
                options,
            })
            .await);
        }
        Ok(AgentToolCallOutcome {
            tool_call: ToolCall {
                id: format!("{}/0", self.caller_id),
                name,
                arguments: Value::Object(Default::default()),
                thought_signature: None,
                namespace: None,
                arguments_error: None,
            },
            result: AgentToolResult {
                content: Some(vec![InputContent::Text(
                    "Nested tool calls are not available in this context".into(),
                )]),
                details: Some(Value::Object(Default::default())),
                ..Default::default()
            },
            is_error: true,
            duration_ms: None,
        })
    }
}

impl ExtensionCommandContext {
    fn actions(&self) -> ExtensionResult<Arc<ExtensionCommandContextActions>> {
        Ok(self.session.runner()?.inner.state.lock().commands.clone())
    }

    pub fn get_system_prompt_options(&self) -> ExtensionResult<SystemPromptOptions> {
        let cwd = self.session.cwd()?;
        self.session.context_action(
            |ctx| ctx.get_system_prompt_options.as_ref().map(|get| get()),
            SystemPromptOptions::for_cwd(cwd),
        )
    }

    pub fn set_system_prompt_options(&self, options: SystemPromptOptions) -> ExtensionResult<()> {
        self.session.context_action(
            |ctx| {
                ctx.set_system_prompt_options
                    .as_ref()
                    .map(|set| set(options))
            },
            (),
        )
    }

    pub async fn wait_for_idle(&self) -> ExtensionResult<()> {
        if let Some(wait) = &self.actions()?.wait_for_idle {
            wait(()).await;
        }
        Ok(())
    }

    pub async fn new_session(
        &self,
        options: Option<NewSessionOptions>,
    ) -> ExtensionResult<SessionChange> {
        match &self.actions()?.new_session {
            Some(new_session) => new_session(options).await,
            None => Ok(SessionChange::default()),
        }
    }

    pub async fn fork(
        &self,
        entry_id: impl Into<String>,
        options: Option<ForkOptions>,
    ) -> ExtensionResult<SessionChange> {
        match &self.actions()?.fork {
            Some(fork) => fork((entry_id.into(), options)).await,
            None => Ok(SessionChange::default()),
        }
    }

    pub async fn navigate_tree(
        &self,
        target_id: impl Into<String>,
        options: Option<NavigateTreeOptions>,
    ) -> ExtensionResult<SessionChange> {
        match &self.actions()?.navigate_tree {
            Some(navigate) => navigate((target_id.into(), options)).await,
            None => Ok(SessionChange::default()),
        }
    }

    pub async fn switch_session(
        &self,
        session_path: impl Into<PathBuf>,
        options: Option<SwitchSessionOptions>,
    ) -> ExtensionResult<SessionChange> {
        match &self.actions()?.switch_session {
            Some(switch) => switch((session_path.into(), options)).await,
            None => Ok(SessionChange::default()),
        }
    }

    pub async fn reload(&self) -> ExtensionResult<()> {
        match &self.actions()?.reload {
            Some(reload) => reload(()).await,
            None => Ok(()),
        }
    }

    pub fn send_message(
        &self,
        message: CustomMessage,
        options: SendMessageOptions,
    ) -> ExtensionResult<()> {
        self.session.send_message(message, options)
    }

    pub fn send_user_message(
        &self,
        content: MessageContent,
        options: SendUserMessageOptions,
    ) -> ExtensionResult<()> {
        self.session.send_user_message(content, options)
    }
}

impl ExtensionAPI {
    pub(in crate::core::extensions) fn context(&self) -> ExtensionResult<ExtensionContext> {
        Ok(self.runner()?.create_context())
    }

    pub fn send_message(
        &self,
        message: CustomMessage,
        options: SendMessageOptions,
    ) -> ExtensionResult<()> {
        self.context()?.send_message(message, options)
    }

    pub fn send_user_message(
        &self,
        content: MessageContent,
        options: SendUserMessageOptions,
    ) -> ExtensionResult<()> {
        self.context()?.send_user_message(content, options)
    }

    pub fn append_entry(
        &self,
        custom_type: impl Into<String>,
        data: Option<Value>,
    ) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .append_entry
            .as_ref()
            .ok_or(UNBOUND)?((custom_type.into(), data))
    }

    pub fn append_usage(&self, record: UsageRecord) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .append_usage
            .as_ref()
            .ok_or(UNBOUND)?(record)
    }

    pub fn set_session_name(&self, name: impl Into<String>) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .set_session_name
            .as_ref()
            .ok_or(UNBOUND)?(name.into());
        Ok(())
    }

    pub fn get_session_name(&self) -> ExtensionResult<Option<String>> {
        Ok(self
            .context()?
            .core()?
            .actions
            .get_session_name
            .as_ref()
            .ok_or(UNBOUND)?())
    }

    pub fn set_label(
        &self,
        entry_id: impl Into<String>,
        label: Option<String>,
    ) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .set_label
            .as_ref()
            .ok_or(UNBOUND)?((entry_id.into(), label));
        Ok(())
    }

    pub fn get_active_tools(&self) -> ExtensionResult<Vec<String>> {
        self.context()?.core_get_active_tools()
    }

    pub fn get_all_tools(&self) -> ExtensionResult<Vec<RegisteredTool>> {
        Ok(self
            .context()?
            .core()?
            .actions
            .get_all_tools
            .as_ref()
            .ok_or(UNBOUND)?())
    }

    pub fn get_settings(&self) -> ExtensionResult<Settings> {
        self.context()?.settings()
    }

    pub fn set_active_tools(&self, names: Vec<String>) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .set_active_tools
            .as_ref()
            .ok_or(UNBOUND)?(names);
        Ok(())
    }

    pub(crate) fn tool_loadout(
        &self,
        request: ExtensionToolLoadoutRequest,
    ) -> ExtensionResult<ExtensionToolLoadout> {
        self.context()?
            .core()?
            .actions
            .tool_loadout
            .as_ref()
            .ok_or(UNBOUND)?(request)
    }

    pub fn get_commands(&self) -> ExtensionResult<Vec<SlashCommandInfo>> {
        Ok(self
            .context()?
            .core()?
            .actions
            .get_commands
            .as_ref()
            .ok_or(UNBOUND)?())
    }

    pub async fn set_model(&self, model: Arc<Model>) -> ExtensionResult<bool> {
        Ok(self
            .context()?
            .core()?
            .actions
            .set_model
            .as_ref()
            .ok_or(UNBOUND)?(model)
        .await)
    }

    pub fn get_thinking_level(&self) -> ExtensionResult<Option<ThinkingLevel>> {
        self.context()?.core()?;
        self.context()?.thinking_level()
    }

    pub fn set_thinking_level(&self, level: ThinkingLevel) -> ExtensionResult<()> {
        self.context()?
            .core()?
            .actions
            .set_thinking_level
            .as_ref()
            .ok_or(UNBOUND)?(level);
        Ok(())
    }

    pub(crate) fn has_exec_action(&self) -> bool {
        self.runner()
            .ok()
            .and_then(|runner| runner.core_binding().ok().flatten())
            .is_some_and(|core| core.actions.exec.is_some())
    }

    pub async fn exec(
        &self,
        command: impl Into<String>,
        args: Vec<String>,
        mut options: ExecOptions,
    ) -> ExtensionResult<ExecResult> {
        let context = self.context()?;
        if options.cwd.is_none() {
            options.cwd = Some(context.cwd()?);
        }
        let core = context.core()?;
        let exec = core
            .actions
            .exec
            .as_ref()
            .ok_or("Extension command execution is not bound")?;
        exec(ExecRequest {
            command: command.into(),
            args,
            options,
        })
        .await
    }
}
