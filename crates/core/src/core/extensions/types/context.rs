use std::{
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use indexmap::IndexMap;
use parking_lot::{Mutex, RwLock};
use pixy_agent::types::{AgentToolCallOutcome, AgentToolUpdateCallback, AsyncCallback};
use pixy_ai::types::{Model, ThinkingLevel, Usage};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::core::{
    agent_session::tool_loadout::{ExtensionToolLoadout, ExtensionToolLoadoutRequest},
    model_resolver::ScopedModel,
    model_runtime::ModelRuntime,
    session_manager::SharedSession,
    settings_schema::Settings,
    tools::DEFAULT_PROMPT_TOOL_NAMES,
};

use super::super::runner::RunnerInner;
use super::{
    CallableTool, CompactionResult, CustomMessage, ExtensionFuture, ExtensionResult, ForkPosition,
    MessageContent, NativeProvider, ProviderConfig, RegisteredTool, RenderComponent,
    VirtualModelDefinition,
};

pub(crate) type Getter<T> = Arc<dyn Fn() -> T + Send + Sync>;
pub(crate) type Action<T> = Arc<dyn Fn(T) + Send + Sync>;
pub type AppendEntryAction =
    Arc<dyn Fn((String, Option<Value>)) -> Result<(), String> + Send + Sync>;
pub type AppendUsageAction = Arc<dyn Fn(UsageRecord) -> ExtensionResult<()> + Send + Sync>;
pub(crate) type Shutdown = Arc<dyn Fn() + Send + Sync>;
pub type ToolLoadoutAction =
    Arc<dyn Fn(ExtensionToolLoadoutRequest) -> ExtensionResult<ExtensionToolLoadout> + Send + Sync>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtensionMode {
    Tui,
    Rpc,
    Json,
    #[default]
    Print,
}

#[derive(Clone, Debug, Default)]
pub struct DialogOptions {
    pub timeout: Option<Duration>,
    pub signal: Option<CancellationToken>,
}

#[derive(Clone)]
pub enum UiRequest {
    Select {
        title: String,
        options: Vec<String>,
        dialog: DialogOptions,
    },
    Confirm {
        title: String,
        message: String,
        dialog: DialogOptions,
    },
    Input {
        title: String,
        placeholder: Option<String>,
        dialog: DialogOptions,
    },
    Editor {
        title: String,
        prefill: Option<String>,
    },
    Custom {
        component: RenderComponent,
        options: Value,
    },
}

#[derive(Clone)]
pub enum UiResponse {
    None,
    Text(String),
    Confirmed(bool),
    Custom(RenderComponent),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationLevel {
    #[default]
    Info,
    Warning,
    Error,
}

pub trait ExtensionUIContext: Send + Sync {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            Ok(match request {
                UiRequest::Confirm { .. } => UiResponse::Confirmed(false),
                _ => UiResponse::None,
            })
        })
    }

    fn notify(&self, _message: &str, _level: Option<NotificationLevel>) {}

    fn terminal_input(&self, _handler: TerminalInputHandler) -> Box<dyn FnOnce() + Send> {
        Box::new(|| {})
    }

    fn update(&self, _update: UiUpdate) {}

    fn editor_text(&self) -> String {
        String::new()
    }

    fn editor_component(&self) -> Option<RenderComponent> {
        None
    }

    fn theme(&self) -> Option<RenderComponent> {
        None
    }

    fn themes(&self) -> Vec<ThemeInfo> {
        Vec::new()
    }

    fn get_theme(&self, _name: &str) -> Option<RenderComponent> {
        None
    }

    fn set_theme(&self, _theme: ThemeSelection) -> ExtensionResult<()> {
        Err("UI not available".into())
    }

    fn tools_expanded(&self) -> bool {
        false
    }
}

pub(crate) struct NoUi;
impl ExtensionUIContext for NoUi {}

pub type TerminalInputHandler = Arc<dyn Fn(&str) -> Option<TerminalInputResult> + Send + Sync>;

#[derive(Clone, Debug, Default)]
pub struct TerminalInputResult {
    pub consume: bool,
    pub data: Option<String>,
}

#[derive(Clone)]
pub struct ThemeInfo {
    pub name: String,
    pub path: Option<PathBuf>,
}

#[derive(Clone)]
pub enum ThemeSelection {
    Name(String),
    Theme(RenderComponent),
}

#[derive(Clone)]
pub enum UiUpdate {
    Status {
        key: String,
        text: Option<String>,
    },
    WorkingMessage(Option<String>),
    WorkingVisible(bool),
    WorkingIndicator(Option<WorkingIndicator>),
    HiddenThinkingLabel(Option<String>),
    Widget {
        key: String,
        content: Option<WidgetContent>,
        placement: Option<WidgetPlacement>,
    },
    Footer(Option<RenderComponent>),
    Header(Option<RenderComponent>),
    Title(String),
    PasteToEditor(String),
    EditorText(String),
    AddAutocompleteProvider(RenderComponent),
    EditorComponent(Option<RenderComponent>),
    ToolsExpanded(bool),
}

#[derive(Clone)]
pub struct WorkingIndicator {
    pub frames: Option<Vec<String>>,
    pub interval: Option<Duration>,
}

#[derive(Clone)]
pub enum WidgetContent {
    Lines(Vec<String>),
    Component(RenderComponent),
}

#[derive(Clone, Copy, Debug, Default)]
pub enum WidgetPlacement {
    #[default]
    AboveEditor,
    BelowEditor,
}

#[derive(Clone, Debug, Default)]
pub struct SystemPromptOptions {
    pub custom_prompt: Option<String>,
    pub force_system_prompt: Option<String>,
    pub selected_tools: Vec<String>,
    pub hidden_tools: Vec<String>,
    pub tool_snippets: IndexMap<String, String>,
    pub tool_guidelines: IndexMap<String, Vec<String>>,
    pub prompt_guidelines: Vec<String>,
    pub append_system_prompt: String,
    pub sections: IndexMap<String, String>,
    pub cwd: PathBuf,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Value>,
}

impl SystemPromptOptions {
    pub fn for_cwd(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            selected_tools: DEFAULT_PROMPT_TOOL_NAMES.map(str::to_owned).into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug)]
pub struct ContextFile {
    pub path: PathBuf,
    pub content: String,
}

pub type SystemPromptRenderer = Arc<dyn Fn(&SystemPromptOptions) -> String + Send + Sync>;

#[derive(Clone)]
pub struct PromptView {
    pub options: Arc<RwLock<SystemPromptOptions>>,
    pub(crate) render: SystemPromptRenderer,
}

impl PromptView {
    pub fn render(&self) -> String {
        let options = self.options.read();
        match &options.force_system_prompt {
            Some(prompt) => prompt.clone(),
            None => (self.render)(&options),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextUsage {
    pub tokens: Option<u64>,
    pub context_window: u64,
    pub percent: Option<f64>,
}

#[derive(Clone, Default)]
pub struct CompactOptions {
    pub custom_instructions: Option<String>,
    pub on_complete: Option<Action<CompactionResult>>,
    pub on_error: Option<Action<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageDelivery {
    Steer,
    FollowUp,
    NextTurn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SendMessageOptions {
    pub trigger_turn: Option<bool>,
    pub deliver_as: Option<MessageDelivery>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SendUserMessageOptions {
    pub deliver_as: Option<super::StreamingBehavior>,
    pub expand_prompt_templates: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommandInfo {
    pub name: String,
    pub description: Option<String>,
    pub source: String,
}

#[derive(serde::Deserialize)]
pub struct UsageRecord {
    pub kind: String,
    pub provider: String,
    pub model: String,
    pub usage: Usage,
    pub note: Option<String>,
}

#[derive(Default)]
pub struct ExtensionActions {
    pub send_message: Option<Action<(CustomMessage, SendMessageOptions)>>,
    pub send_user_message: Option<Action<(MessageContent, SendUserMessageOptions)>>,
    pub append_entry: Option<AppendEntryAction>,
    pub append_usage: Option<AppendUsageAction>,
    pub set_session_name: Option<Action<String>>,
    pub get_session_name: Option<Getter<Option<String>>>,
    pub set_label: Option<Action<(String, Option<String>)>>,
    pub get_active_tools: Option<Getter<Vec<String>>>,
    pub get_all_tools: Option<Getter<Vec<RegisteredTool>>>,
    pub get_settings: Option<Getter<Settings>>,
    pub set_active_tools: Option<Action<Vec<String>>>,
    pub refresh_tools: Option<Shutdown>,
    pub tool_loadout: Option<ToolLoadoutAction>,
    pub get_commands: Option<Getter<Vec<SlashCommandInfo>>>,
    pub set_model: Option<AsyncCallback<Arc<Model>, bool>>,
    pub get_thinking_level: Option<Getter<ThinkingLevel>>,
    pub set_thinking_level: Option<Action<ThinkingLevel>>,
    pub exec: Option<AsyncCallback<ExecRequest, ExtensionResult<ExecResult>>>,
}

#[derive(Clone, Debug, Default)]
pub struct ExecOptions {
    pub cwd: Option<PathBuf>,
    pub signal: Option<CancellationToken>,
    pub timeout: Option<Duration>,
    pub max_buffer: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ExecRequest {
    pub command: String,
    pub args: Vec<String>,
    pub options: ExecOptions,
}

#[derive(Clone, Debug)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    pub killed: bool,
    pub truncated: bool,
}

pub type RegisterProvider = Arc<dyn Fn(&str, ProviderConfig) -> ExtensionResult<()> + Send + Sync>;
pub type RegisterNativeProvider = Arc<dyn Fn(NativeProvider) -> ExtensionResult<()> + Send + Sync>;
pub type RegisterVirtualModel =
    Arc<dyn Fn(VirtualModelDefinition) -> ExtensionResult<()> + Send + Sync>;
pub type UnregisterProvider = Arc<dyn Fn(&str) -> ExtensionResult<()> + Send + Sync>;
pub type UnregisterVirtualModel = Arc<dyn Fn(&str, &str) -> ExtensionResult<()> + Send + Sync>;

#[derive(Default)]
pub struct ProviderActions {
    pub register_provider: Option<RegisterProvider>,
    pub register_native_provider: Option<RegisterNativeProvider>,
    pub unregister_provider: Option<UnregisterProvider>,
    pub register_virtual_model: Option<RegisterVirtualModel>,
    pub unregister_virtual_model: Option<UnregisterVirtualModel>,
}

#[derive(Default)]
pub struct ExtensionContextActions {
    pub get_model: Option<Getter<Option<Arc<Model>>>>,
    pub get_scoped_models: Option<Getter<Arc<[ScopedModel]>>>,
    pub is_idle: Option<Getter<bool>>,
    pub is_project_trusted: Option<Getter<bool>>,
    pub get_signal: Option<Getter<Option<CancellationToken>>>,
    pub abort: Option<Shutdown>,
    pub shutdown: Option<Shutdown>,
    pub has_pending_messages: Option<Getter<bool>>,
    pub get_context_usage: Option<Getter<Option<ContextUsage>>>,
    pub compact: Option<Action<CompactOptions>>,
    pub get_system_prompt: Option<Getter<String>>,
    pub get_system_prompt_options: Option<Getter<SystemPromptOptions>>,
    pub set_system_prompt_options: Option<Action<SystemPromptOptions>>,
    pub execute_tool: Option<AsyncCallback<NestedToolRequest, AgentToolCallOutcome>>,
    pub get_callable_tools: Option<Getter<Vec<CallableTool>>>,
    pub get_codemode_tools: Option<Getter<Vec<CallableTool>>>,
}

#[derive(Default)]
pub struct CoreBindings {
    pub actions: ExtensionActions,
    pub context: ExtensionContextActions,
    pub providers: ProviderActions,
    pub session_manager: Option<SharedSession>,
    pub model_runtime: Option<Arc<Mutex<ModelRuntime>>>,
}

#[derive(Clone)]
pub struct ExtensionContext {
    pub(in crate::core::extensions) inner: Weak<RunnerInner>,
    pub(crate) prompt: Option<PromptView>,
}

#[derive(Clone, Default)]
pub struct ExecuteToolOptions {
    pub signal: Option<CancellationToken>,
    pub on_update: Option<AgentToolUpdateCallback>,
}

pub struct NestedToolRequest {
    pub caller_id: String,
    pub name: String,
    pub args: Value,
    pub options: ExecuteToolOptions,
}

#[derive(Clone)]
pub struct ExtensionToolContext {
    pub session: ExtensionContext,
    pub(crate) caller_id: String,
    pub(crate) signal: Option<CancellationToken>,
}

#[derive(Clone)]
pub struct ExtensionCommandContext {
    pub session: ExtensionContext,
}

pub type ReplacedSessionContext = ExtensionCommandContext;
pub type WithSession = AsyncCallback<ReplacedSessionContext, ExtensionResult<()>>;
pub type SetupSession = AsyncCallback<SharedSession, ExtensionResult<()>>;

#[derive(Clone, Default)]
pub struct NewSessionOptions {
    pub parent_session: Option<PathBuf>,
    pub setup: Option<SetupSession>,
    pub with_session: Option<WithSession>,
}

#[derive(Clone, Default)]
pub struct ForkOptions {
    pub position: Option<ForkPosition>,
    pub with_session: Option<WithSession>,
}

#[derive(Clone, Debug, Default)]
pub struct NavigateTreeOptions {
    pub summarize: Option<bool>,
    pub custom_instructions: Option<String>,
    pub replace_instructions: Option<bool>,
    pub label: Option<String>,
}

#[derive(Clone, Default)]
pub struct SwitchSessionOptions {
    pub with_session: Option<WithSession>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionChange {
    pub cancelled: bool,
}

pub type SessionCommand<I> = AsyncCallback<I, ExtensionResult<SessionChange>>;

#[derive(Clone, Default)]
pub struct ExtensionCommandContextActions {
    pub wait_for_idle: Option<AsyncCallback<(), ()>>,
    pub new_session: Option<SessionCommand<Option<NewSessionOptions>>>,
    pub fork: Option<SessionCommand<(String, Option<ForkOptions>)>>,
    pub navigate_tree: Option<SessionCommand<(String, Option<NavigateTreeOptions>)>>,
    pub switch_session: Option<SessionCommand<(PathBuf, Option<SwitchSessionOptions>)>>,
    pub reload: Option<AsyncCallback<(), ExtensionResult<()>>>,
}

#[derive(Clone)]
pub struct ProjectTrustContext {
    pub cwd: PathBuf,
    pub mode: ExtensionMode,
    pub ui: Option<Arc<dyn ExtensionUIContext>>,
}

impl ProjectTrustContext {
    pub fn has_ui(&self) -> bool {
        self.ui.is_some()
    }
}
