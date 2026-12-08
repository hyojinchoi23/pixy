mod context;
mod events;

pub use context::*;
pub use events::*;

use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_agent::types::{
    AgentTool, AgentToolResult, AsyncCallback, PrepareArguments, ToolExecution, ToolExecutionMode,
};
use pixy_ai::types::{AssistantMessage, InputContent, InputModality, Model, ThinkingLevel, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::{
    messages::AgentMessage, model_registry::ProviderConfigInput, provider_composer::ModelProvider,
    session_manager::SessionEntry,
};
use crate::extensions::mcp::tools::McpRegistration;

pub struct LoopRequest {
    pub agent: pixy_agent::Agent,
    pub prompts: Option<Vec<pixy_agent::types::AgentMessage>>,
    pub emit: AsyncCallback<pixy_agent::types::AgentEvent, Result<(), pixy_ai::types::StreamError>>,
}

pub trait AgentLoopDriver: Send + Sync {
    fn run(
        &self,
        request: LoopRequest,
    ) -> BoxFuture<'static, Result<(), pixy_ai::types::StreamError>>;
}

pub type ExtensionResult<T> = Result<T, String>;
pub type ExtensionFuture<'a, T> = BoxFuture<'a, ExtensionResult<T>>;

pub trait ExtensionEvent: Send + 'static {
    const NAME: &'static str;
    type Output: Send;
    type Context: Sync;
}

pub trait SessionEvent: ExtensionEvent<Context = ExtensionContext> {
    fn stops_dispatch(_result: &Self::Output) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionError {
    pub extension_path: PathBuf,
    pub event: String,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceDiagnostic {
    pub message: String,
    pub path: PathBuf,
}

pub type KeybindingsConfig = IndexMap<String, Vec<String>>;

#[derive(Clone)]
pub struct ExtensionShortcut {
    pub shortcut: String,
    pub extension_path: PathBuf,
    pub description: Option<String>,
    pub handler: AsyncCallback<ExtensionContext, ExtensionResult<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagType {
    Boolean,
    String,
}

impl FlagType {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::String => "string",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagValue {
    Boolean(bool),
    String(String),
}

impl FlagValue {
    pub(crate) fn kind(&self) -> FlagType {
        match self {
            Self::Boolean(_) => FlagType::Boolean,
            Self::String(_) => FlagType::String,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionFlag {
    pub name: String,
    pub extension_path: PathBuf,
    pub description: Option<String>,
    pub kind: FlagType,
    pub default: Option<FlagValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutocompleteItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

pub type CommandHandler = AsyncCallback<(String, ExtensionCommandContext), ExtensionResult<()>>;
pub type ArgumentCompletions = AsyncCallback<String, Option<Vec<AutocompleteItem>>>;

#[derive(Clone)]
pub struct CommandOptions {
    pub description: Option<String>,
    pub get_argument_completions: Option<ArgumentCompletions>,
    pub handler: CommandHandler,
}

#[derive(Clone)]
pub struct RegisteredCommand {
    pub name: String,
    pub extension_path: PathBuf,
    pub options: CommandOptions,
}

#[derive(Clone)]
pub struct ResolvedCommand {
    pub command: RegisteredCommand,
    pub invocation_name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolExposure {
    #[default]
    Direct,
    ModelOnly,
    Codemode,
    Deferred,
    Hidden,
}

#[derive(Clone, Debug, Default)]
pub struct ToolAnnotations {
    pub read_only_hint: Option<bool>,
    pub destructive_hint: Option<bool>,
    pub idempotent_hint: Option<bool>,
    pub open_world_hint: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct ToolNamespace {
    pub name: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub instructions: Option<String>,
}

pub type ExtensionToolExecute =
    AsyncCallback<(ToolExecution, ExtensionToolContext), ExtensionResult<AgentToolResult>>;
pub type PrepareLoadout = Arc<dyn Fn(&ToolLoadout) -> Option<ToolLoadoutChanges> + Send + Sync>;
pub type DescribeLoadout = Arc<dyn Fn(&ToolLoadout) -> String + Send + Sync>;
pub type ReachesTools = Arc<dyn Fn(&Map<String, Value>) -> ToolReach + Send + Sync>;

pub enum ToolReach {
    All,
    Names(Vec<String>),
}

#[derive(Clone, Default)]
pub struct ToolLoadout {
    pub declared: Vec<Arc<ToolDefinition>>,
    pub callable: Vec<Arc<ToolDefinition>>,
    pub registered: Vec<Arc<ToolDefinition>>,
    pub codemode: crate::core::agent_session::tool_loadout::CodemodeLoadout,
}

#[derive(Clone, Debug, Default)]
pub struct ToolLoadoutChanges {
    pub descriptions: IndexMap<String, String>,
    pub hidden_declarations: Vec<String>,
}

#[derive(Clone, Default)]
pub struct ToolOptions {
    pub prompt_snippet: Option<String>,
    pub prompt_guidelines: Vec<String>,
    pub output_schema: Option<Value>,
    pub exposure: ToolExposure,
    pub inline_in_direct_codemode: bool,
    pub namespace: Option<ToolNamespace>,
    pub annotations: Option<ToolAnnotations>,
    pub default_active: Option<bool>,
    pub requires_ui: bool,
    pub execution_mode: Option<ToolExecutionMode>,
    pub prepare_arguments: Option<PrepareArguments>,
    pub reaches_tools: Option<ReachesTools>,
    pub prepare_loadout: Option<PrepareLoadout>,
    pub describe_loadout: Option<DescribeLoadout>,
    pub renderers: ToolRenderers,
}

#[derive(Clone)]
pub struct ToolDefinition {
    pub declaration: Arc<Tool>,
    pub label: String,
    mcp_identity: Option<McpToolIdentity>,
    pub execute: ExtensionToolExecute,
    pub options: ToolOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpToolIdentity {
    Tool { server: String, tool: String },
    Resource { server_argument: &'static str },
}

#[derive(Clone)]
pub struct CallableTool {
    pub tool: Arc<AgentTool>,
    pub mcp_identity: Option<McpToolIdentity>,
}

impl ToolDefinition {
    pub fn new(declaration: Tool, label: impl Into<String>, execute: ExtensionToolExecute) -> Self {
        Self {
            declaration: Arc::new(declaration),
            label: label.into(),
            mcp_identity: None,
            execute,
            options: ToolOptions::default(),
        }
    }

    pub(crate) fn new_mcp(
        declaration: Tool,
        label: impl Into<String>,
        execute: ExtensionToolExecute,
        registration: McpRegistration,
    ) -> Self {
        Self {
            mcp_identity: Some(registration.into_identity()),
            ..Self::new(declaration, label, execute)
        }
    }

    pub fn mcp_identity(&self) -> Option<&McpToolIdentity> {
        self.mcp_identity.as_ref()
    }

    pub(crate) fn into_ordinary_tool(mut self) -> Self {
        self.mcp_identity = None;
        self
    }

    pub fn name(&self) -> &str {
        &self.declaration.name
    }
}

#[derive(Clone)]
pub struct RegisteredTool {
    pub definition: Arc<ToolDefinition>,
    pub extension_path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MarkdownMessageType {
    User,
    Assistant,
    AssistantThinking,
    Custom,
    Summary,
    Changelog,
}

#[derive(Clone, Debug)]
pub struct MarkdownTransformContext {
    pub message_type: MarkdownMessageType,
    pub is_streaming: bool,
    pub available_width: usize,
    pub message_id: Option<String>,
    pub timestamp: Option<String>,
}

pub type MarkdownTransformer = Arc<dyn Fn(&str, &MarkdownTransformContext) -> String + Send + Sync>;
pub type RenderComponent = Arc<dyn std::any::Any + Send + Sync>;
pub type MessageRenderer =
    Arc<dyn Fn(&AgentMessage, &RenderOptions) -> Option<RenderComponent> + Send + Sync>;
pub type EntryRenderer =
    Arc<dyn Fn(&SessionEntry, &RenderOptions) -> Option<RenderComponent> + Send + Sync>;
pub type ToolCallRenderer =
    Arc<dyn Fn(&Value, &ToolRenderContext) -> RenderComponent + Send + Sync>;
pub type ToolResultRenderer =
    Arc<dyn Fn(&AgentToolResult, &ToolRenderContext) -> RenderComponent + Send + Sync>;
pub type ToolRendererResolver =
    Arc<dyn Fn(&str, &dyn Fn() -> Option<ToolRenderers>) -> Option<ToolRenderers> + Send + Sync>;

#[derive(Clone, Default)]
pub struct RenderOptions {
    pub expanded: bool,
    pub output_pad: usize,
    pub keybindings: Arc<KeybindingsConfig>,
    pub theme: Option<RenderComponent>,
}

#[derive(Clone, Default)]
pub struct ToolRenderContext {
    pub options: RenderOptions,
    pub args: Option<Value>,
    pub state: Option<RenderComponent>,
    pub tool_call_id: String,
    pub invalidate: Option<Arc<dyn Fn() + Send + Sync>>,
    pub last_component: Option<RenderComponent>,
    pub cwd: PathBuf,
    pub execution_started: bool,
    pub args_complete: bool,
    pub is_partial: bool,
    pub show_images: bool,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderShell {
    Default,
    SelfFraming,
}

#[derive(Clone, Default)]
pub struct ToolRenderers {
    pub render_shell: Option<RenderShell>,
    pub render_call: Option<ToolCallRenderer>,
    pub render_result: Option<ToolResultRenderer>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Blocks(Vec<InputContent>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomMessage {
    pub custom_type: String,
    pub content: MessageContent,
    pub display: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

pub type ProviderConfig = ProviderConfigInput;

pub type NativeProvider = ModelProvider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelRouteReason {
    User,
    Continuation,
    Retry,
    Direct,
}

#[derive(Clone)]
pub struct ModelSelection {
    pub model: Arc<Model>,
    pub thinking_level: Option<ThinkingLevel>,
}

#[derive(Clone)]
pub struct ModelRouteRequest {
    pub model: Arc<Model>,
    pub thinking_level: ThinkingLevel,
    pub reason: ModelRouteReason,
    pub previous: Option<ModelSelection>,
    pub failed: Option<(ModelSelection, Arc<AssistantMessage>)>,
    pub state: Option<Value>,
    pub messages: Vec<AgentMessage>,
    pub signal: Option<tokio_util::sync::CancellationToken>,
}

#[derive(Clone)]
pub struct ModelRoute {
    pub selection: ModelSelection,
    pub state: Option<Value>,
}

#[derive(Clone)]
pub struct VirtualModelDefinition {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub input: Option<Vec<InputModality>>,
    pub thinking_levels: Option<Vec<ThinkingLevel>>,
    pub context_window: Option<i64>,
    pub max_tokens: Option<i64>,
    pub route: AsyncCallback<(ModelRouteRequest, ExtensionContext), ExtensionResult<ModelRoute>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredMcpServer {
    pub name: String,
    pub config: Map<String, Value>,
    pub extension_path: PathBuf,
}
