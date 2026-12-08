use std::{collections::HashSet, sync::Arc};

use futures::future::BoxFuture;
use pixy_ai::types::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, InputContent, Message,
    Model, SharedAssistantMessage, SimpleStreamOptions, StreamError, Tool, ToolResultMessage,
    TranscriptContext, Usage,
};
pub use pixy_ai::types::{ThinkingLevel, ToolCall as AgentToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub use tokio_util::sync::CancellationToken;

use crate::stream_fn::DefaultStreamFn;

pub type StreamFn = Arc<
    dyn Fn(
            Arc<Model>,
            TranscriptContext,
            SimpleStreamOptions,
        ) -> BoxFuture<'static, Result<AssistantMessageEventStream, StreamError>>
        + Send
        + Sync,
>;

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum AgentMessage {
    Llm(Message),
    Partial(SharedAssistantMessage),
    Custom(Arc<Value>),
}

impl AgentMessage {
    pub fn as_llm(&self) -> Option<&Message> {
        match self {
            Self::Llm(message) => Some(message),
            _ => None,
        }
    }

    pub fn is_assistant(&self) -> bool {
        matches!(self, Self::Llm(Message::Assistant(_)) | Self::Partial(_))
    }

    pub fn is_system(&self) -> bool {
        matches!(self, Self::Llm(Message::System(_)))
    }

    pub fn is_same_message(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Llm(Message::System(a)), Self::Llm(Message::System(b))) => Arc::ptr_eq(a, b),
            (Self::Llm(Message::User(a)), Self::Llm(Message::User(b)))
            | (Self::Llm(Message::Developer(a)), Self::Llm(Message::Developer(b))) => {
                Arc::ptr_eq(a, b)
            }
            (Self::Llm(Message::Assistant(a)), Self::Llm(Message::Assistant(b))) => {
                Arc::ptr_eq(a, b)
            }
            (Self::Llm(Message::ToolResult(a)), Self::Llm(Message::ToolResult(b))) => {
                Arc::ptr_eq(a, b)
            }
            (Self::Custom(a), Self::Custom(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl From<Message> for AgentMessage {
    fn from(message: Message) -> Self {
        Self::Llm(message)
    }
}

impl<'de> Deserialize<'de> for AgentMessage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value.get("role").and_then(Value::as_str) {
            Some("system" | "user" | "developer" | "assistant" | "toolResult") => {
                serde_json::from_value(value)
                    .map(Self::Llm)
                    .map_err(serde::de::Error::custom)
            }
            Some(_) => Ok(Self::Custom(Arc::new(value))),
            None => Err(serde::de::Error::missing_field("role")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueMode {
    All,
    #[default]
    OneAtATime,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolExecutionMode {
    Sequential,
    #[default]
    Parallel,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolReplay {
    Never,
    Safe,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<InputContent>>,
    #[serde(
        default,
        deserialize_with = "present_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub details: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminate: Option<bool>,
}

fn present_json<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BeforeToolCallResult {
    pub block: bool,
    pub reason: Option<String>,
    pub terminate: Option<bool>,
}

pub type AfterToolCallResult = AgentToolResult;
pub type AgentToolUpdateCallback = Arc<dyn Fn(AgentToolResult) + Send + Sync>;
pub type AsyncCallback<I, O> = Arc<dyn Fn(I) -> BoxFuture<'static, O> + Send + Sync>;
pub type ToolExecute = AsyncCallback<ToolExecution, Result<AgentToolResult, StreamError>>;
pub type PrepareArguments = Arc<dyn Fn(Value) -> Result<Value, StreamError> + Send + Sync>;

pub struct ToolExecution {
    pub tool_call_id: String,
    pub args: Value,
    pub signal: Option<CancellationToken>,
    pub on_update: AgentToolUpdateCallback,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTool {
    #[serde(flatten)]
    declaration: Arc<Tool>,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay: Option<ToolReplay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<ToolExecutionMode>,
    #[serde(skip)]
    pub prepare_arguments: Option<PrepareArguments>,
    #[serde(skip)]
    pub execute: ToolExecute,
    #[serde(skip)]
    pub(crate) validator: pixy_ai::utils::validation::ToolValidator,
}

impl AgentTool {
    pub fn new(declaration: Tool, label: impl Into<String>, execute: ToolExecute) -> Self {
        let declaration = Arc::new(declaration);
        Self {
            validator: pixy_ai::utils::validation::ToolValidator::new(declaration.clone()),
            declaration,
            label: label.into(),
            output_schema: None,
            replay: None,
            execution_mode: None,
            prepare_arguments: None,
            execute,
        }
    }

    pub fn declaration(&self) -> &Arc<Tool> {
        &self.declaration
    }
}

#[derive(Clone, Default, Serialize)]
pub struct AgentContext {
    pub messages: Vec<AgentMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Arc<AgentTool>>>,
}

impl AgentContext {
    pub fn executable_tools(&self) -> &[Arc<AgentTool>] {
        self.tools.as_deref().unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct AgentState {
    pub model: Arc<Model>,
    pub thinking_level: ThinkingLevel,
    pub tools: Vec<Arc<AgentTool>>,
    pub messages: Vec<AgentMessage>,
    pub is_streaming: bool,
    pub streaming_message: Option<AgentMessage>,
    pub pending_tool_calls: HashSet<String>,
    pub error_message: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BeforeToolCallContext {
    pub assistant_message: AgentMessage,
    #[serde(serialize_with = "serialize_tool_call")]
    pub tool_call: AgentToolCall,
    pub args: Value,
    pub context: AgentContext,
}

fn serialize_tool_call<S: serde::Serializer>(
    call: &AgentToolCall,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    #[serde(tag = "type", rename_all = "camelCase")]
    enum Content<'a> {
        ToolCall(&'a AgentToolCall),
    }
    Content::ToolCall(call).serialize(serializer)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AfterToolCallContext {
    #[serde(flatten)]
    pub call: BeforeToolCallContext,
    pub result: AgentToolResult,
    pub is_error: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTurnContext {
    pub message: AgentMessage,
    pub tool_results: Vec<Message>,
    pub context: AgentContext,
    pub new_messages: Vec<AgentMessage>,
}

pub type PrepareNextTurnContext = AgentTurnContext;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum AgentTurnDecision {
    Continue,
    End,
}

#[derive(Clone, Default)]
pub struct AgentRequestUpdate {
    pub context: Option<AgentContext>,
    pub model: Option<Arc<Model>>,
    pub thinking_level: Option<ThinkingLevel>,
}

#[derive(Clone, Default)]
pub struct AgentLoopTurnUpdate {
    pub context: Option<AgentContext>,
    pub model: Option<Arc<Model>>,
    pub thinking_level: Option<ThinkingLevel>,
    pub messages: Vec<AgentMessage>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareRequestContext {
    pub context: AgentContext,
    pub model: Arc<Model>,
    pub thinking_level: ThinkingLevel,
}

pub type SignalCallback<I, O> = AsyncCallback<(I, Option<CancellationToken>), O>;
pub type FinishTurn =
    SignalCallback<AgentTurnContext, Result<Option<AgentTurnDecision>, StreamError>>;
pub type PrepareRequest =
    SignalCallback<PrepareRequestContext, Result<Option<AgentRequestUpdate>, StreamError>>;
pub type PrepareNextTurn =
    SignalCallback<PrepareNextTurnContext, Result<Option<AgentLoopTurnUpdate>, StreamError>>;
pub type BeforeToolCall = Arc<
    dyn for<'a> Fn(
            &'a mut BeforeToolCallContext,
            Option<CancellationToken>,
        ) -> BoxFuture<'a, Result<Option<BeforeToolCallResult>, StreamError>>
        + Send
        + Sync,
>;
pub type AfterToolCall =
    SignalCallback<AfterToolCallContext, Result<Option<AfterToolCallResult>, StreamError>>;
pub type ConvertToLlm = AsyncCallback<Vec<AgentMessage>, Result<Vec<Message>, StreamError>>;
pub type TransformContext =
    SignalCallback<Vec<AgentMessage>, Result<Vec<AgentMessage>, StreamError>>;
pub type GetApiKey = AsyncCallback<String, Result<Option<String>, StreamError>>;
pub type PollMessages = AsyncCallback<(), Result<Vec<AgentMessage>, StreamError>>;

#[derive(Clone, Default)]
pub struct ToolCallHooks {
    pub before_tool_call: Option<BeforeToolCall>,
    pub after_tool_call: Option<AfterToolCall>,
}

#[derive(Clone, Default)]
pub struct AgentLoopHooks {
    pub tool_calls: ToolCallHooks,
    pub finish_turn: Option<FinishTurn>,
    pub prepare_request: Option<PrepareRequest>,
    pub prepare_next_turn: Option<PrepareNextTurn>,
    pub convert_to_llm: Option<ConvertToLlm>,
    pub transform_context: Option<TransformContext>,
    pub get_api_key: Option<GetApiKey>,
    pub get_steering_messages: Option<PollMessages>,
    pub get_follow_up_messages: Option<PollMessages>,
}

#[derive(Clone)]
pub struct AgentLoopConfig {
    pub model: Arc<Model>,
    pub options: SimpleStreamOptions,
    pub hooks: AgentLoopHooks,
    pub tool_execution: ToolExecutionMode,
    pub disable_attribution: bool,
    pub default_stream_fn: DefaultStreamFn,
}

impl AgentLoopConfig {
    pub fn new(model: Arc<Model>) -> Self {
        Self {
            model,
            options: SimpleStreamOptions::default(),
            hooks: AgentLoopHooks::default(),
            tool_execution: ToolExecutionMode::default(),
            disable_attribution: false,
            default_stream_fn: DefaultStreamFn::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentToolCallOutcome {
    pub tool_call: AgentToolCall,
    pub result: AgentToolResult,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AgentEvent {
    AgentStart,
    AgentEnd {
        messages: Vec<AgentMessage>,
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
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        partial_result: AgentToolResult,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        result: AgentToolResult,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
}

impl From<Arc<ToolResultMessage>> for AgentMessage {
    fn from(message: Arc<ToolResultMessage>) -> Self {
        Message::ToolResult(message).into()
    }
}

impl From<Arc<AssistantMessage>> for AgentMessage {
    fn from(message: Arc<AssistantMessage>) -> Self {
        Message::Assistant(message).into()
    }
}
