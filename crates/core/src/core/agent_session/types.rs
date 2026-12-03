use std::{path::PathBuf, sync::Arc};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use parking_lot::Mutex;
use pixy_agent::{
    Agent,
    types::{AgentMessage, AgentToolResult, ThinkingLevel},
};
use pixy_ai::types::{AssistantMessageEvent, ImageContent, Message, StreamError};
use serde_json::Value;

pub use crate::core::extensions::{AgentLoopDriver, LoopRequest};
use crate::core::{
    compaction::CompactionResult,
    extensions::{
        ContextUsage, ExtensionCommandContextActions, ExtensionError, ExtensionMode,
        ExtensionUIContext, InputSource, SessionStartEvent, StreamingBehavior, ToolDefinition,
    },
    model_resolver::ScopedModel,
    model_runtime::ModelRuntime,
    resource_loader::ResourceLoader,
    session_environment::SessionEnvironment,
    session_manager::{SessionEntry, SharedSession},
    settings_manager::SettingsManager,
    system_prompt::PromptDocsPaths,
};

pub type ExtensionErrorHandler = Arc<dyn Fn(&ExtensionError) + Send + Sync>;

pub type AgentSessionEventListener = Arc<dyn Fn(&AgentSessionEvent) + Send + Sync>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactionEventReason {
    Manual,
    Threshold,
    Overflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummarizationSource {
    BranchSummary,
    Compaction(CompactionEventReason),
}

#[derive(Clone, Debug)]
pub enum AgentSessionEvent {
    AgentStart,
    AgentEnd {
        messages: Vec<AgentMessage>,
        will_retry: bool,
    },
    TurnStart,
    TurnEnd {
        message: AgentMessage,
        tool_results: Vec<Message>,
    },
    MessageStart {
        message: AgentMessage,
    },
    MessageUpdate {
        message: AgentMessage,
        assistant_message_event: AssistantMessageEvent,
    },
    MessageEnd {
        message: AgentMessage,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        parent_tool_call_id: Option<String>,
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        partial_result: AgentToolResult,
        parent_tool_call_id: Option<String>,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        result: AgentToolResult,
        is_error: bool,
        duration_ms: Option<u64>,
        parent_tool_call_id: Option<String>,
    },
    AgentSettled {
        aborted: bool,
    },
    QueueUpdate {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    CompactionStart {
        reason: CompactionEventReason,
    },
    CompactionEnd {
        reason: CompactionEventReason,
        result: Option<CompactionResult>,
        aborted: bool,
        will_retry: bool,
        error_message: Option<String>,
    },
    EntryAppended {
        entry: SessionEntry,
    },
    SessionInfoChanged {
        name: Option<String>,
    },
    ThinkingLevelChanged {
        level: ThinkingLevel,
    },
    AutoRetryStart {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error_message: String,
    },
    AutoRetryEnd {
        success: bool,
        attempt: u32,
        final_error: Option<String>,
    },
    SummarizationRetryScheduled {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error_message: String,
    },
    SummarizationRetryAttemptStart {
        source: SummarizationSource,
    },
    SummarizationRetryFinished,
    BashExecutionUpdate {
        id: Option<String>,
        delta: String,
    },
}

pub struct AgentSessionConfig {
    pub agent: Agent,
    pub session_manager: SharedSession,
    pub settings_manager: Arc<Mutex<SettingsManager>>,
    pub environment: SessionEnvironment,
    pub cwd: PathBuf,
    pub scoped_models: Vec<ScopedModel>,
    pub resource_loader: Box<dyn ResourceLoader + Send>,
    pub custom_tools: Vec<ToolDefinition>,
    pub model_runtime: Arc<Mutex<ModelRuntime>>,
    pub initial_active_tool_names: Option<Vec<String>>,
    pub uses_default_tools: bool,
    pub default_tool_modifiers: Vec<String>,
    pub allowed_tool_names: Option<Vec<String>>,
    pub excluded_tool_names: Option<Vec<String>>,
    pub base_tools_override: Option<IndexMap<String, ToolDefinition>>,
    pub detached_children: Option<Arc<crate::utils::shell::DetachedChildTracker>>,
    pub docs: PromptDocsPaths,
    pub session_start_event: Option<SessionStartEvent>,
    pub agent_loop: Option<Arc<dyn AgentLoopDriver>>,
    pub runner_ref: Option<crate::core::sdk::ExtensionRunnerRef>,
    pub custom_stream: bool,
    pub cache_warmer: Option<crate::core::cache_warmer::CacheWarmer>,
}

impl AgentSessionConfig {
    pub fn new(
        agent: Agent,
        session_manager: SharedSession,
        settings_manager: Arc<Mutex<SettingsManager>>,
        environment: SessionEnvironment,
        model_runtime: Arc<Mutex<ModelRuntime>>,
        resource_loader: Box<dyn ResourceLoader + Send>,
    ) -> Self {
        Self {
            agent,
            session_manager,
            settings_manager,
            cwd: environment.cwd().to_owned(),
            environment,
            scoped_models: Vec::new(),
            resource_loader,
            custom_tools: Vec::new(),
            model_runtime,
            initial_active_tool_names: None,
            uses_default_tools: false,
            default_tool_modifiers: Vec::new(),
            allowed_tool_names: None,
            excluded_tool_names: None,
            base_tools_override: None,
            detached_children: None,
            docs: PromptDocsPaths::default(),
            session_start_event: None,
            agent_loop: None,
            runner_ref: None,
            custom_stream: false,
            cache_warmer: None,
        }
    }
}

#[derive(Default)]
pub struct ExtensionBindings {
    pub ui_context: Option<Arc<dyn ExtensionUIContext>>,
    pub mode: Option<ExtensionMode>,
    pub command_context_actions: Option<ExtensionCommandContextActions>,
    pub abort_handler: Option<Arc<dyn Fn() + Send + Sync>>,
    pub shutdown_handler: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_error: Option<ExtensionErrorHandler>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuedInputDisposition {
    Handled,
    Queued,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptDisposition {
    Handled,
    Queued,
    Started,
}

#[derive(Clone, Default)]
pub struct PromptOptions {
    pub expand_prompt_templates: Option<bool>,
    pub images: Option<Vec<ImageContent>>,
    pub streaming_behavior: Option<StreamingBehavior>,
    pub source: Option<InputSource>,
    pub preflight_result: Option<Arc<dyn Fn(PromptDisposition) + Send + Sync>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSkillBlock {
    pub name: String,
    pub location: String,
    pub content: String,
    pub user_message: Option<String>,
}

pub fn parse_skill_block(text: &str) -> Option<ParsedSkillBlock> {
    let rest = text.strip_prefix("<skill name=\"")?;
    let (name, rest) = rest.split_once('"')?;
    if name.is_empty() || name.contains('"') {
        return None;
    }
    let rest = rest.strip_prefix(" location=\"")?;
    let (location, rest) = rest.split_once('"')?;
    if location.is_empty() {
        return None;
    }
    let rest = rest.strip_prefix(">\n")?;
    let (content, tail) = match rest.split_once("\n</skill>\n\n") {
        Some((content, user)) if !user.is_empty() => (content, Some(user)),
        _ => (rest.strip_suffix("\n</skill>")?, None),
    };
    Some(ParsedSkillBlock {
        name: name.to_owned(),
        location: location.to_owned(),
        content: content.to_owned(),
        user_message: tail
            .map(|user| user.trim().to_owned())
            .filter(|user| !user.is_empty()),
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionTokens {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub total: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionStats {
    pub session_file: Option<PathBuf>,
    pub session_id: String,
    pub user_messages: usize,
    pub assistant_messages: usize,
    pub tool_calls: usize,
    pub tool_results: usize,
    pub total_messages: usize,
    pub tokens: SessionTokens,
    pub cost: f64,
    pub context_usage: Option<ContextUsage>,
}

pub struct DefaultAgentLoop;

impl AgentLoopDriver for DefaultAgentLoop {
    fn run(&self, request: LoopRequest) -> BoxFuture<'static, Result<(), StreamError>> {
        Box::pin(async move {
            match request.prompts {
                Some(prompts) => request.agent.prompt(prompts).await,
                None => request.agent.r#continue().await,
            }
        })
    }
}

pub fn thinking_level_name(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "off",
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}

pub fn parse_thinking_level(name: &str) -> Option<ThinkingLevel> {
    Some(match name {
        "off" => ThinkingLevel::Off,
        "minimal" => ThinkingLevel::Minimal,
        "low" => ThinkingLevel::Low,
        "medium" => ThinkingLevel::Medium,
        "high" => ThinkingLevel::High,
        "xhigh" => ThinkingLevel::Xhigh,
        "max" => ThinkingLevel::Max,
        _ => return None,
    })
}
