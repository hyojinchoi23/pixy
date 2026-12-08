//! RPC mode: headless operation with a JSON stdin/stdout protocol.
//!
//! Used for embedding the agent in other applications. Receives commands as JSON on stdin and
//! writes events and responses as JSON on stdout.
//!
//! Protocol:
//! - Commands: JSON objects with a `type` field and an optional `id` for correlation.
//! - Responses: JSON objects with `type: "response"`, `command`, `success` and optional
//!   `data`/`error`.
//! - Events: session events streamed as they occur.
//! - Extension UI: requests are emitted and the client answers with `extension_ui_response`.

use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Context,
    time::UNIX_EPOCH,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
pub use pixy_agent::PublishedHistory;
use pixy_agent::{AgentListener, AgentMessage, WeakAgent};
use pixy_ai::types::{ImageContent, ThinkingLevel};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{
    io::AsyncRead,
    sync::{mpsc, oneshot},
    task::{AbortHandle, JoinSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    core::{
        agent_session::{
            AgentSession, AgentSessionEvent, ExecuteBashOptions, ExtensionBindings,
            ModelMutationOptions, NavigateTreeOptions as SessionNavigateTreeOptions, PromptOptions,
            ReloadOptions, parse_thinking_level, thinking_level_name,
        },
        agent_session_runtime::{
            AcceptedConversation, AgentSessionRuntime, AgentSessionRuntimeError,
            ConversationChangeReason, ConversationChanged, ConversationKey, ConversationTransition,
            RuntimeSwitchSessionOptions,
        },
        agent_session_services::AgentSessionRuntimeDiagnostic,
        bash_executor::BashResult,
        extensions::{
            AskAnswer, AskQuestion, BashOperations as ExtensionBashOperations, BashRequest,
            DialogOptions, ExtensionCommandContextActions, ExtensionError, ExtensionFuture,
            ExtensionMode, ExtensionResult, ExtensionUIContext, ForkOptions, ForkPosition,
            InputSource, NavigateTreeOptions, NewSessionOptions, NotificationLevel, SessionChange,
            StreamingBehavior, SwitchSessionOptions, ThemeSelection, UiRequest, UiResponse,
            UiUpdate, UserBashEvent, UserBashEventResult, WidgetContent, WidgetPlacement,
            ask_with_prompts,
        },
        output_guard::OutputGuard,
        source_info::{
            SourceInfo, SyntheticSourceOptions, create_synthetic_source_info,
            get_synthetic_path_source, is_synthetic_path,
        },
        tools::bash::{BashExecError, BashOperations, ExecOptions, ExecOutcome},
    },
    modes::{
        diagnostics_stderr::write_diagnostics_to_stderr,
        json_event::{
            SessionEventSnapshot, capture_session_event, compaction_result_value, to_json_event,
        },
        print_mode::{PrintModeProcess, ShutdownSignal},
        rpc::{
            jsonl::{JsonlEvent, JsonlLines, serialize_json_line},
            rpc_types::{
                HostedQueue, RpcAskResponse, RpcQuestionSources, RpcSessionState, RpcSlashCommand,
                RpcSlashCommandSource, RpcStatePatch, RpcUiQuestion, RpcUiQuestionKind,
                RpcUiResolution, configured_model_value, model_value, parse_queue_mode,
                prompt_disposition_name, queued_disposition_name,
            },
        },
    },
    utils::{
        json::{ordered, parse_js, stringify_compact, write_value},
        text::trim_js,
    },
};

pub struct RpcModeIo {
    pub output: OutputGuard,
    pub process: Arc<dyn PrintModeProcess>,
    pub input: Box<dyn AsyncRead + Send + Unpin>,
}

pub trait HostedRpc: Send + Sync {
    fn conversation_changed(&self, change: &ConversationChanged, session: &AgentSession);
    fn snapshot(&self) -> HostedSnapshot;
    fn state_changed(&self, key: &ConversationKey, patch: RpcStatePatch);
    fn ui_request(&self, question: Arc<RpcUiQuestion>);
    fn ui_resolved(&self, question: &RpcUiQuestion, reason: RpcUiResolution);
    fn response(&self, host_id: &str, response: Value);
    fn event(&self, event: Map<String, Value>);
    fn diagnostic(&self, text: &str);
    fn runtime_diagnostic(&self, diagnostic: &AgentSessionRuntimeDiagnostic);
    fn session_event(
        &self,
        key: &ConversationKey,
        event: SessionEventSnapshot<'_>,
        wire: Value,
        capture_messages: &dyn Fn() -> Option<Vec<AgentMessage>>,
    );
    fn bash_history(&self, key: &ConversationKey, session: &AgentSession);

    fn before_snapshot_response(&self) -> Option<BoxFuture<'static, ()>> {
        None
    }

    fn before_acceptance(&self, _request: &RpcRequest) -> Option<BoxFuture<'static, ()>> {
        None
    }
}

pub struct EncodedHostedEvent {
    pub line: String,
    pub key: Option<(usize, String)>,
}

pub fn encode_hosted_event(wire: &Map<String, Value>) -> serde_json::Result<EncodedHostedEvent> {
    let mut line = String::from("{");
    let mut key = None;
    for (index, (field, value)) in ordered(wire).into_iter().enumerate() {
        if index > 0 {
            line.push(',');
        }
        line.push_str(&serde_json::to_string(field)?);
        line.push(':');
        if field == "key" {
            key = Some((line.len(), stringify_compact(value)?));
            line.push('\0');
        } else {
            write_value(&mut line, value, None)?;
        }
    }
    line.push('}');
    Ok(EncodedHostedEvent { line, key })
}

pub struct HostedSnapshot {
    pub key: ConversationKey,
    pub snapshot_seq: u64,
    pub messages: Vec<AgentMessage>,
    pub state: Map<String, Value>,
    pub is_streaming: bool,
    pub assistant: Option<Value>,
    pub tools: Vec<Value>,
    pub queue: Option<HostedQueue>,
    pub pending_ui_requests: Vec<Arc<RpcUiQuestion>>,
}

impl HostedSnapshot {
    fn into_value(self) -> Value {
        let mut state = self.state;
        state.insert("messageCount".into(), json!(self.messages.len()));
        let pending_count = self
            .queue
            .as_ref()
            .map_or(0, |queue| queue.steering.len() + queue.follow_up.len());
        state.insert("pendingMessageCount".into(), json!(pending_count));
        let active_turn = if self.is_streaming || self.assistant.is_some() || !self.tools.is_empty()
        {
            json!({"assistant": self.assistant, "tools": self.tools})
        } else {
            Value::Null
        };
        let mut pending = self.pending_ui_requests;
        pending.sort_unstable_by(|a, b| a.request_id.cmp(&b.request_id));
        json!({
            "key": self.key,
            "snapshotSeq": self.snapshot_seq,
            "messages": self.messages,
            "state": state,
            "activeTurn": active_turn,
            "queue": self.queue,
            "pendingUiRequests": pending.iter().map(|question| question.snapshot_wire()).collect::<Vec<_>>(),
        })
    }
}

type Unsubscribe = Box<dyn Fn() + Send + Sync>;
struct PendingRequest {
    question: Arc<RpcUiQuestion>,
    deadline: Option<Instant>,
    answer: oneshot::Sender<Value>,
}

type PendingRequests = HashMap<String, PendingRequest>;

struct QuestionRegistry {
    pending: Mutex<PendingRequests>,
    sources: RpcQuestionSources,
}

impl QuestionRegistry {
    fn next_id(&self) -> String {
        (self.sources.id)().to_string()
    }

    fn is_expired(&self, request: &PendingRequest) -> bool {
        request
            .deadline
            .is_some_and(|deadline| (self.sources.tokio_now)() >= deadline)
    }
}

enum CommandScope {
    ConversationRead,
    ConversationWrite(WriteScope),
}

enum WriteScope {
    Mutation,
    Transition(ConversationChangeReason),
    UiResponse,
}

macro_rules! rpc_commands {
    ($($variant:ident => ($name:literal, $scope:expr)),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum RpcCommand {
            $($variant),+
        }

        impl RpcCommand {
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            fn decode(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            fn scope(self) -> CommandScope {
                use CommandScope::*;
                use ConversationChangeReason::*;
                use WriteScope::*;
                match self {
                    $(Self::$variant => $scope,)+
                }
            }
        }
    };
}

rpc_commands! {
    SwitchSession => ("switch_session", ConversationWrite(Transition(SwitchSession))),
    NewSession => ("new_session", ConversationWrite(Transition(NewSession))),
    Fork => ("fork", ConversationWrite(Transition(Fork))),
    Clone => ("clone", ConversationWrite(Transition(Clone))),
    NavigateTree => ("navigate_tree", ConversationWrite(Transition(NavigateTree))),
    Prompt => ("prompt", ConversationWrite(Mutation)),
    Steer => ("steer", ConversationWrite(Mutation)),
    FollowUp => ("follow_up", ConversationWrite(Mutation)),
    Abort => ("abort", ConversationWrite(Mutation)),
    ClearQueue => ("clear_queue", ConversationWrite(Mutation)),
    SetModel => ("set_model", ConversationWrite(Mutation)),
    CycleModel => ("cycle_model", ConversationWrite(Mutation)),
    SetThinkingLevel => ("set_thinking_level", ConversationWrite(Mutation)),
    CycleThinkingLevel => ("cycle_thinking_level", ConversationWrite(Mutation)),
    SetSteeringMode => ("set_steering_mode", ConversationWrite(Mutation)),
    SetFollowUpMode => ("set_follow_up_mode", ConversationWrite(Mutation)),
    Compact => ("compact", ConversationWrite(Mutation)),
    SetAutoCompaction => ("set_auto_compaction", ConversationWrite(Mutation)),
    SetAutoRetry => ("set_auto_retry", ConversationWrite(Mutation)),
    AbortRetry => ("abort_retry", ConversationWrite(Mutation)),
    Bash => ("bash", ConversationWrite(Mutation)),
    AbortBash => ("abort_bash", ConversationWrite(Mutation)),
    SetSessionName => ("set_session_name", ConversationWrite(Mutation)),
    ExtensionUiResponse => ("extension_ui_response", ConversationWrite(UiResponse)),
    GetState => ("get_state", ConversationRead),
    GetAvailableModels => ("get_available_models", ConversationRead),
    GetAvailableThinkingLevels => ("get_available_thinking_levels", ConversationRead),
    GetSessionStats => ("get_session_stats", ConversationRead),
    ExportHtml => ("export_html", ConversationWrite(Mutation)),
    GetForkMessages => ("get_fork_messages", ConversationRead),
    GetEntries => ("get_entries", ConversationRead),
    GetTree => ("get_tree", ConversationRead),
    GetLastAssistantText => ("get_last_assistant_text", ConversationRead),
    GetMessages => ("get_messages", ConversationRead),
    GetCommands => ("get_commands", ConversationRead),
}

pub struct RpcRequest {
    pub id: Option<Value>,
    pub session: Option<Value>,
    pub command: RpcCommand,
    expected: Option<Value>,
    arguments: Map<String, Value>,
    host_id: Option<String>,
}

impl RpcRequest {
    pub fn decode(mut fields: Map<String, Value>) -> Result<Self, Value> {
        let id = fields.shift_remove("id");
        let kind = fields.shift_remove("type");
        let session = fields.shift_remove("session");
        let expected = fields.shift_remove("expected");
        let Some(command) = kind
            .as_ref()
            .and_then(Value::as_str)
            .and_then(RpcCommand::decode)
        else {
            return Err(failure(
                id.as_ref(),
                kind.as_ref(),
                &format!("Unknown command: {}", js_string(kind.as_ref())),
            ));
        };
        Ok(Self {
            id,
            session,
            command,
            expected,
            arguments: fields,
            host_id: None,
        })
    }

    pub fn set_host_id(&mut self, host_id: String) -> Option<Value> {
        let original = self.id.replace(json!(host_id));
        self.host_id = Some(host_id);
        original
    }

    pub fn to_wire_fields(&self) -> Map<String, Value> {
        let mut fields = self.arguments.clone();
        fields.insert("type".into(), self.command.name().into());
        for (name, value) in [
            ("id", &self.id),
            ("session", &self.session),
            ("expected", &self.expected),
        ] {
            if let Some(value) = value {
                fields.insert(name.into(), value.clone());
            }
        }
        fields
    }
}

fn with_key(mut value: Value, key: Option<&ConversationKey>) -> Value {
    if let Some(key) = key {
        value["key"] = json!(key);
    }
    value
}

pub fn conversation_failure(
    id: Option<&Value>,
    command: Option<&Value>,
    code: &str,
    message: &str,
    current: &ConversationKey,
) -> Value {
    let mut wire = failure(id, command, message);
    wire["code"] = json!(code);
    wire["data"] = json!({"current": current});
    wire
}

#[cfg(test)]
tokio::task_local! {
    static BEFORE_RPC_ACCEPTANCE: (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
}

fn spawn_eager(future: impl Future<Output = ()> + Send + 'static) {
    if let Some(future) = poll_eager(future) {
        tokio::spawn(future);
    }
}

fn poll_eager<F: Future<Output = ()>>(future: F) -> Option<Pin<Box<F>>> {
    let mut future = Box::pin(future);
    let waker = futures::task::noop_waker();
    let mut context = Context::from_waker(&waker);
    future
        .as_mut()
        .poll(&mut context)
        .is_pending()
        .then_some(future)
}

fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

fn response(id: Option<&Value>, command: Option<&Value>, success: bool) -> Map<String, Value> {
    let mut wire = Map::new();
    if let Some(id) = id {
        wire.insert("id".into(), id.clone());
    }
    wire.insert("type".into(), json!("response"));
    if let Some(command) = command {
        wire.insert("command".into(), command.clone());
    }
    wire.insert("success".into(), json!(success));
    wire
}

fn success(id: Option<&Value>, command: &str, data: Option<Value>) -> Value {
    let mut wire = response(id, Some(&json!(command)), true);
    if let Some(data) = data {
        wire.insert("data".into(), data);
    }
    Value::Object(wire)
}

fn failure(id: Option<&Value>, command: Option<&Value>, message: &str) -> Value {
    let mut wire = response(id, command, false);
    wire.insert("error".into(), json!(message));
    Value::Object(wire)
}

fn required_str<'a>(command: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match command.get(key) {
        Some(Value::String(text)) => Ok(text),
        _ => Err(format!("Invalid RPC command: \"{key}\" must be a string")),
    }
}

fn required_bool(command: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match command.get(key) {
        Some(Value::Bool(flag)) => Ok(*flag),
        _ => Err(format!("Invalid RPC command: \"{key}\" must be a boolean")),
    }
}

fn optional_str<'a>(command: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match command.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!("Invalid RPC command: \"{key}\" must be a string")),
    }
}

fn optional_images(command: &Map<String, Value>) -> Result<Option<Vec<ImageContent>>, String> {
    match command.get("images") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|_| "Invalid RPC command: \"images\" must be an array of images".to_owned()),
    }
}

fn to_value(value: &impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn level_names(levels: &[ThinkingLevel]) -> Vec<&'static str> {
    levels
        .iter()
        .map(|level| thinking_level_name(*level))
        .collect()
}

fn bash_result_value(result: &BashResult) -> Value {
    let mut wire = Map::new();
    wire.insert("output".into(), json!(result.output));
    if let Some(code) = result.exit_code {
        wire.insert("exitCode".into(), json!(code));
    }
    wire.insert("cancelled".into(), json!(result.cancelled));
    wire.insert("truncated".into(), json!(result.truncated));
    if let Some(path) = &result.full_output_path {
        wire.insert("fullOutputPath".into(), json!(path));
    }
    if let Some(error) = &result.full_output_error {
        wire.insert("fullOutputError".into(), json!(error));
    }
    Value::Object(wire)
}

fn executor_result(result: crate::core::extensions::BashResult) -> BashResult {
    BashResult {
        output: result.output,
        exit_code: result.exit_code.map(|code| code as i32),
        cancelled: result.cancelled,
        truncated: result.truncated,
        full_output_path: result
            .full_output_path
            .map(|path| path.to_string_lossy().into_owned()),
        full_output_error: result.full_output_error,
    }
}

struct ExtensionOperations(ExtensionBashOperations);

impl BashOperations for ExtensionOperations {
    fn exec(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        let exec = self.0.exec.clone();
        Box::pin(async move {
            exec(BashRequest {
                command,
                cwd,
                signal: options.signal,
                on_data: options.on_data,
            })
            .await
            .map(|exit_code| ExecOutcome { exit_code })
            .map_err(BashExecError::Failed)
        })
    }
}

fn json_parse_message(text: &str, error: &serde_json::Error) -> String {
    let line = error.line();
    let column = error.column();
    let mut lines = text.split_inclusive('\n');
    let line_start: usize = lines
        .by_ref()
        .take(line.saturating_sub(1))
        .map(str::len)
        .sum();
    let line_text = lines.next().unwrap_or_default();
    let mut local = column.min(line_text.len());
    if !error.is_eof() {
        local = local.saturating_sub(1);
    }
    while !line_text.is_char_boundary(local) {
        local -= 1;
    }
    let position = text[..line_start + local].encode_utf16().count();
    let column = line_text[..local].encode_utf16().count() + 1;
    let description = error.to_string();
    let previous = text[..line_start + local].trim_end().chars().next_back();
    let message = if description.starts_with("key must be a string") {
        if previous == Some(',') {
            "Expected double-quoted property name in JSON"
        } else {
            "Expected property name or '}' in JSON"
        }
    } else if description.starts_with("expected `:`") {
        "Expected ':' after property name in JSON"
    } else if description.starts_with("expected `,` or `}`") {
        "Expected ',' or '}' after property value in JSON"
    } else if description.starts_with("expected `,` or `]`") {
        "Expected ',' or ']' after array element in JSON"
    } else if description.starts_with("trailing comma")
        && text[line_start + local..].starts_with('}')
    {
        "Expected double-quoted property name in JSON"
    } else if description.starts_with("trailing characters") {
        "Unexpected non-whitespace character after JSON"
    } else if description.starts_with("EOF while parsing a string") {
        "Unterminated string in JSON"
    } else if description.starts_with("EOF while parsing an object") {
        match previous {
            Some('{') => "Expected property name or '}' in JSON",
            Some(',') => "Expected double-quoted property name in JSON",
            Some('"') => "Expected ':' after property name in JSON",
            _ => "Expected ',' or '}' after property value in JSON",
        }
    } else if description.starts_with("EOF while parsing a list")
        && !matches!(previous, Some('[' | ','))
    {
        "Expected ',' or ']' after array element in JSON"
    } else if error.is_eof() {
        return "Unexpected end of JSON input".into();
    } else if description.starts_with("invalid number") {
        return format!(
            "Unexpected number in JSON at position {position} (line {line} column {column})"
        );
    } else {
        let token = text[line_start + local..]
            .chars()
            .next()
            .unwrap_or_default();
        if matches!(text, "undefined" | "NaN" | "Infinity" | "[object Object]") {
            return format!("\"{text}\" is not valid JSON");
        }
        let excerpt = if text.encode_utf16().count() <= 20 {
            format!("\"{text}\"")
        } else {
            let prefix: String = text.chars().take(10).collect();
            format!("\"{prefix}\"...")
        };
        return format!("Unexpected token '{token}', {excerpt} is not valid JSON");
    };
    format!("{message} at position {position} (line {line} column {column})")
}

struct PendingGuard<'a> {
    state: &'a RpcState,
    id: &'a str,
    conversation_cancelled: &'a CancellationToken,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        let reason = if self.conversation_cancelled.is_cancelled() {
            RpcUiResolution::Superseded
        } else {
            RpcUiResolution::Cancelled
        };
        self.state.resolve_ui_request(
            &mut self.state.questions.pending.lock(),
            self.id,
            reason,
            None,
        );
    }
}

struct RpcUi {
    runtime: Weak<RpcState>,
    questions: Arc<QuestionRegistry>,
    output: RpcOutput,
    process: Arc<dyn PrintModeProcess>,
    key: ConversationKey,
    cancelled: CancellationToken,
}

fn timeout_value(options: &DialogOptions) -> Option<Value> {
    options
        .timeout
        .map(|timeout| json!(timeout.as_millis() as u64))
}

fn dialog_cancelled(options: &DialogOptions) -> bool {
    options
        .signal
        .as_ref()
        .is_some_and(|signal| signal.is_cancelled())
}

fn text_answer(answer: Option<Value>) -> UiResponse {
    let Some(answer) = answer else {
        return UiResponse::None;
    };
    if js_truthy(answer.get("cancelled")) {
        return UiResponse::None;
    }
    match answer.get("value") {
        Some(Value::String(text)) => UiResponse::Text(text.clone()),
        _ => UiResponse::None,
    }
}

impl RpcUi {
    fn emit(&self, value: Value) {
        let key = self
            .runtime
            .upgrade()
            .filter(|state| state.tags_conversation())
            .map(|_| &self.key);
        self.output.event(with_key(value, key), &*self.process);
    }

    fn request(&self, id: &str, fields: Vec<(&str, Option<Value>)>) -> Value {
        let mut wire = Map::new();
        wire.insert("type".into(), json!("extension_ui_request"));
        wire.insert("id".into(), json!(id));
        for (key, value) in fields {
            if let Some(value) = value {
                wire.insert(key.to_owned(), value);
            }
        }
        Value::Object(wire)
    }

    fn fire_and_forget(&self, fields: Vec<(&str, Option<Value>)>) {
        let id = self.questions.next_id();
        self.emit(self.request(&id, fields));
    }

    async fn dialog(
        &self,
        options: &DialogOptions,
        kind: RpcUiQuestionKind,
        fields: Vec<(&str, Option<Value>)>,
    ) -> Option<Value> {
        if dialog_cancelled(options) || self.cancelled.is_cancelled() {
            return None;
        }
        let id = self.questions.next_id();
        let (sender, receiver) = oneshot::channel();
        let state = self.runtime.upgrade()?;
        let timeout = options.timeout.filter(|timeout| !timeout.is_zero());
        let deadline =
            timeout.and_then(|timeout| (self.questions.sources.tokio_now)().checked_add(timeout));
        let mut registered = false;
        let register = |key: &ConversationKey| {
            let mut pending = self.questions.pending.lock();
            if state.output.host().is_some() && state.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            let requested = state.output.host().and_then(|_| {
                (self.questions.sources.wall_now)()
                    .duration_since(UNIX_EPOCH)
                    .ok()
            });
            let expires_at = requested
                .zip(deadline.and(timeout))
                .and_then(|(now, timeout)| {
                    u64::try_from(now.checked_add(timeout)?.as_millis()).ok()
                });
            let requested_at = requested.and_then(|now| u64::try_from(now.as_millis()).ok());
            let question = Arc::new(RpcUiQuestion {
                key: key.clone(),
                request_id: id.clone(),
                kind,
                payload: fields
                    .into_iter()
                    .filter_map(|(key, value)| Some((key.to_owned(), value?)))
                    .collect(),
                requested_at,
                expires_at,
            });
            pending.insert(
                id.clone(),
                PendingRequest {
                    question: question.clone(),
                    deadline,
                    answer: sender,
                },
            );
            registered = true;
            if let Some(host) = state.output.host() {
                host.ui_request(question);
            } else {
                self.emit(Value::Object(question.request_wire()));
            }
        };
        if state.runtime.requires_expected_conversation() {
            state
                .runtime
                .accept_ui_response(Some(&self.key), register)
                .ok()?;
        } else {
            register(&self.key);
        }
        if !registered {
            return None;
        }
        let _guard = PendingGuard {
            state: &state,
            id: &id,
            conversation_cancelled: &self.cancelled,
        };
        let expired = async {
            match deadline {
                Some(deadline) => (self.questions.sources.sleep_until)(deadline).await,
                None => std::future::pending().await,
            }
        };
        let cancelled = async {
            match &options.signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let write_failed = async {
            if let RpcOutput::Stdio(output) = &self.output
                && output.flush_raw_stdout().await.is_err()
            {
                return;
            }
            std::future::pending::<()>().await;
        };
        let mut receiver = receiver;
        let reason = tokio::select! {
            answer = &mut receiver => return answer.ok(),
            () = expired => RpcUiResolution::Expired,
            () = cancelled => RpcUiResolution::Cancelled,
            () = self.cancelled.cancelled() => RpcUiResolution::Superseded,
            () = write_failed => RpcUiResolution::Closed,
        };
        state.output.host()?;
        state.resolve_ui_request(&mut self.questions.pending.lock(), &id, reason, None);
        receiver.await.ok()
    }
}

impl ExtensionUIContext for RpcUi {
    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        Box::pin(async move {
            Ok(match request {
                UiRequest::Select {
                    title,
                    options,
                    dialog,
                } => {
                    let answer = self
                        .dialog(
                            &dialog,
                            RpcUiQuestionKind::Select,
                            vec![
                                ("title", Some(json!(title))),
                                ("options", Some(json!(options))),
                                ("timeout", timeout_value(&dialog)),
                            ],
                        )
                        .await;
                    text_answer(answer)
                }
                UiRequest::Confirm {
                    title,
                    message,
                    dialog,
                } => {
                    let answer = self
                        .dialog(
                            &dialog,
                            RpcUiQuestionKind::Confirm,
                            vec![
                                ("title", Some(json!(title))),
                                ("message", Some(json!(message))),
                                ("timeout", timeout_value(&dialog)),
                            ],
                        )
                        .await;
                    UiResponse::Confirmed(match answer {
                        Some(answer) if !js_truthy(answer.get("cancelled")) => {
                            js_truthy(answer.get("confirmed"))
                        }
                        _ => false,
                    })
                }
                UiRequest::Input {
                    title,
                    placeholder,
                    dialog,
                } => {
                    let answer = self
                        .dialog(
                            &dialog,
                            RpcUiQuestionKind::Input,
                            vec![
                                ("title", Some(json!(title))),
                                ("placeholder", placeholder.map(Value::String)),
                                ("timeout", timeout_value(&dialog)),
                            ],
                        )
                        .await;
                    text_answer(answer)
                }
                UiRequest::Editor { title, prefill } => {
                    let answer = self
                        .dialog(
                            &DialogOptions::default(),
                            RpcUiQuestionKind::Editor,
                            vec![
                                ("title", Some(json!(title))),
                                ("prefill", prefill.map(Value::String)),
                            ],
                        )
                        .await;
                    text_answer(answer)
                }
                UiRequest::Custom { .. } => UiResponse::None,
            })
        })
    }

    fn ask(
        &self,
        questions: Vec<AskQuestion>,
        signal: Option<CancellationToken>,
    ) -> ExtensionFuture<'_, Option<Vec<AskAnswer>>> {
        if self.output.host().is_none() {
            return Box::pin(ask_with_prompts(self, questions, signal));
        }
        Box::pin(async move {
            let dialog = DialogOptions {
                signal,
                timeout: None,
            };
            let Some(answer) = self
                .dialog(
                    &dialog,
                    RpcUiQuestionKind::Ask,
                    vec![("questions", Some(json!(questions)))],
                )
                .await
            else {
                return Ok(None);
            };
            let response =
                RpcAskResponse::deserialize(answer).map_err(|error| error.to_string())?;
            Ok(Some(response.answers))
        })
    }

    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        let notify_type = level.map(|level| match level {
            NotificationLevel::Info => "info",
            NotificationLevel::Warning => "warning",
            NotificationLevel::Error => "error",
        });
        self.fire_and_forget(vec![
            ("method", Some(json!("notify"))),
            ("message", Some(json!(message))),
            ("notifyType", notify_type.map(|kind| json!(kind))),
        ]);
    }

    fn update(&self, update: UiUpdate) {
        match update {
            UiUpdate::Status { key, text } => self.fire_and_forget(vec![
                ("method", Some(json!("setStatus"))),
                ("statusKey", Some(json!(key))),
                ("statusText", text.map(Value::String)),
            ]),
            UiUpdate::Widget {
                key,
                content,
                placement,
            } => {
                let lines = match content {
                    None => None,
                    Some(WidgetContent::Lines(lines)) => Some(json!(lines)),
                    Some(WidgetContent::Component(_)) => return,
                };
                let placement = placement.map(|placement| match placement {
                    WidgetPlacement::AboveEditor => "aboveEditor",
                    WidgetPlacement::BelowEditor => "belowEditor",
                });
                self.fire_and_forget(vec![
                    ("method", Some(json!("setWidget"))),
                    ("widgetKey", Some(json!(key))),
                    ("widgetLines", lines),
                    ("widgetPlacement", placement.map(|kind| json!(kind))),
                ]);
            }
            UiUpdate::Title(title) => self.fire_and_forget(vec![
                ("method", Some(json!("setTitle"))),
                ("title", Some(json!(title))),
            ]),
            UiUpdate::PasteToEditor(text) | UiUpdate::EditorText(text) => {
                self.fire_and_forget(vec![
                    ("method", Some(json!("set_editor_text"))),
                    ("text", Some(json!(text))),
                ]);
            }
            UiUpdate::WorkingMessage(_)
            | UiUpdate::WorkingVisible(_)
            | UiUpdate::WorkingIndicator(_)
            | UiUpdate::HiddenThinkingLabel(_)
            | UiUpdate::Footer(_)
            | UiUpdate::Header(_)
            | UiUpdate::AddAutocompleteProvider(_)
            | UiUpdate::EditorComponent(_)
            | UiUpdate::ToolsExpanded(_) => {}
        }
    }

    fn set_theme(&self, _theme: ThemeSelection) -> ExtensionResult<()> {
        Err("Theme switching not supported in RPC mode".into())
    }
}

#[derive(Clone)]
enum RpcOutput {
    Stdio(OutputGuard),
    Hosted(Arc<dyn HostedRpc>),
}

impl RpcOutput {
    fn host(&self) -> Option<&dyn HostedRpc> {
        match self {
            Self::Hosted(host) => Some(&**host),
            Self::Stdio(_) => None,
        }
    }

    fn diagnostic(&self, text: &str) {
        match self {
            Self::Hosted(host) => host.diagnostic(text),
            Self::Stdio(output) => {
                let _ = output.write_stderr_line(text);
            }
        }
    }

    fn stdio_line(&self, value: &Value, process: &dyn PrintModeProcess) {
        let Self::Stdio(output) = self else { return };
        match serialize_json_line(value) {
            Ok(line) => {
                if output.write_raw_stdout(&line).is_err() {
                    process.exit(1);
                }
            }
            Err(error) => {
                let _ = output.write_stderr_line(&error.to_string());
            }
        }
    }

    fn event(&self, value: Value, process: &dyn PrintModeProcess) {
        match self {
            Self::Hosted(host) => {
                if let Value::Object(wire) = value {
                    host.event(wire);
                }
            }
            Self::Stdio(_) => self.stdio_line(&value, process),
        }
    }
}

struct RpcState {
    runtime: AgentSessionRuntime,
    output: RpcOutput,
    process: Arc<dyn PrintModeProcess>,
    tagged: bool,
    unsubscribe: Mutex<Option<Unsubscribe>>,
    unsubscribe_backpressure: Mutex<Option<Unsubscribe>>,
    questions: Arc<QuestionRegistry>,
    shutdown_requested: AtomicBool,
    shutting_down: AtomicBool,
    startup_finished: CancellationToken,
    input_ready: AtomicBool,
    active_commands: AtomicUsize,
    hosted_prompts: Option<mpsc::UnboundedSender<BoxFuture<'static, ()>>>,
    signal_count: AtomicUsize,
    input_task: Mutex<Option<AbortHandle>>,
    finished: Mutex<Option<oneshot::Sender<i32>>>,
}

struct ActiveCommand<'a>(&'a AtomicUsize);

impl<'a> ActiveCommand<'a> {
    fn begin(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for ActiveCommand<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn session_error(error: impl ToString) -> String {
    error.to_string()
}

impl RpcState {
    fn new(
        runtime: AgentSessionRuntime,
        output: RpcOutput,
        process: Arc<dyn PrintModeProcess>,
        finished: Option<oneshot::Sender<i32>>,
        question_sources: RpcQuestionSources,
        hosted_prompts: Option<mpsc::UnboundedSender<BoxFuture<'static, ()>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            tagged: runtime.requires_expected_conversation(),
            runtime,
            output,
            process,
            unsubscribe: Mutex::new(None),
            unsubscribe_backpressure: Mutex::new(None),
            questions: Arc::new(QuestionRegistry {
                pending: Mutex::default(),
                sources: question_sources,
            }),
            shutdown_requested: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            startup_finished: CancellationToken::new(),
            input_ready: AtomicBool::new(false),
            active_commands: AtomicUsize::new(0),
            hosted_prompts,
            signal_count: AtomicUsize::new(0),
            input_task: Mutex::new(None),
            finished: Mutex::new(finished),
        })
    }

    fn tags_conversation(&self) -> bool {
        self.tagged
    }

    fn resolve_ui_request(
        &self,
        pending: &mut PendingRequests,
        id: &str,
        reason: RpcUiResolution,
        answer: Option<Value>,
    ) -> bool {
        let Some(request) = pending.remove(id) else {
            return false;
        };
        if let Some(host) = self.output.host() {
            host.ui_resolved(&request.question, reason);
        }
        if let Some(answer) = answer {
            let _ = request.answer.send(answer);
        }
        true
    }

    fn resolve_ui_requests(
        &self,
        pending: &mut PendingRequests,
        matches: impl Fn(&PendingRequest) -> bool,
        reason: RpcUiResolution,
    ) {
        let ids: Vec<_> = pending
            .iter()
            .filter(|(_, request)| matches(request))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.resolve_ui_request(pending, &id, reason, None);
        }
    }

    fn answer_ui_request(
        &self,
        key: &ConversationKey,
        request: &RpcRequest,
    ) -> Result<bool, String> {
        let id = if self.output.host().is_some() {
            required_str(&request.arguments, "requestId")?
        } else {
            request
                .id
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let mut pending = self.questions.pending.lock();
        let Some(pending_request) = pending
            .get(id)
            .filter(|request| &request.question.key == key)
        else {
            return Ok(false);
        };
        let (reason, answer) = if self.output.host().is_some() {
            if self.questions.is_expired(pending_request) {
                self.resolve_ui_request(&mut pending, id, RpcUiResolution::Expired, None);
                return Ok(false);
            }
            let answer = request.arguments.get("answer").unwrap_or(&Value::Null);
            let reason = pending_request
                .question
                .answer_resolution(answer)
                .ok_or("Invalid answer for the extension UI request")?;
            (
                reason,
                matches!(reason, RpcUiResolution::Answered).then(|| answer.clone()),
            )
        } else {
            (
                RpcUiResolution::Answered,
                Some(Value::Object(request.arguments.clone())),
            )
        };
        Ok(self.resolve_ui_request(&mut pending, id, reason, answer))
    }

    fn respond(&self, host_id: Option<&str>, response: Value) {
        if let (Some(host), Some(host_id)) = (self.output.host(), host_id) {
            host.response(host_id, response);
        } else {
            self.output.stdio_line(&response, &*self.process);
        }
    }

    fn write_event(&self, event: &AgentSessionEvent, key: &ConversationKey, agent: &WeakAgent) {
        if let Some(host) = self.output.host() {
            match capture_session_event(event) {
                Ok((snapshot_event, wire)) => {
                    host.session_event(key, snapshot_event, wire, &|| {
                        agent.upgrade().map(|agent| agent.messages())
                    });
                }
                Err(error) => {
                    self.output.diagnostic(&error.to_string());
                }
            }
            return;
        }

        match to_json_event(event) {
            Ok(value) => self.output.stdio_line(
                &with_key(value, self.tags_conversation().then_some(key)),
                &*self.process,
            ),
            Err(error) => {
                self.output.diagnostic(&error.to_string());
            }
        }
    }

    async fn backpressure(&self) {
        if let RpcOutput::Stdio(output) = &self.output {
            let _ = output.wait_for_raw_stdout_backpressure().await;
        }
    }

    fn unsubscribe_all(&self) {
        if let Some(unsubscribe) = self.unsubscribe.lock().take() {
            unsubscribe();
        }
        if let Some(unsubscribe) = self.unsubscribe_backpressure.lock().take() {
            unsubscribe();
        }
    }

    fn check_shutdown_requested(self: &Arc<Self>) {
        if !self.shutdown_requested.load(Ordering::SeqCst)
            || self.shutting_down.load(Ordering::SeqCst)
            || !self.input_ready.load(Ordering::SeqCst)
            || self.active_commands.load(Ordering::SeqCst) > 0
            || !self.runtime.session().is_idle()
        {
            return;
        }
        spawn_eager(self.clone().shutdown(0, None));
    }

    /// Disposes the runtime and exits. Runs once; later calls (stdin EOF after a signal) do nothing.
    async fn shutdown(self: Arc<Self>, exit_code: i32, signal: Option<ShutdownSignal>) {
        {
            let mut pending = self.questions.pending.lock();
            if self.shutting_down.swap(true, Ordering::SeqCst) {
                return;
            }
            if self.output.host().is_some() {
                self.resolve_ui_requests(&mut pending, |_| true, RpcUiResolution::Closed);
            }
        }
        self.startup_finished.cancel();
        self.unsubscribe_all();
        self.runtime.dispose().await;
        if let Some(task) = self.input_task.lock().take() {
            task.abort();
        }
        let mut exit_code = exit_code;
        if let RpcOutput::Stdio(output) = &self.output {
            if signal == Some(ShutdownSignal::Sigterm) {
                let _ = output.drain_raw_stdout_now();
            } else if output.flush_raw_stdout().await.is_err() && exit_code == 0 {
                exit_code = 1;
            }
        }
        self.process.kill_tracked_detached_children();
        self.runtime.set_rebind_session(None);
        self.runtime.set_conversation_changed_listener(None);
        self.process.exit(exit_code);
        if let Some(finished) = self.finished.lock().take() {
            let _ = finished.send(exit_code);
        }
    }

    fn register_signal_handlers(self: &Arc<Self>) {
        for signal in [ShutdownSignal::Sigterm, ShutdownSignal::Sighup] {
            let exit_code = match signal {
                ShutdownSignal::Sigterm => 143,
                ShutdownSignal::Sighup => 129,
            };
            let state = Arc::downgrade(self);
            let handler: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                let Some(state) = state.upgrade() else { return };
                let count = state.signal_count.fetch_add(1, Ordering::SeqCst) + 1;
                state.process.kill_tracked_detached_children();
                if !state.shutting_down.load(Ordering::SeqCst) {
                    spawn_eager(state.clone().shutdown(exit_code, Some(signal)));
                } else if count > 1 {
                    state.process.exit(exit_code);
                }
            });
            let _ = self.process.on_signal(signal, handler);
        }
    }

    fn command_context_actions(
        self: &Arc<Self>,
        key: &ConversationKey,
    ) -> ExtensionCommandContextActions {
        let weak = Arc::downgrade(self);
        let runtime_of = move |weak: &Weak<Self>| weak.upgrade().map(|state| state.runtime.clone());

        let state = weak.clone();
        let origin = key.clone();
        let wait_for_idle = Arc::new(move |(): ()| {
            let session = state.upgrade().and_then(|state| {
                let (session, key, _) = state.runtime.conversation();
                (key == origin).then_some(session)
            });
            Box::pin(async move {
                if let Some(session) = session {
                    session.wait_for_idle().await;
                }
            }) as BoxFuture<'static, ()>
        });

        let state = weak.clone();
        let origin = key.clone();
        let new_session = Arc::new(move |options: Option<NewSessionOptions>| {
            let runtime = runtime_of(&state);
            let origin = origin.clone();
            Box::pin(async move {
                let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                let mut transition = runtime
                    .begin_transition(Some(&origin), ConversationChangeReason::NewSession, false)
                    .map_err(session_error)?;
                runtime
                    .new_session_accepted(&mut transition, options)
                    .await
                    .map_err(session_error)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = weak.clone();
        let origin = key.clone();
        let fork = Arc::new(move |(entry_id, options): (String, Option<ForkOptions>)| {
            let runtime = runtime_of(&state);
            let origin = origin.clone();
            Box::pin(async move {
                let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                let mut transition = runtime
                    .begin_transition(Some(&origin), ConversationChangeReason::Fork, false)
                    .map_err(session_error)?;
                runtime
                    .fork_accepted(&mut transition, &entry_id, options)
                    .await
                    .map(|result| SessionChange {
                        cancelled: result.cancelled,
                    })
                    .map_err(session_error)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = weak.clone();
        let origin = key.clone();
        let navigate_tree = Arc::new(
            move |(target_id, options): (String, Option<NavigateTreeOptions>)| {
                let runtime = runtime_of(&state);
                let origin = origin.clone();
                Box::pin(async move {
                    let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                    let mut transition = runtime
                        .begin_transition(
                            Some(&origin),
                            ConversationChangeReason::NavigateTree,
                            false,
                        )
                        .map_err(session_error)?;
                    let options = options.unwrap_or_default();
                    runtime
                        .navigate_tree_accepted(
                            &mut transition,
                            &target_id,
                            SessionNavigateTreeOptions {
                                summarize: options.summarize.unwrap_or(false),
                                custom_instructions: options.custom_instructions,
                                replace_instructions: options.replace_instructions,
                                label: options.label,
                            },
                            true,
                        )
                        .await
                        .map(|result| SessionChange {
                            cancelled: result.cancelled,
                        })
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        );

        let state = weak.clone();
        let origin = key.clone();
        let switch_session = Arc::new(
            move |(session_path, options): (PathBuf, Option<SwitchSessionOptions>)| {
                let runtime = runtime_of(&state);
                let origin = origin.clone();
                Box::pin(async move {
                    let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                    let mut transition = runtime
                        .begin_transition(
                            Some(&origin),
                            ConversationChangeReason::SwitchSession,
                            false,
                        )
                        .map_err(session_error)?;
                    runtime
                        .switch_session_accepted(
                            &mut transition,
                            &session_path,
                            RuntimeSwitchSessionOptions {
                                with_session: options.and_then(|options| options.with_session),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(session_error)
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        );

        let state = weak;
        let origin = key.clone();
        let reload = Arc::new(move |(): ()| {
            let runtime = runtime_of(&state);
            let origin = origin.clone();
            Box::pin(async move {
                let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                let accepted = runtime
                    .accept_command(Some(&origin), None)
                    .map_err(session_error)?;
                accepted.session.reload(ReloadOptions::default()).await
            }) as BoxFuture<'static, Result<(), String>>
        });

        ExtensionCommandContextActions {
            wait_for_idle: Some(wait_for_idle),
            new_session: Some(new_session),
            fork: Some(fork),
            navigate_tree: Some(navigate_tree),
            switch_session: Some(switch_session),
            reload: Some(reload),
        }
    }

    fn bind_conversation(
        self: &Arc<Self>,
        session: &AgentSession,
        key: &ConversationKey,
        cancelled: &CancellationToken,
    ) {
        self.unsubscribe_all();
        let weak = Arc::downgrade(self);
        let event_key = key.clone();
        let agent = session.agent().downgrade();
        let unsubscribe = session.subscribe(move |event| {
            let Some(state) = weak.upgrade() else { return };
            state.write_event(event, &event_key, &agent);
            if matches!(event, AgentSessionEvent::AgentSettled { .. }) {
                state.check_shutdown_requested();
            }
        });
        *self.unsubscribe.lock() = Some(unsubscribe);
        if let RpcOutput::Stdio(output) = &self.output {
            let output = output.clone();
            let listener: AgentListener = Arc::new(move |_| {
                let output = output.clone();
                Box::pin(async move {
                    let _ = output.wait_for_raw_stdout_backpressure().await;
                    Ok(())
                })
            });
            *self.unsubscribe_backpressure.lock() =
                Some(Box::new(session.agent().subscribe(listener)));
        }

        let ui: Arc<dyn ExtensionUIContext> = Arc::new(RpcUi {
            runtime: Arc::downgrade(self),
            questions: self.questions.clone(),
            output: self.output.clone(),
            process: self.process.clone(),
            key: key.clone(),
            cancelled: cancelled.clone(),
        });
        let weak = Arc::downgrade(self);
        let shutdown_handler: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let Some(state) = weak.upgrade() else { return };
            state.shutdown_requested.store(true, Ordering::SeqCst);
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                state.check_shutdown_requested();
            });
        });
        let output = self.output.clone();
        let on_model_changed = self.output.host().map(|_| {
            let weak = Arc::downgrade(self);
            let key = key.clone();
            let last_reported = Mutex::new(None);
            Arc::new(move |session: &AgentSession| {
                let Some(rpc) = weak.upgrade() else { return };
                let Some(host) = rpc.output.host() else {
                    return;
                };
                if let Ok(state) = rpc_session_state(session) {
                    let model_state = RpcStatePatch::Model {
                        model: state.model,
                        thinking_level: state.thinking_level,
                    };
                    let mut last_reported = last_reported.lock();
                    if last_reported.as_ref() != Some(&model_state) {
                        host.state_changed(&key, model_state.clone());
                        *last_reported = Some(model_state);
                    }
                }
            }) as _
        });
        let error_key = key.clone();
        let weak = Arc::downgrade(self);
        session.install_extension_bindings(ExtensionBindings {
            ui_context: Some(ui),
            mode: Some(ExtensionMode::Rpc),
            command_context_actions: Some(self.command_context_actions(key)),
            shutdown_handler: Some(shutdown_handler),
            on_model_changed,
            on_error: Some(Arc::new(move |error: &ExtensionError| {
                let value = json!({
                    "type": "extension_error",
                    "extensionPath": error.extension_path.to_string_lossy(),
                    "event": error.event,
                    "error": error.error,
                });
                let tagged = weak
                    .upgrade()
                    .is_some_and(|state| state.tags_conversation());
                let value = with_key(value, tagged.then_some(&error_key));
                match &output {
                    RpcOutput::Hosted(host) => {
                        if let Value::Object(wire) = value {
                            host.event(wire);
                        }
                    }
                    RpcOutput::Stdio(output) => {
                        if let Ok(line) = serialize_json_line(&value) {
                            let _ = output.write_raw_stdout(&line);
                        }
                    }
                }
            })),
            ..Default::default()
        });
    }

    fn command_slash_commands(session: &AgentSession) -> Vec<RpcSlashCommand> {
        let (prompts, skills, extensions) = session.with_resource_loader(|loader| {
            (
                loader.get_prompts().prompts,
                loader.get_skills().skills,
                loader.get_extensions().extensions.clone(),
            )
        });
        let mut commands = Vec::new();
        for command in session.extension_runner().get_registered_commands() {
            let path = command.command.extension_path.clone();
            let source_info = extensions
                .iter()
                .find(|extension| extension.path == path)
                .and_then(|extension| extension.source_info.clone())
                .unwrap_or_else(|| synthetic_extension_source(&path));
            commands.push(RpcSlashCommand {
                name: command.invocation_name,
                description: command.command.options.description.clone(),
                source: RpcSlashCommandSource::Extension,
                source_info,
            });
        }
        for template in prompts {
            commands.push(RpcSlashCommand {
                name: template.name,
                description: Some(template.description),
                source: RpcSlashCommandSource::Prompt,
                source_info: template.source_info,
            });
        }
        for skill in skills {
            commands.push(RpcSlashCommand {
                name: format!("skill:{}", skill.name),
                description: Some(skill.description),
                source: RpcSlashCommandSource::Skill,
                source_info: skill.source_info,
            });
        }
        commands
    }

    async fn handle_command(
        self: &Arc<Self>,
        request: &RpcRequest,
        session: AgentSession,
        key: Option<&ConversationKey>,
        accepted: Option<AcceptedConversation>,
        transition: Option<&mut ConversationTransition<'_>>,
    ) -> Result<Option<Value>, String> {
        let command = &request.arguments;
        let id = request.id.as_ref();
        let name = request.command.name();
        let kind = Some(&Value::from(name));
        match request.command {
            RpcCommand::Prompt => {
                let message = required_str(command, "message")?.to_owned();
                let images = optional_images(command)?;
                let streaming_behavior = match optional_str(command, "streamingBehavior")? {
                    None => None,
                    Some("steer") => Some(StreamingBehavior::Steer),
                    Some("followUp") => Some(StreamingBehavior::FollowUp),
                    Some(_) => {
                        return Err(
                            "Invalid RPC command: \"streamingBehavior\" must be \"steer\" or \"followUp\""
                                .to_owned(),
                        );
                    }
                };
                let preflight_succeeded = Arc::new(AtomicBool::new(false));
                let state = self.clone();
                let id = id.cloned();
                let host_id = request.host_id.clone();
                let key = key.cloned();
                let prompt = async move {
                    let active = ActiveCommand::begin(&state.active_commands);
                    let _accepted = accepted;
                    let flag = preflight_succeeded.clone();
                    let reporter = state.clone();
                    let reporter_id = id.clone();
                    let reporter_host_id = host_id.clone();
                    let reporter_key = key.clone();
                    let preflight_result: Arc<
                        dyn Fn(crate::core::agent_session::PromptDisposition) + Send + Sync,
                    > = Arc::new(move |disposition| {
                        flag.store(true, Ordering::SeqCst);
                        let response = success(
                            reporter_id.as_ref(),
                            "prompt",
                            Some(json!({"disposition": prompt_disposition_name(disposition)})),
                        );
                        reporter.respond(
                            reporter_host_id.as_deref(),
                            with_key(response, reporter_key.as_ref()),
                        );
                    });
                    let result = session
                        .prompt(
                            &message,
                            PromptOptions {
                                images,
                                streaming_behavior,
                                source: Some(InputSource::Rpc),
                                preflight_result: Some(preflight_result),
                                ..Default::default()
                            },
                        )
                        .await;
                    if let Err(message) = result
                        && !preflight_succeeded.load(Ordering::SeqCst)
                    {
                        state.respond(
                            host_id.as_deref(),
                            with_key(
                                failure(id.as_ref(), Some(&json!("prompt")), &message),
                                key.as_ref(),
                            ),
                        );
                    }
                    drop(active);
                    state.check_shutdown_requested();
                };
                if let Some(prompts) = &self.hosted_prompts {
                    if let Some(prompt) = poll_eager(prompt) {
                        let _ = prompts.send(prompt);
                    }
                } else {
                    spawn_eager(prompt);
                }
                Ok(None)
            }
            RpcCommand::Steer | RpcCommand::FollowUp => {
                let message = required_str(command, "message")?;
                let images = optional_images(command)?;
                let disposition = if request.command == RpcCommand::Steer {
                    session.steer(message, images, Some(InputSource::Rpc)).await
                } else {
                    session
                        .follow_up(message, images, Some(InputSource::Rpc))
                        .await
                }?;
                Ok(Some(success(
                    id,
                    name,
                    Some(json!({"disposition": queued_disposition_name(disposition)})),
                )))
            }
            RpcCommand::Abort => {
                session.abort().await;
                Ok(Some(success(id, "abort", None)))
            }
            RpcCommand::ClearQueue => {
                let (steering, follow_up) = session.clear_queue();
                Ok(Some(success(
                    id,
                    "clear_queue",
                    Some(json!({"steering": steering, "followUp": follow_up})),
                )))
            }
            RpcCommand::NewSession => {
                let parent =
                    optional_str(command, "parentSession")?.filter(|path| !path.is_empty());
                let options = parent.map(|parent| NewSessionOptions {
                    parent_session: Some(PathBuf::from(parent)),
                    ..Default::default()
                });
                let result = self
                    .runtime
                    .new_session_accepted(transition.expect("new_session transition"), options)
                    .await
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "new_session",
                    Some(json!({"cancelled": result.cancelled})),
                )))
            }
            RpcCommand::GetState => {
                let mut data = Value::Object(rpc_session_state(&session)?.into_wire_fields());
                if let Some(key) = key {
                    data["key"] = json!(key);
                }
                Ok(Some(success(id, "get_state", Some(data))))
            }
            RpcCommand::SetModel => {
                let provider = required_str(command, "provider")?;
                let model_id = required_str(command, "modelId")?;
                let models = session.model_runtime().lock().get_available_snapshot();
                let Some(model) = models
                    .into_iter()
                    .find(|model| model.provider == provider && model.id == model_id)
                else {
                    return Ok(Some(failure(
                        id,
                        kind,
                        &format!("Model not found: {provider}/{model_id}"),
                    )));
                };
                session.set_model(model.model.clone()).await?;
                Ok(Some(success(
                    id,
                    "set_model",
                    Some(configured_model_value(&model).map_err(session_error)?),
                )))
            }
            RpcCommand::CycleModel => {
                let result = session
                    .cycle_model(
                        crate::core::agent_session::CycleDirection::Forward,
                        ModelMutationOptions::default(),
                    )
                    .await?;
                let data = match result {
                    None => Value::Null,
                    Some(result) => json!({
                        "model": session_model_value(&session, &result.model).map_err(session_error)?,
                        "thinkingLevel": thinking_level_name(result.thinking_level),
                        "isScoped": result.is_scoped,
                    }),
                };
                Ok(Some(success(id, "cycle_model", Some(data))))
            }
            RpcCommand::GetAvailableModels => {
                let models = session.model_runtime().lock().get_available_snapshot();
                let models = models
                    .iter()
                    .map(|model| configured_model_value(model))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "get_available_models",
                    Some(json!({"models": models})),
                )))
            }
            RpcCommand::SetThinkingLevel => {
                if let Some(level) = command
                    .get("level")
                    .and_then(Value::as_str)
                    .and_then(parse_thinking_level)
                {
                    session.set_thinking_level(level);
                }
                Ok(Some(success(id, "set_thinking_level", None)))
            }
            RpcCommand::CycleThinkingLevel => {
                let data = match session.cycle_thinking_level(ModelMutationOptions::default()) {
                    None => Value::Null,
                    Some(level) => json!({"level": thinking_level_name(level)}),
                };
                Ok(Some(success(id, "cycle_thinking_level", Some(data))))
            }
            RpcCommand::GetAvailableThinkingLevels => {
                let levels = session.get_available_thinking_levels();
                Ok(Some(success(
                    id,
                    "get_available_thinking_levels",
                    Some(json!({"levels": level_names(&levels)})),
                )))
            }
            RpcCommand::SetSteeringMode | RpcCommand::SetFollowUpMode => {
                if let Some(mode) = command
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(parse_queue_mode)
                {
                    if request.command == RpcCommand::SetSteeringMode {
                        session.set_steering_mode(mode);
                    } else {
                        session.set_follow_up_mode(mode);
                    }
                }
                Ok(Some(success(id, name, None)))
            }
            RpcCommand::Compact => {
                let instructions = optional_str(command, "customInstructions")?;
                let result = session.compact(instructions).await?;
                let data = compaction_result_value(&result).map_err(session_error)?;
                Ok(Some(success(id, "compact", Some(data))))
            }
            RpcCommand::SetAutoCompaction => {
                session.set_auto_compaction_enabled(required_bool(command, "enabled")?);
                Ok(Some(success(id, "set_auto_compaction", None)))
            }
            RpcCommand::SetAutoRetry => {
                session.set_auto_retry_enabled(required_bool(command, "enabled")?);
                Ok(Some(success(id, "set_auto_retry", None)))
            }
            RpcCommand::AbortRetry => {
                session.abort_retry();
                Ok(Some(success(id, "abort_retry", None)))
            }
            RpcCommand::Bash => {
                let text = required_str(command, "command")?;
                let exclude = match command.get("excludeFromContext") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(flag)) => Some(*flag),
                    Some(_) => {
                        return Err(
                            "Invalid RPC command: \"excludeFromContext\" must be a boolean"
                                .to_owned(),
                        );
                    }
                };
                let cwd = session.session_manager().lock().get_cwd().to_owned();
                let event_result = session
                    .extension_runner()
                    .emit_user_bash(UserBashEvent {
                        command: text.to_owned(),
                        exclude_from_context: exclude.unwrap_or(false),
                        cwd,
                    })
                    .await?;
                let operations = match event_result {
                    Some(UserBashEventResult::Result(result)) => {
                        let result = executor_result(result);
                        session.record_bash_result(text, &result, exclude);
                        return Ok(Some(success(id, "bash", Some(bash_result_value(&result)))));
                    }
                    Some(UserBashEventResult::Operations(operations)) => {
                        Some(Arc::new(ExtensionOperations(operations)) as Arc<dyn BashOperations>)
                    }
                    None => None,
                };
                let result = session
                    .execute_bash(
                        text,
                        None,
                        ExecuteBashOptions {
                            exclude_from_context: exclude,
                            id: request
                                .host_id
                                .clone()
                                .or_else(|| id.and_then(|id| id.as_str().map(str::to_owned))),
                            operations,
                        },
                    )
                    .await?;
                Ok(Some(success(id, "bash", Some(bash_result_value(&result)))))
            }
            RpcCommand::AbortBash => {
                session.abort_bash();
                Ok(Some(success(id, "abort_bash", None)))
            }
            RpcCommand::GetSessionStats => {
                let stats = session.get_session_stats();
                let mut wire = Map::new();
                if let Some(file) = &stats.session_file {
                    wire.insert("sessionFile".into(), json!(file));
                }
                wire.insert("sessionId".into(), json!(stats.session_id));
                wire.insert("userMessages".into(), json!(stats.user_messages));
                wire.insert("assistantMessages".into(), json!(stats.assistant_messages));
                wire.insert("toolCalls".into(), json!(stats.tool_calls));
                wire.insert("toolResults".into(), json!(stats.tool_results));
                wire.insert("totalMessages".into(), json!(stats.total_messages));
                wire.insert(
                    "tokens".into(),
                    json!({
                        "input": stats.tokens.input,
                        "output": stats.tokens.output,
                        "cacheRead": stats.tokens.cache_read,
                        "cacheWrite": stats.tokens.cache_write,
                        "total": stats.tokens.total,
                    }),
                );
                wire.insert("cost".into(), json!(stats.cost));
                if let Some(usage) = &stats.context_usage {
                    let mut context = Map::new();
                    context.insert("tokens".into(), json!(usage.tokens));
                    context.insert("contextWindow".into(), json!(usage.context_window));
                    context.insert("percent".into(), json!(usage.percent));
                    wire.insert("contextUsage".into(), Value::Object(context));
                }
                Ok(Some(success(
                    id,
                    "get_session_stats",
                    Some(Value::Object(wire)),
                )))
            }
            RpcCommand::ExportHtml => {
                let output_path = command
                    .get("outputPath")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                let path = tokio::task::spawn_blocking(move || {
                    let _accepted = accepted;
                    session.export_to_html(output_path.as_deref(), None)
                })
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
                Ok(Some(success(
                    id,
                    "export_html",
                    Some(json!({"path": path.to_string_lossy()})),
                )))
            }
            RpcCommand::SwitchSession => {
                let path = required_str(command, "sessionPath")?;
                let result = self
                    .runtime
                    .switch_session_accepted(
                        transition.expect("switch_session transition"),
                        Path::new(path),
                        RuntimeSwitchSessionOptions::default(),
                    )
                    .await
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "switch_session",
                    Some(json!({"cancelled": result.cancelled})),
                )))
            }
            RpcCommand::Fork => {
                let entry_id = required_str(command, "entryId")?;
                let result = self
                    .runtime
                    .fork_accepted(transition.expect("fork transition"), entry_id, None)
                    .await
                    .map_err(session_error)?;
                let mut data = Map::new();
                if let Some(text) = result.selected_text {
                    data.insert("text".into(), json!(text));
                }
                data.insert("cancelled".into(), json!(result.cancelled));
                Ok(Some(success(id, "fork", Some(Value::Object(data)))))
            }
            RpcCommand::Clone => {
                let leaf_id = session
                    .session_manager()
                    .lock()
                    .get_leaf_id()
                    .map(str::to_owned);
                let Some(leaf_id) = leaf_id else {
                    return Ok(Some(failure(
                        id,
                        kind,
                        "Cannot clone session: no current entry selected",
                    )));
                };
                let result = self
                    .runtime
                    .fork_accepted(
                        transition.expect("clone transition"),
                        &leaf_id,
                        Some(ForkOptions {
                            position: Some(ForkPosition::At),
                            ..Default::default()
                        }),
                    )
                    .await
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "clone",
                    Some(json!({"cancelled": result.cancelled})),
                )))
            }
            RpcCommand::NavigateTree => {
                let target_id = required_str(command, "targetId")?;
                let options = SessionNavigateTreeOptions {
                    summarize: command
                        .get("summarize")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    custom_instructions: optional_str(command, "customInstructions")?
                        .map(str::to_owned),
                    replace_instructions: command
                        .get("replaceInstructions")
                        .and_then(Value::as_bool),
                    label: optional_str(command, "label")?.map(str::to_owned),
                };
                let result = self
                    .runtime
                    .navigate_tree_accepted(
                        transition.expect("navigate_tree transition"),
                        target_id,
                        options,
                        false,
                    )
                    .await?;
                Ok(Some(success(
                    id,
                    name,
                    Some(json!({
                        "cancelled": result.cancelled,
                        "aborted": result.aborted,
                        "editorText": result.editor_text,
                        "summaryEntry": result.summary_entry,
                    })),
                )))
            }
            RpcCommand::GetForkMessages => {
                let messages: Vec<Value> = session
                    .get_user_messages_for_forking()
                    .into_iter()
                    .map(|(entry_id, text)| json!({"entryId": entry_id, "text": text}))
                    .collect();
                Ok(Some(success(
                    id,
                    "get_fork_messages",
                    Some(json!({"messages": messages})),
                )))
            }
            RpcCommand::GetEntries => {
                let (mut entries, leaf_id) = {
                    let manager = session.session_manager().lock();
                    (
                        manager.get_entries(),
                        manager.get_leaf_id().map(str::to_owned),
                    )
                };
                if let Some(since) = command.get("since").filter(|since| !since.is_null()) {
                    let since = since.as_str().unwrap_or_default();
                    let Some(index) = entries.iter().position(|entry| entry["id"] == since) else {
                        return Ok(Some(failure(
                            id,
                            kind,
                            &format!("Entry not found: {since}"),
                        )));
                    };
                    entries.drain(..=index);
                }
                let entries: Vec<&Value> = entries.iter().map(|entry| &**entry).collect();
                Ok(Some(success(
                    id,
                    "get_entries",
                    Some(json!({"entries": entries, "leafId": leaf_id})),
                )))
            }
            RpcCommand::GetTree => {
                let (tree, leaf_id) = {
                    let manager = session.session_manager().lock();
                    (manager.get_tree(), manager.get_leaf_id().map(str::to_owned))
                };
                let tree: Vec<Value> = tree.iter().map(tree_node_value).collect();
                Ok(Some(success(
                    id,
                    "get_tree",
                    Some(json!({"tree": tree, "leafId": leaf_id})),
                )))
            }
            RpcCommand::GetLastAssistantText => {
                let mut data = Map::new();
                if let Some(text) = session.get_last_assistant_text() {
                    data.insert("text".into(), json!(text));
                }
                Ok(Some(success(
                    id,
                    "get_last_assistant_text",
                    Some(Value::Object(data)),
                )))
            }
            RpcCommand::SetSessionName => {
                let session_name = trim_js(required_str(command, "name")?);
                if session_name.is_empty() {
                    return Ok(Some(failure(id, kind, "Session name cannot be empty")));
                }
                if let Err(message) = session.try_set_session_name(session_name) {
                    return Ok(Some(failure(id, kind, &message)));
                }
                Ok(Some(success(id, "set_session_name", None)))
            }
            RpcCommand::GetMessages => {
                let messages = to_value(&session.messages())?;
                Ok(Some(success(
                    id,
                    "get_messages",
                    Some(json!({"messages": messages})),
                )))
            }
            RpcCommand::GetCommands => {
                let commands: Vec<Value> = Self::command_slash_commands(&session)
                    .iter()
                    .map(RpcSlashCommand::to_value)
                    .collect();
                Ok(Some(success(
                    id,
                    "get_commands",
                    Some(json!({"commands": commands})),
                )))
            }
            RpcCommand::ExtensionUiResponse => unreachable!(),
        }
    }

    async fn handle_input_line(self: Arc<Self>, line: String) {
        let parsed = match parse_js(&line) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.output.stdio_line(
                    &failure(
                        None,
                        Some(&json!("parse")),
                        &format!(
                            "Failed to parse command: {}",
                            json_parse_message(&line, &error)
                        ),
                    ),
                    &*self.process,
                );
                self.backpressure().await;
                return;
            }
        };

        let fields = match parsed {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        match RpcRequest::decode(fields) {
            Ok(request) => self.handle_request(request).await,
            Err(wire) => {
                self.output.stdio_line(&wire, &*self.process);
                self.backpressure().await;
            }
        }
    }

    async fn handle_request(self: Arc<Self>, request: RpcRequest) {
        let command = request.command;
        let scope = command.scope();
        if self.output.host().is_some()
            && !matches!(
                command,
                RpcCommand::ExtensionUiResponse | RpcCommand::GetMessages
            )
        {
            self.startup_finished.cancelled().await;
            if self.shutting_down.load(Ordering::SeqCst) {
                return;
            }
        }
        let id = request.id.as_ref();
        let kind = Value::from(command.name());
        let tagged = self.tags_conversation();
        let expected = match request
            .expected
            .as_ref()
            .filter(|value| tagged && !value.is_null())
            .map(ConversationKey::deserialize)
            .transpose()
        {
            Ok(expected) => expected,
            Err(_) => {
                let current = self.runtime.conversation_key();
                let wire = with_key(
                    conversation_failure(
                        id,
                        Some(&kind),
                        "stale_conversation",
                        "Invalid expected conversation key",
                        &current,
                    ),
                    Some(&current),
                );
                self.respond(request.host_id.as_deref(), wire);
                self.backpressure().await;
                return;
            }
        };

        if let Some(wait) = self
            .output
            .host()
            .and_then(|host| host.before_acceptance(&request))
        {
            wait.await;
        }

        #[cfg(test)]
        if let Ok((entered, release)) = BEFORE_RPC_ACCEPTANCE.try_with(Clone::clone) {
            entered.notify_one();
            release.notified().await;
        }

        if matches!(
            scope,
            CommandScope::ConversationWrite(WriteScope::UiResponse)
        ) {
            let mut answered = Ok(false);
            let result = self.runtime.accept_ui_response(expected.as_ref(), |key| {
                answered = self.answer_ui_request(key, &request);
            });
            match result {
                Ok(key) if tagged => {
                    let mut response = match answered {
                        Ok(false) if self.output.host().is_some() => {
                            let mut wire = failure(
                                id,
                                Some(&kind),
                                "The extension UI request has already been resolved",
                            );
                            wire["code"] = json!("already_resolved");
                            wire["data"] = json!({"requestId": request.arguments["requestId"]});
                            wire
                        }
                        Ok(_) => success(id, command.name(), None),
                        Err(error) => failure(id, Some(&kind), &error),
                    };
                    response["key"] = json!(key);
                    self.respond(request.host_id.as_deref(), response);
                }
                Ok(_) => {}
                Err(error) => {
                    let response = self.acceptance_failure(&request, expected.as_ref(), error);
                    self.respond(request.host_id.as_deref(), response);
                }
            }
            if tagged {
                self.backpressure().await;
            }
            return;
        }

        let active = ActiveCommand::begin(&self.active_commands);
        let handled = self
            .accept_and_handle(&request, scope, expected.as_ref(), tagged)
            .await;
        tokio::task::yield_now().await;
        drop(active);
        if let Some(response) = handled {
            self.respond(request.host_id.as_deref(), response);
            self.backpressure().await;
        }
        self.check_shutdown_requested();
    }

    async fn accept_and_handle(
        self: &Arc<Self>,
        request: &RpcRequest,
        scope: CommandScope,
        expected: Option<&ConversationKey>,
        tagged: bool,
    ) -> Option<Value> {
        let command = request.command;
        if command == RpcCommand::GetMessages
            && let Some(host) = self.output.host()
        {
            let snapshot = {
                let mut pending = self.questions.pending.lock();
                self.resolve_ui_requests(
                    &mut pending,
                    |request| self.questions.is_expired(request),
                    RpcUiResolution::Expired,
                );
                host.snapshot()
            };
            if let Some(wait) = host.before_snapshot_response() {
                wait.await;
            }
            let key = json!(snapshot.key);
            let mut response = success(request.id.as_ref(), command.name(), None);
            response["key"] = key;
            response["data"] = snapshot.into_value();
            return Some(response);
        }

        let mut accepted = None;
        let mut transition = None;
        let (session, key) = match scope {
            CommandScope::ConversationWrite(WriteScope::Mutation) => {
                let prompt = (command == RpcCommand::Prompt)
                    .then(|| request.arguments.get("message").and_then(Value::as_str))
                    .flatten();
                match self.runtime.accept_command(expected, prompt) {
                    Ok(work) => {
                        let snapshot = (work.session.clone(), work.key.clone());
                        accepted = Some(work);
                        snapshot
                    }
                    Err(error) => {
                        return Some(self.acceptance_failure(request, expected, error));
                    }
                }
            }
            CommandScope::ConversationWrite(WriteScope::Transition(reason)) => {
                match self.runtime.begin_transition(expected, reason, true) {
                    Ok(reservation) => {
                        let snapshot = (reservation.session.clone(), reservation.key.clone());
                        transition = Some(reservation);
                        snapshot
                    }
                    Err(error) => {
                        return Some(self.acceptance_failure(request, expected, error));
                    }
                }
            }
            CommandScope::ConversationWrite(WriteScope::UiResponse) => unreachable!(),
            CommandScope::ConversationRead => {
                let (session, key, _) = self.runtime.conversation();
                (session, key)
            }
        };
        let response_key = tagged.then_some(&key);
        let _bash_work = if command == RpcCommand::Bash && self.output.host().is_some() {
            accepted.take()
        } else {
            None
        };
        let result = self
            .handle_command(
                request,
                session.clone(),
                response_key,
                accepted,
                transition.as_mut(),
            )
            .await;
        let (mut response, succeeded) = match result {
            Ok(response) => (response?, true),
            Err(message) => (
                failure(request.id.as_ref(), Some(&command.name().into()), &message),
                false,
            ),
        };
        if tagged && let Some(transition) = transition {
            response["data"]["current"] = json!(transition.current);
        }
        if let Some(host) = self.output.host()
            && let Some(key) = response_key
            && succeeded
        {
            if command == RpcCommand::Bash && !session.is_streaming() {
                host.bash_history(key, &session);
            } else if let Some(patch) = command_state_patch(command, &session) {
                host.state_changed(key, patch);
            }
        }
        Some(with_key(response, response_key))
    }

    fn acceptance_failure(
        &self,
        request: &RpcRequest,
        expected: Option<&ConversationKey>,
        error: AgentSessionRuntimeError,
    ) -> Value {
        if !self.tags_conversation() {
            return failure(
                request.id.as_ref(),
                Some(&request.command.name().into()),
                &error.to_string(),
            );
        }
        let (code, message, current) = match &error {
            AgentSessionRuntimeError::StaleConversation { current } => {
                let (code, message) =
                    if expected.is_none() && self.runtime.requires_expected_conversation() {
                        (
                            "missing_expected",
                            "This command requires an expected conversation key".to_owned(),
                        )
                    } else {
                        ("stale_conversation", error.to_string())
                    };
                (code, message, current)
            }
            _ => {
                return with_key(
                    failure(
                        request.id.as_ref(),
                        Some(&request.command.name().into()),
                        &error.to_string(),
                    ),
                    expected,
                );
            }
        };
        with_key(
            conversation_failure(
                request.id.as_ref(),
                Some(&request.command.name().into()),
                code,
                &message,
                current,
            ),
            expected.or(Some(current)),
        )
    }
}

fn synthetic_extension_source(path: &Path) -> SourceInfo {
    create_synthetic_source_info(
        path,
        SyntheticSourceOptions {
            source: get_synthetic_path_source(path).unwrap_or_else(|| "local".to_owned()),
            base_dir: if is_synthetic_path(path) {
                None
            } else {
                path.parent().map(Path::to_owned)
            },
            ..SyntheticSourceOptions::default()
        },
    )
}

fn tree_node_value(node: &crate::core::session_manager::SessionTreeNode) -> Value {
    let mut wire = Map::new();
    wire.insert("entry".into(), (*node.entry).clone());
    wire.insert(
        "children".into(),
        Value::Array(node.children.iter().map(tree_node_value).collect()),
    );
    if let Some(label) = &node.label {
        wire.insert("label".into(), json!(label));
    }
    if let Some(timestamp) = &node.label_timestamp {
        wire.insert("labelTimestamp".into(), json!(timestamp));
    }
    Value::Object(wire)
}

/// Run in RPC mode. Reads JSON commands from the input and writes events and responses to the
/// output. Resolves with the exit code once shutdown has called `process.exit`.
pub async fn run_rpc_mode(runtime_host: &AgentSessionRuntime, io: RpcModeIo) -> i32 {
    run_rpc(
        runtime_host,
        RpcOutput::Stdio(io.output),
        io.process,
        RpcInput::Stdio(io.input),
        RpcQuestionSources::default(),
    )
    .await
}

pub async fn run_hosted_rpc_mode(
    runtime_host: &AgentSessionRuntime,
    process: Arc<dyn PrintModeProcess>,
    input: mpsc::UnboundedReceiver<RpcRequest>,
    host: Arc<dyn HostedRpc>,
) -> i32 {
    run_hosted_rpc_mode_with_question_sources(
        runtime_host,
        process,
        input,
        host,
        RpcQuestionSources::default(),
    )
    .await
}

pub async fn run_hosted_rpc_mode_with_question_sources(
    runtime_host: &AgentSessionRuntime,
    process: Arc<dyn PrintModeProcess>,
    input: mpsc::UnboundedReceiver<RpcRequest>,
    host: Arc<dyn HostedRpc>,
    question_sources: RpcQuestionSources,
) -> i32 {
    run_rpc(
        runtime_host,
        RpcOutput::Hosted(host),
        process,
        RpcInput::Hosted(input),
        question_sources,
    )
    .await
}

enum RpcInput {
    Stdio(Box<dyn AsyncRead + Send + Unpin>),
    Hosted(mpsc::UnboundedReceiver<RpcRequest>),
}

async fn run_rpc(
    runtime_host: &AgentSessionRuntime,
    output: RpcOutput,
    process: Arc<dyn PrintModeProcess>,
    input: RpcInput,
    question_sources: RpcQuestionSources,
) -> i32 {
    if let RpcOutput::Stdio(output) = &output {
        output.take_over_stdout();
    }
    let (finished, mut finished_receiver) = oneshot::channel();
    let (hosted_prompts, mut prompt_tasks) = mpsc::unbounded_channel();
    let hosted_prompts = output.host().is_some().then_some(hosted_prompts);
    let state = RpcState::new(
        runtime_host.clone(),
        output,
        process,
        Some(finished),
        question_sources,
        hosted_prompts,
    );

    let weak = Arc::downgrade(&state);
    runtime_host.set_rebind_session(Some(Arc::new(move |session| {
        let state = weak.upgrade();
        if let Some(state) = &state {
            let (_, key, cancelled) = state.runtime.conversation();
            state.bind_conversation(&session, &key, &cancelled);
        }
        Box::pin(async move {
            let Some(state) = state else { return };
            session.start_bound_extensions().await;
            let diagnostics = state.runtime.take_unreported_diagnostics();
            match &state.output {
                RpcOutput::Hosted(host) => {
                    for diagnostic in &diagnostics {
                        host.runtime_diagnostic(diagnostic);
                    }
                }
                RpcOutput::Stdio(output) => {
                    let _ = write_diagnostics_to_stderr(output, &diagnostics);
                }
            }
        })
    })));

    let weak = Arc::downgrade(&state);
    runtime_host.set_conversation_changed_listener(Some(Arc::new(
        move |change, session, cancelled| {
            let Some(state) = weak.upgrade() else { return };
            if let Some(host) = state.output.host() {
                let mut pending = state.questions.pending.lock();
                state.resolve_ui_requests(
                    &mut pending,
                    |request| request.question.key == change.previous,
                    RpcUiResolution::Superseded,
                );
                host.conversation_changed(change, session);
            } else if state.tags_conversation() {
                let mut event = json!(change);
                event["type"] = json!("conversation_changed");
                state.output.stdio_line(&event, &*state.process);
            }
            if matches!(change.reason, ConversationChangeReason::NavigateTree) {
                state.bind_conversation(session, &change.current, cancelled);
            }
        },
    )));
    let (session, key, cancelled) = runtime_host.conversation();
    state.bind_conversation(&session, &key, &cancelled);
    if state.output.host().is_none() {
        session.start_bound_extensions().await;
    }
    state.register_signal_handlers();

    let reader_state = state.clone();
    let mut input_tasks = JoinSet::new();
    let task = input_tasks.spawn(async move {
        match input {
            RpcInput::Stdio(input) => {
                let mut lines = JsonlLines::new(input);
                loop {
                    match lines.next_event().await {
                        JsonlEvent::Line(line) => {
                            spawn_eager(reader_state.clone().handle_input_line(line));
                        }
                        JsonlEvent::End(last) => {
                            spawn_eager(reader_state.clone().shutdown(0, None));
                            if let Some(line) = last {
                                spawn_eager(reader_state.clone().handle_input_line(line));
                            }
                            break;
                        }
                    }
                }
            }
            RpcInput::Hosted(mut input) => {
                let mut commands = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        result = commands.join_next(), if !commands.is_empty() => {
                            if let Some(Err(error)) = result && error.is_panic() {
                                std::panic::resume_unwind(error.into_panic());
                            }
                        }
                        request = input.recv() => {
                            let Some(request) = request else {
                                break;
                            };
                            if let Some(command) = poll_eager(reader_state.clone().handle_request(request)) {
                                commands.spawn(command);
                            }
                        }
                    }
                }
                spawn_eager(reader_state.shutdown(0, None));
            }
        }
    });
    *state.input_task.lock() = Some(task);
    let task_panicked = async {
        let mut prompts = JoinSet::new();
        loop {
            let result = tokio::select! {
                result = input_tasks.join_next(), if !input_tasks.is_empty() => result,
                result = prompts.join_next(), if !prompts.is_empty() => result,
                Some(prompt) = prompt_tasks.recv() => {
                    prompts.spawn(prompt);
                    continue;
                }
                else => std::future::pending().await,
            };
            if let Some(Err(error)) = result
                && error.is_panic()
            {
                std::panic::resume_unwind(error.into_panic());
            }
        }
    };
    tokio::pin!(task_panicked);
    if state.output.host().is_some() {
        tokio::select! {
            () = session.start_bound_extensions() => {}
            code = &mut finished_receiver => return code.unwrap_or(0),
            () = &mut task_panicked => unreachable!(),
        }
    }
    state.input_ready.store(true, Ordering::SeqCst);
    state.startup_finished.cancel();
    state.check_shutdown_requested();

    tokio::select! {
        code = finished_receiver => code.unwrap_or(0),
        () = &mut task_panicked, if state.output.host().is_some() => unreachable!(),
    }
}

fn command_state_patch(command: RpcCommand, session: &AgentSession) -> Option<RpcStatePatch> {
    let patch: fn(RpcSessionState) -> RpcStatePatch = match command {
        RpcCommand::SetSteeringMode => |state| RpcStatePatch::SteeringMode(state.steering_mode),
        RpcCommand::SetFollowUpMode => |state| RpcStatePatch::FollowUpMode(state.follow_up_mode),
        RpcCommand::SetAutoCompaction => {
            |state| RpcStatePatch::AutoCompaction(state.auto_compaction_enabled)
        }
        _ => return None,
    };
    rpc_session_state(session).ok().map(patch)
}

pub fn rpc_session_state(session: &AgentSession) -> Result<RpcSessionState, String> {
    let model = session.model();
    Ok(RpcSessionState {
        model: model
            .as_deref()
            .map(|model| session_model_value(session, model))
            .transpose()
            .map_err(session_error)?,
        thinking_level: session.thinking_level(),
        is_streaming: session.is_streaming(),
        is_compacting: session.is_compacting(),
        steering_mode: session.steering_mode(),
        follow_up_mode: session.follow_up_mode(),
        session_file: session.session_file(),
        session_id: session.session_id(),
        session_name: session.session_name(),
        auto_compaction_enabled: session.auto_compaction_enabled(),
        message_count: session.message_count(),
        pending_message_count: session.pending_message_count(),
    })
}

fn session_model_value(
    session: &AgentSession,
    model: &pixy_ai::types::Model,
) -> serde_json::Result<Value> {
    let configured = session
        .model_runtime()
        .lock()
        .get_model(&model.provider, &model.id);
    match configured {
        Some(configured) => configured_model_value(&configured),
        None => model_value(model),
    }
}

#[cfg(test)]
mod tests {
    use std::{io, panic::AssertUnwindSafe};

    use super::*;
    use crate::core::{
        agent_session_runtime::{
            AgentSessionRuntimeServices, CreateAgentSessionRuntimeFactory,
            CreateAgentSessionRuntimeOptions, CreateAgentSessionRuntimeResult,
            create_agent_session_runtime,
        },
        output_guard::OutputSink,
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{SessionManager, share_session},
    };
    use futures::FutureExt;

    #[derive(Default)]
    struct RpcTestOutput(Mutex<Vec<Value>>);

    impl OutputSink for RpcTestOutput {
        fn write_stdout(&self, text: &str) -> io::Result<()> {
            self.0.lock().push(serde_json::from_str(text)?);
            Ok(())
        }

        fn write_stderr(&self, _text: &str) -> io::Result<()> {
            Ok(())
        }

        fn flush_stdout(&self) -> io::Result<()> {
            Ok(())
        }
    }

    impl PrintModeProcess for RpcTestOutput {
        fn on_signal(
            &self,
            _signal: ShutdownSignal,
            _handler: Arc<dyn Fn() + Send + Sync>,
        ) -> Box<dyn FnOnce() + Send> {
            Box::new(|| {})
        }

        fn exit(&self, code: i32) {
            panic!("unexpected exit {code}");
        }

        fn kill_tracked_detached_children(&self) {}
    }

    #[tokio::test]
    async fn a_panicking_command_releases_its_active_slot() {
        let active_commands = AtomicUsize::new(0);
        let command = poll_eager(async {
            let _active = ActiveCommand::begin(&active_commands);
            tokio::task::yield_now().await;
            panic!("command panicked");
        })
        .unwrap();
        assert_eq!(active_commands.load(Ordering::SeqCst), 1);
        assert!(AssertUnwindSafe(command).catch_unwind().await.is_err());
        assert_eq!(active_commands.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn rpc_rechecks_the_key_after_a_line_enters_the_input_loop() {
        let dir = tempfile::tempdir().unwrap();
        let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
        let factory: CreateAgentSessionRuntimeFactory = Arc::new({
            let environment = environment.clone();
            move |options| {
                let environment = environment.clone();
                Box::pin(async move {
                    let created = create_agent_session(
                        &environment,
                        CreateAgentSessionOptions {
                            cwd: Some(options.cwd.clone()),
                            agent_dir: Some(options.agent_dir.clone()),
                            session_manager: Some(options.session_manager),
                            session_start_event: options.session_start_event,
                            ..Default::default()
                        },
                    )
                    .await?;
                    Ok(CreateAgentSessionRuntimeResult {
                        session: created.session,
                        model_fallback_message: created.model_fallback_message,
                        services: AgentSessionRuntimeServices {
                            cwd: options.cwd,
                            agent_dir: options.agent_dir,
                        },
                        diagnostics: Vec::new(),
                    })
                })
            }
        });
        let manager =
            SessionManager::in_memory(&environment, Default::default(), Vec::new()).unwrap();
        let runtime = create_agent_session_runtime(
            environment,
            factory,
            CreateAgentSessionRuntimeOptions {
                cwd: dir.path().to_owned(),
                agent_dir: dir.path().join("agent"),
                session_manager: share_session(manager),
                session_start_event: None,
                project_trust_context: None,
            },
        )
        .await
        .unwrap();
        runtime.set_require_expected_conversation(true);
        let first = runtime.conversation_key();
        let output = Arc::new(RpcTestOutput::default());
        let guard = OutputGuard::new(output.clone());
        guard.take_over_stdout();
        let state = RpcState::new(
            runtime.clone(),
            RpcOutput::Stdio(guard),
            output.clone(),
            None,
            RpcQuestionSources::default(),
            None,
        );

        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let prompt = tokio::spawn(
            BEFORE_RPC_ACCEPTANCE.scope(
                (entered.clone(), release.clone()),
                state.clone().handle_input_line(
                    json!({
                        "type": "prompt", "id": "delayed", "message": "old", "expected": first
                    })
                    .to_string(),
                ),
            ),
        );
        entered.notified().await;

        state
            .clone()
            .handle_input_line(
                json!({
                    "type": "new_session", "id": "switch", "expected": first
                })
                .to_string(),
            )
            .await;
        let second = runtime.conversation_key();
        assert_eq!(second.generation, 2);

        release.notify_one();
        prompt.await.unwrap();
        let output = output.0.lock();
        let delayed = output
            .iter()
            .find(|value| value["id"] == "delayed")
            .unwrap();
        assert_eq!(delayed["success"], false);
        assert!(delayed["error"].is_string());
        assert_eq!(delayed["code"], "stale_conversation");
        assert_eq!(delayed["data"]["current"], json!(second));
        assert!(runtime.session().messages().is_empty());
        assert_eq!(runtime.session().pending_message_count(), 0);
    }
}
