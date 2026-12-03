use std::{path::PathBuf, sync::Arc};

use pixy_agent::types::{AgentToolResult, AsyncCallback, BeforeToolCallResult};
use pixy_ai::types::{
    AssistantMessageEvent, ImageContent, Message, Model, ProviderHeaders, ThinkingLevel,
    ToolResultMessage, Usage,
};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::core::{
    messages::AgentMessage,
    session_manager::{ProjectedSessionEntry, SessionEntry},
};

use super::{
    CustomMessage, ExtensionContext, ExtensionEvent, ExtensionResult, ProjectTrustContext,
    PromptView, RegisteredMcpServer, SessionEvent, SystemPromptOptions,
};

macro_rules! event {
    ($event:ident, $name:literal, $output:ty) => {
        impl ExtensionEvent for $event {
            const NAME: &'static str = $name;
            type Output = $output;
            type Context = ExtensionContext;
        }
    };
    (notification $event:ident, $name:literal) => {
        event!($event, $name, ());
        impl SessionEvent for $event {}
    };
    (cancellable $event:ident, $name:literal, $output:ty) => {
        event!($event, $name, $output);
        impl SessionEvent for $event {
            fn stops_dispatch(result: &Self::Output) -> bool {
                result.cancel == Some(true)
            }
        }
    };
}

#[derive(Clone, Debug)]
pub struct ProjectTrustEvent {
    pub cwd: PathBuf,
}
impl ExtensionEvent for ProjectTrustEvent {
    const NAME: &'static str = "project_trust";
    type Output = ProjectTrustEventResult;
    type Context = ProjectTrustContext;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectTrustDecision {
    Yes,
    No,
    Undecided,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectTrustEventResult {
    pub trusted: ProjectTrustDecision,
    pub remember: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryReason {
    Startup,
    Reload,
}

pub struct ResourcesDiscoverEvent {
    pub cwd: PathBuf,
    pub reason: DiscoveryReason,
}
event!(
    ResourcesDiscoverEvent,
    "resources_discover",
    ResourcesDiscoverResult
);

#[derive(Default)]
pub struct ResourcesDiscoverResult {
    pub skill_paths: Vec<PathBuf>,
    pub prompt_paths: Vec<PathBuf>,
    pub theme_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionResourcePath {
    pub path: PathBuf,
    pub extension_path: PathBuf,
}

#[derive(Default)]
pub struct DiscoveredResources {
    pub skill_paths: Vec<ExtensionResourcePath>,
    pub prompt_paths: Vec<ExtensionResourcePath>,
    pub theme_paths: Vec<ExtensionResourcePath>,
}

pub struct McpServersChangeEvent {
    pub servers: Vec<RegisteredMcpServer>,
}
event!(notification McpServersChangeEvent, "mcp_servers_change");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStartReason {
    Startup,
    Reload,
    New,
    Resume,
    Fork,
}

pub struct SessionStartEvent {
    pub reason: SessionStartReason,
    pub previous_session_file: Option<PathBuf>,
}
event!(notification SessionStartEvent, "session_start");

pub struct SessionInfoChangedEvent {
    pub name: Option<String>,
}
event!(notification SessionInfoChangedEvent, "session_info_changed");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSwitchReason {
    New,
    Resume,
}

pub struct SessionBeforeSwitchEvent {
    pub reason: SessionSwitchReason,
    pub target_session_file: Option<PathBuf>,
}
event!(cancellable SessionBeforeSwitchEvent, "session_before_switch", SessionBeforeSwitchResult);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionBeforeSwitchResult {
    pub cancel: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForkPosition {
    Before,
    At,
}

pub struct SessionBeforeForkEvent {
    pub entry_id: String,
    pub position: ForkPosition,
}
event!(cancellable SessionBeforeForkEvent, "session_before_fork", SessionBeforeForkResult);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionBeforeForkResult {
    pub cancel: Option<bool>,
    pub skip_conversation_restore: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionReason {
    Manual,
    Threshold,
    Overflow,
}

pub struct SessionBeforeCompactEvent {
    pub preparation: Value,
    pub branch_entries: Vec<SessionEntry>,
    pub custom_instructions: Option<String>,
    pub reason: CompactionReason,
    pub will_retry: bool,
    pub signal: CancellationToken,
}
event!(cancellable SessionBeforeCompactEvent, "session_before_compact", SessionBeforeCompactResult);

#[derive(Clone, Debug, Default)]
pub struct SessionBeforeCompactResult {
    pub cancel: Option<bool>,
    pub compaction: Option<CompactionResult>,
}

#[derive(Clone, Debug)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: Option<String>,
    pub tokens_before: u64,
    pub details: Option<Value>,
    pub usage: Option<Usage>,
}

pub struct SessionCompactEvent {
    pub compaction_entry: SessionEntry,
    pub from_extension: bool,
    pub reason: CompactionReason,
    pub will_retry: bool,
}
event!(notification SessionCompactEvent, "session_compact");

pub struct SessionCompactFailedEvent {
    pub reason: CompactionReason,
    pub error_message: Option<String>,
    pub aborted: bool,
    pub will_retry: bool,
    pub from_extension: bool,
}
event!(notification SessionCompactFailedEvent, "session_compact_failed");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionShutdownReason {
    Quit,
    Reload,
    New,
    Resume,
    Fork,
}

pub struct SessionShutdownEvent {
    pub reason: SessionShutdownReason,
    pub target_session_file: Option<PathBuf>,
}
event!(notification SessionShutdownEvent, "session_shutdown");

pub struct TreePreparation {
    pub target_id: String,
    pub old_leaf_id: Option<String>,
    pub common_ancestor_id: Option<String>,
    pub entries_to_summarize: Vec<SessionEntry>,
    pub user_wants_summary: bool,
    pub custom_instructions: Option<String>,
    pub replace_instructions: Option<bool>,
    pub label: Option<String>,
}

pub struct SessionBeforeTreeEvent {
    pub preparation: TreePreparation,
    pub signal: CancellationToken,
}
event!(cancellable SessionBeforeTreeEvent, "session_before_tree", SessionBeforeTreeResult);

#[derive(Clone, Debug, Default)]
pub struct SessionBeforeTreeResult {
    pub cancel: Option<bool>,
    pub summary: Option<TreeSummary>,
    pub custom_instructions: Option<String>,
    pub replace_instructions: Option<bool>,
    pub label: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TreeSummary {
    pub summary: String,
    pub details: Option<Value>,
    pub usage: Option<Usage>,
}

pub struct SessionTreeEvent {
    pub new_leaf_id: Option<String>,
    pub old_leaf_id: Option<String>,
    pub summary_entry: Option<SessionEntry>,
    pub from_extension: Option<bool>,
}
event!(notification SessionTreeEvent, "session_tree");

pub struct ContextEvent {
    pub messages: Vec<AgentMessage>,
}
event!(ContextEvent, "context", ContextEventResult);

pub struct ContextWithSystemEvent {
    pub messages: Vec<AgentMessage>,
}
event!(
    ContextWithSystemEvent,
    "context_with_system",
    ContextEventResult
);

#[derive(Default)]
pub struct ContextEventResult {
    pub messages: Option<Vec<AgentMessage>>,
}

pub struct BeforeProviderRequestEvent {
    pub payload: Value,
}
event!(BeforeProviderRequestEvent, "before_provider_request", Value);

pub struct BeforeProviderHeadersEvent {
    pub headers: ProviderHeaders,
}
event!(BeforeProviderHeadersEvent, "before_provider_headers", ());

pub struct AfterProviderResponseEvent {
    pub status: u16,
    pub headers: indexmap::IndexMap<String, String>,
}
event!(notification AfterProviderResponseEvent, "after_provider_response");

pub struct ProviderStreamEvent {
    pub provider: String,
    pub api: String,
    pub model: String,
    pub data: Value,
}
event!(notification ProviderStreamEvent, "provider_stream_event");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheWarmingAction {
    Warm,
    Stop,
}

#[derive(Clone, Copy, Debug)]
pub struct CacheWarmingDecisionEvent {
    pub warm_cost: f64,
    pub miss_cost: f64,
    pub continuation_probability: f64,
    pub action: CacheWarmingAction,
}
event!(
    CacheWarmingDecisionEvent,
    "cache_warming_decision",
    CacheWarmingDecisionEventResult
);

#[derive(Default)]
pub struct CacheWarmingDecisionEventResult {
    pub action: Option<CacheWarmingAction>,
}

#[derive(Clone)]
pub enum BeforeAgentStartTrigger {
    User {
        prompt: String,
        images: Option<Vec<ImageContent>>,
    },
    Custom {
        message: AgentMessage,
    },
}

pub struct BeforeAgentStartEvent {
    pub trigger: BeforeAgentStartTrigger,
    pub prompt: PromptView,
}
event!(
    BeforeAgentStartEvent,
    "before_agent_start",
    BeforeAgentStartEventResult
);

#[derive(Default)]
pub struct BeforeAgentStartEventResult {
    pub message: Option<CustomMessage>,
    pub system_prompt: Option<String>,
}

pub struct BeforeAgentStartCombinedResult {
    pub messages: Vec<CustomMessage>,
    pub system_prompt_options: SystemPromptOptions,
}

pub struct AgentStartEvent;
event!(notification AgentStartEvent, "agent_start");

pub struct AgentEndEvent {
    pub messages: Vec<AgentMessage>,
}
event!(notification AgentEndEvent, "agent_end");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentActivityOutcome {
    Completed,
    Aborted,
    Error,
}

#[derive(Clone, Debug)]
pub enum SessionBoundaryDraft {
    Custom {
        custom_type: String,
        data: Option<Value>,
    },
    CustomMessage(CustomMessage),
    ContextEdit {
        target_id: String,
        replacement: Value,
    },
    Compaction {
        summary: String,
        first_kept_entry_id: Option<String>,
        details: Option<Value>,
        usage: Option<Usage>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct BoundaryContextPreview {
    pub context_entries: Vec<ProjectedSessionEntry>,
    pub context_messages: Vec<AgentMessage>,
    pub llm_messages: Vec<Message>,
    pub pending_messages: Vec<AgentMessage>,
    pub can_continue: bool,
}

#[derive(Default)]
pub struct BoundaryResult {
    pub entries: Option<Vec<SessionBoundaryDraft>>,
    pub should_continue: Option<bool>,
}

#[derive(Clone, Debug, Default)]
pub struct BoundaryProposal {
    pub entries: Vec<SessionBoundaryDraft>,
    pub should_continue: bool,
    pub context: BoundaryContextPreview,
}

pub struct BoundaryDispatchResult {
    pub proposal: BoundaryProposal,
    pub valid: bool,
}

pub trait BoundaryEvent:
    ExtensionEvent<Output = BoundaryResult, Context = ExtensionContext> + Clone
{
    fn proposal_mut(&mut self) -> &mut BoundaryProposal;
}

#[derive(Clone)]
pub struct AgentBeforeSettleEvent {
    pub proposal: BoundaryProposal,
    pub outcome: AgentActivityOutcome,
}
event!(
    AgentBeforeSettleEvent,
    "agent_before_settle",
    BoundaryResult
);
impl BoundaryEvent for AgentBeforeSettleEvent {
    fn proposal_mut(&mut self) -> &mut BoundaryProposal {
        &mut self.proposal
    }
}

pub struct AgentSettledEvent {
    pub aborted: bool,
}
event!(notification AgentSettledEvent, "agent_settled");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiPromptKind {
    Select,
    Confirm,
    Input,
    Editor,
    Custom,
}

#[derive(Clone, Debug)]
pub struct UiPrompt {
    pub kind: UiPromptKind,
    pub title: Option<String>,
}

pub struct UiPromptStartEvent(pub UiPrompt);
event!(notification UiPromptStartEvent, "ui_prompt_start");

pub struct UiPromptEndEvent(pub UiPrompt);
event!(notification UiPromptEndEvent, "ui_prompt_end");

pub struct TurnStartEvent {
    pub turn_index: usize,
    pub timestamp: i64,
}
event!(notification TurnStartEvent, "turn_start");

#[derive(Clone)]
pub struct TurnEndEvent {
    pub turn_index: usize,
    pub message: AgentMessage,
    pub tool_results: Vec<Arc<ToolResultMessage>>,
    pub message_entry_id: String,
    pub tool_result_entry_ids: Vec<String>,
    pub proposal: BoundaryProposal,
    pub outcome: AgentActivityOutcome,
}
event!(TurnEndEvent, "turn_end", BoundaryResult);
impl BoundaryEvent for TurnEndEvent {
    fn proposal_mut(&mut self) -> &mut BoundaryProposal {
        &mut self.proposal
    }
}

pub struct MessageStartEvent {
    pub message: AgentMessage,
}
event!(notification MessageStartEvent, "message_start");

pub struct MessageUpdateEvent {
    pub message: AgentMessage,
    pub assistant_message_event: AssistantMessageEvent,
}
event!(notification MessageUpdateEvent, "message_update");

pub struct MessageEndEvent {
    pub message: AgentMessage,
}
event!(MessageEndEvent, "message_end", MessageEndEventResult);

#[derive(Default)]
pub struct MessageEndEventResult {
    pub message: Option<AgentMessage>,
}

#[derive(Clone, Debug)]
pub struct ToolInvocation {
    pub tool_call_id: String,
    pub tool_name: String,
    pub parent_tool_call_id: Option<String>,
}

pub struct ToolExecutionStartEvent {
    pub call: ToolInvocation,
    pub args: Value,
}
event!(notification ToolExecutionStartEvent, "tool_execution_start");

pub struct ToolExecutionUpdateEvent {
    pub call: ToolInvocation,
    pub args: Value,
    pub partial_result: AgentToolResult,
}
event!(notification ToolExecutionUpdateEvent, "tool_execution_update");

pub struct ToolExecutionEndEvent {
    pub call: ToolInvocation,
    pub result: AgentToolResult,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
}
event!(notification ToolExecutionEndEvent, "tool_execution_end");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSelectSource {
    Set,
    Cycle,
    Restore,
}

pub struct ModelSelectEvent {
    pub model: Arc<Model>,
    pub previous_model: Option<Arc<Model>>,
    pub source: ModelSelectSource,
}
event!(notification ModelSelectEvent, "model_select");

pub struct ThinkingLevelSelectEvent {
    pub level: ThinkingLevel,
    pub previous_level: ThinkingLevel,
}
event!(notification ThinkingLevelSelectEvent, "thinking_level_select");

#[derive(Clone, Debug)]
pub struct UserBashEvent {
    pub command: String,
    pub exclude_from_context: bool,
    pub cwd: PathBuf,
}
event!(UserBashEvent, "user_bash", UserBashEventResult);

pub type BashOutputHandler = Arc<dyn Fn(&[u8]) + Send + Sync>;

#[derive(Clone)]
pub struct BashRequest {
    pub command: String,
    pub cwd: PathBuf,
    pub signal: Option<CancellationToken>,
    pub on_data: BashOutputHandler,
}

#[derive(Clone)]
pub struct BashOperations {
    pub exec: AsyncCallback<BashRequest, ExtensionResult<Option<i32>>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BashResult {
    pub output: String,
    pub exit_code: Option<f64>,
    pub cancelled: bool,
    pub truncated: bool,
    pub full_output_path: Option<PathBuf>,
    pub full_output_error: Option<String>,
}

#[derive(Clone)]
pub enum UserBashEventResult {
    Operations(BashOperations),
    Result(BashResult),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamingBehavior {
    Steer,
    FollowUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputSource {
    Interactive,
    Rpc,
    Extension,
}

#[derive(Clone, Debug)]
pub struct InputEvent {
    pub text: String,
    pub images: Option<Arc<Vec<ImageContent>>>,
    pub source: InputSource,
    pub streaming_behavior: Option<StreamingBehavior>,
}
event!(InputEvent, "input", InputEventResult);

#[derive(Clone, Debug)]
pub enum InputEventResult {
    Continue,
    Transform {
        text: String,
        images: Option<Arc<Vec<ImageContent>>>,
    },
    Handled,
}

pub struct ToolCallEvent {
    pub call: ToolInvocation,
    pub input: Map<String, Value>,
}
event!(ToolCallEvent, "tool_call", BeforeToolCallResult);

pub struct ToolResultEvent {
    pub call: ToolInvocation,
    pub input: Map<String, Value>,
    pub result: AgentToolResult,
}
event!(ToolResultEvent, "tool_result", ToolResultEventResult);

#[derive(Clone, Debug, Default)]
pub struct ToolResultEventResult {
    pub content: Option<Vec<pixy_ai::types::InputContent>>,
    pub details: Option<Value>,
    pub structured_content: Option<Value>,
    pub is_error: Option<bool>,
    pub usage: Option<Usage>,
}
