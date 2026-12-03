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
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Context,
};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::AgentListener;
use pixy_ai::types::{ImageContent, ThinkingLevel};
use serde_json::{Map, Value, json};
use tokio::{io::AsyncRead, sync::oneshot, task::AbortHandle};
use uuid::Uuid;

use crate::{
    core::{
        agent_session::{
            AgentSession, AgentSessionEvent, ExecuteBashOptions, ExtensionBindings,
            ModelMutationOptions, NavigateTreeOptions as SessionNavigateTreeOptions, PromptOptions,
            ReloadOptions, parse_thinking_level, thinking_level_name,
        },
        agent_session_runtime::{AgentSessionRuntime, RuntimeSwitchSessionOptions},
        bash_executor::BashResult,
        extensions::{
            BashOperations as ExtensionBashOperations, BashRequest, DialogOptions,
            ExtensionCommandContextActions, ExtensionError, ExtensionFuture, ExtensionMode,
            ExtensionResult, ExtensionUIContext, ForkOptions, ForkPosition, InputSource,
            NavigateTreeOptions, NewSessionOptions, NotificationLevel, SessionChange,
            StreamingBehavior, SwitchSessionOptions, ThemeSelection, UiRequest, UiResponse,
            UiUpdate, UserBashEvent, UserBashEventResult, WidgetContent, WidgetPlacement,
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
        json_event::{compaction_result_value, stringify_json_event},
        print_mode::{PrintModeProcess, ShutdownSignal},
        rpc::{
            jsonl::{JsonlEvent, JsonlLines, serialize_json_line},
            rpc_types::{
                RpcSessionState, RpcSlashCommand, RpcSlashCommandSource, configured_model_value,
                model_value, parse_queue_mode, prompt_disposition_name, queued_disposition_name,
            },
        },
    },
    utils::{json::parse_js, text::trim_js},
};

pub struct RpcModeIo {
    pub output: OutputGuard,
    pub process: Arc<dyn PrintModeProcess>,
    pub input: Box<dyn AsyncRead + Send + Unpin>,
}

type Unsubscribe = Box<dyn Fn() + Send + Sync>;
type PendingRequests = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

fn spawn_eager(future: impl Future<Output = ()> + Send + 'static) {
    let mut future = Box::pin(future);
    let waker = futures::task::noop_waker();
    let mut context = Context::from_waker(&waker);
    if future.as_mut().poll(&mut context).is_pending() {
        tokio::spawn(future);
    }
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

struct PendingGuard {
    pending: PendingRequests,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.lock().remove(&self.id);
    }
}

struct RpcUi {
    output: OutputGuard,
    process: Arc<dyn PrintModeProcess>,
    pending: PendingRequests,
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
        match serialize_json_line(&value) {
            Ok(line) => {
                if self.output.write_raw_stdout(&line).is_err() {
                    self.process.exit(1);
                }
            }
            Err(error) => {
                let _ = self.output.write_stderr_line(&error.to_string());
            }
        }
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
        let id = Uuid::new_v4().to_string();
        self.emit(self.request(&id, fields));
    }

    async fn dialog(
        &self,
        options: &DialogOptions,
        fields: Vec<(&str, Option<Value>)>,
    ) -> Option<Value> {
        if dialog_cancelled(options) {
            return None;
        }
        let id = Uuid::new_v4().to_string();
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().insert(id.clone(), sender);
        let _guard = PendingGuard {
            pending: self.pending.clone(),
            id: id.clone(),
        };
        self.emit(self.request(&id, fields));
        let timeout = options.timeout.filter(|timeout| !timeout.is_zero());
        let expired = async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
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
            if self.output.flush_raw_stdout().await.is_ok() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            answer = receiver => answer.ok(),
            () = expired => None,
            () = cancelled => None,
            () = write_failed => None,
        }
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
                            vec![
                                ("method", Some(json!("select"))),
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
                            vec![
                                ("method", Some(json!("confirm"))),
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
                            vec![
                                ("method", Some(json!("input"))),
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
                            vec![
                                ("method", Some(json!("editor"))),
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

struct RpcState {
    runtime: AgentSessionRuntime,
    output: OutputGuard,
    process: Arc<dyn PrintModeProcess>,
    session: Mutex<AgentSession>,
    unsubscribe: Mutex<Option<Unsubscribe>>,
    unsubscribe_backpressure: Mutex<Option<Unsubscribe>>,
    pending: PendingRequests,
    shutdown_requested: AtomicBool,
    shutting_down: AtomicBool,
    input_ready: AtomicBool,
    active_commands: AtomicUsize,
    signal_count: AtomicUsize,
    input_task: Mutex<Option<AbortHandle>>,
    finished: Mutex<Option<oneshot::Sender<i32>>>,
}

fn session_error(error: impl ToString) -> String {
    error.to_string()
}

impl RpcState {
    fn session(&self) -> AgentSession {
        self.session.lock().clone()
    }

    fn output(&self, value: &Value) {
        match serialize_json_line(value) {
            Ok(line) => {
                if self.output.write_raw_stdout(&line).is_err() {
                    self.process.exit(1);
                }
            }
            Err(error) => {
                let _ = self.output.write_stderr_line(&error.to_string());
            }
        }
    }

    fn write_event(&self, event: &AgentSessionEvent) {
        match stringify_json_event(event) {
            Ok(line) => {
                if self.output.write_raw_stdout(&format!("{line}\n")).is_err() {
                    self.process.exit(1);
                }
            }
            Err(error) => {
                let _ = self.output.write_stderr_line(&error.to_string());
            }
        }
    }

    async fn backpressure(&self) {
        let _ = self.output.wait_for_raw_stdout_backpressure().await;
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
            || !self.session().is_idle()
        {
            return;
        }
        spawn_eager(self.clone().shutdown(0, None));
    }

    /// Disposes the runtime and exits. Runs once; later calls (stdin EOF after a signal) do nothing.
    async fn shutdown(self: Arc<Self>, exit_code: i32, signal: Option<ShutdownSignal>) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.unsubscribe_all();
        self.runtime.dispose().await;
        if let Some(task) = self.input_task.lock().take() {
            task.abort();
        }
        let mut exit_code = exit_code;
        if signal == Some(ShutdownSignal::Sigterm) {
            let _ = self.output.drain_raw_stdout_now();
        } else if self.output.flush_raw_stdout().await.is_err() && exit_code == 0 {
            exit_code = 1;
        }
        self.process.kill_tracked_detached_children();
        self.runtime.set_rebind_session(None);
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

    fn command_context_actions(self: &Arc<Self>) -> ExtensionCommandContextActions {
        let weak = Arc::downgrade(self);
        let runtime_of = move |weak: &Weak<Self>| weak.upgrade().map(|state| state.runtime.clone());

        let state = weak.clone();
        let wait_for_idle = Arc::new(move |(): ()| {
            let session = state.upgrade().map(|state| state.session());
            Box::pin(async move {
                if let Some(session) = session {
                    session.wait_for_idle().await;
                }
            }) as BoxFuture<'static, ()>
        });

        let state = weak.clone();
        let new_session = Arc::new(move |options: Option<NewSessionOptions>| {
            let runtime = runtime_of(&state);
            Box::pin(async move {
                let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                runtime.new_session(options).await.map_err(session_error)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = weak.clone();
        let fork = Arc::new(move |(entry_id, options): (String, Option<ForkOptions>)| {
            let runtime = runtime_of(&state);
            Box::pin(async move {
                let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                runtime
                    .fork(&entry_id, options)
                    .await
                    .map(|result| SessionChange {
                        cancelled: result.cancelled,
                    })
                    .map_err(session_error)
            }) as BoxFuture<'static, Result<SessionChange, String>>
        });

        let state = weak.clone();
        let navigate_tree = Arc::new(
            move |(target_id, options): (String, Option<NavigateTreeOptions>)| {
                let session = state.upgrade().map(|state| state.session());
                Box::pin(async move {
                    let session = session.ok_or_else(|| "RPC mode stopped".to_owned())?;
                    let options = options.unwrap_or_default();
                    session
                        .navigate_tree(
                            &target_id,
                            SessionNavigateTreeOptions {
                                summarize: options.summarize.unwrap_or(false),
                                custom_instructions: options.custom_instructions,
                                replace_instructions: options.replace_instructions,
                                label: options.label,
                            },
                        )
                        .await
                        .map(|result| SessionChange {
                            cancelled: result.cancelled,
                        })
                }) as BoxFuture<'static, Result<SessionChange, String>>
            },
        );

        let state = weak.clone();
        let switch_session = Arc::new(
            move |(session_path, options): (PathBuf, Option<SwitchSessionOptions>)| {
                let runtime = runtime_of(&state);
                Box::pin(async move {
                    let runtime = runtime.ok_or_else(|| "RPC mode stopped".to_owned())?;
                    runtime
                        .switch_session(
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
        let reload = Arc::new(move |(): ()| {
            let session = state.upgrade().map(|state| state.session());
            Box::pin(async move {
                let session = session.ok_or_else(|| "RPC mode stopped".to_owned())?;
                session.reload(ReloadOptions::default()).await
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

    async fn rebind_session(self: &Arc<Self>) {
        let session = self.runtime.session();
        *self.session.lock() = session.clone();
        self.unsubscribe_all();
        let weak = Arc::downgrade(self);
        let unsubscribe = session.subscribe(move |event| {
            let Some(state) = weak.upgrade() else { return };
            state.write_event(event);
            if matches!(event, AgentSessionEvent::AgentSettled { .. }) {
                state.check_shutdown_requested();
            }
        });
        *self.unsubscribe.lock() = Some(unsubscribe);
        let output = self.output.clone();
        let listener: AgentListener = Arc::new(move |_| {
            let output = output.clone();
            Box::pin(async move {
                let _ = output.wait_for_raw_stdout_backpressure().await;
                Ok(())
            })
        });
        *self.unsubscribe_backpressure.lock() = Some(Box::new(session.agent().subscribe(listener)));

        let ui: Arc<dyn ExtensionUIContext> = Arc::new(RpcUi {
            output: self.output.clone(),
            process: self.process.clone(),
            pending: self.pending.clone(),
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
        session
            .bind_extensions(ExtensionBindings {
                ui_context: Some(ui),
                mode: Some(ExtensionMode::Rpc),
                command_context_actions: Some(self.command_context_actions()),
                shutdown_handler: Some(shutdown_handler),
                on_error: Some(Arc::new(move |error: &ExtensionError| {
                    let value = json!({
                        "type": "extension_error",
                        "extensionPath": error.extension_path.to_string_lossy(),
                        "event": error.event,
                        "error": error.error,
                    });
                    if let Ok(line) = serialize_json_line(&value) {
                        let _ = output.write_raw_stdout(&line);
                    }
                })),
                ..Default::default()
            })
            .await;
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
        command: &Map<String, Value>,
    ) -> Result<Option<Value>, String> {
        let id = command.get("id");
        let session = self.session();
        let kind = command.get("type");
        let name = match kind {
            Some(Value::String(name)) => name.as_str(),
            _ => "",
        };
        match name {
            "prompt" => {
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
                self.active_commands.fetch_add(1, Ordering::SeqCst);
                let state = self.clone();
                let id = id.cloned();
                spawn_eager(async move {
                    let flag = preflight_succeeded.clone();
                    let reporter = state.clone();
                    let reporter_id = id.clone();
                    let preflight_result: Arc<
                        dyn Fn(crate::core::agent_session::PromptDisposition) + Send + Sync,
                    > = Arc::new(move |disposition| {
                        flag.store(true, Ordering::SeqCst);
                        reporter.output(&success(
                            reporter_id.as_ref(),
                            "prompt",
                            Some(json!({"disposition": prompt_disposition_name(disposition)})),
                        ));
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
                        state.output(&failure(id.as_ref(), Some(&json!("prompt")), &message));
                    }
                    state.active_commands.fetch_sub(1, Ordering::SeqCst);
                    state.check_shutdown_requested();
                });
                Ok(None)
            }
            "steer" | "follow_up" => {
                let message = required_str(command, "message")?;
                let images = optional_images(command)?;
                let disposition = if name == "steer" {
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
            "abort" => {
                session.abort().await;
                Ok(Some(success(id, "abort", None)))
            }
            "clear_queue" => {
                let (steering, follow_up) = session.clear_queue();
                Ok(Some(success(
                    id,
                    "clear_queue",
                    Some(json!({"steering": steering, "followUp": follow_up})),
                )))
            }
            "new_session" => {
                let parent =
                    optional_str(command, "parentSession")?.filter(|path| !path.is_empty());
                let options = parent.map(|parent| NewSessionOptions {
                    parent_session: Some(PathBuf::from(parent)),
                    ..Default::default()
                });
                let result = self
                    .runtime
                    .new_session(options)
                    .await
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "new_session",
                    Some(json!({"cancelled": result.cancelled})),
                )))
            }
            "get_state" => {
                let model = session.model();
                let state = RpcSessionState {
                    model: model
                        .as_deref()
                        .map(|model| session_model_value(&session, model))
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
                    message_count: session.messages().len(),
                    pending_message_count: session.pending_message_count(),
                };
                Ok(Some(success(id, "get_state", Some(state.to_value()))))
            }
            "set_model" => {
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
            "cycle_model" => {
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
            "get_available_models" => {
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
            "set_thinking_level" => {
                if let Some(level) = command
                    .get("level")
                    .and_then(Value::as_str)
                    .and_then(parse_thinking_level)
                {
                    session.set_thinking_level(level);
                }
                Ok(Some(success(id, "set_thinking_level", None)))
            }
            "cycle_thinking_level" => {
                let data = match session.cycle_thinking_level(ModelMutationOptions::default()) {
                    None => Value::Null,
                    Some(level) => json!({"level": thinking_level_name(level)}),
                };
                Ok(Some(success(id, "cycle_thinking_level", Some(data))))
            }
            "get_available_thinking_levels" => {
                let levels = session.get_available_thinking_levels();
                Ok(Some(success(
                    id,
                    "get_available_thinking_levels",
                    Some(json!({"levels": level_names(&levels)})),
                )))
            }
            "set_steering_mode" | "set_follow_up_mode" => {
                if let Some(mode) = command
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(parse_queue_mode)
                {
                    if name == "set_steering_mode" {
                        session.set_steering_mode(mode);
                    } else {
                        session.set_follow_up_mode(mode);
                    }
                }
                Ok(Some(success(id, name, None)))
            }
            "compact" => {
                let instructions = optional_str(command, "customInstructions")?;
                let result = session.compact(instructions).await?;
                let data = compaction_result_value(&result).map_err(session_error)?;
                Ok(Some(success(id, "compact", Some(data))))
            }
            "set_auto_compaction" => {
                session.set_auto_compaction_enabled(required_bool(command, "enabled")?);
                Ok(Some(success(id, "set_auto_compaction", None)))
            }
            "set_auto_retry" => {
                session.set_auto_retry_enabled(required_bool(command, "enabled")?);
                Ok(Some(success(id, "set_auto_retry", None)))
            }
            "abort_retry" => {
                session.abort_retry();
                Ok(Some(success(id, "abort_retry", None)))
            }
            "bash" => {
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
                            id: id.and_then(|id| id.as_str().map(str::to_owned)),
                            operations,
                        },
                    )
                    .await?;
                Ok(Some(success(id, "bash", Some(bash_result_value(&result)))))
            }
            "abort_bash" => {
                session.abort_bash();
                Ok(Some(success(id, "abort_bash", None)))
            }
            "get_session_stats" => {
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
            "export_html" => {
                let output_path = command
                    .get("outputPath")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                let session = self.runtime.session();
                let path = tokio::task::spawn_blocking(move || {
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
            "switch_session" => {
                let path = required_str(command, "sessionPath")?;
                let result = self
                    .runtime
                    .switch_session(Path::new(path), RuntimeSwitchSessionOptions::default())
                    .await
                    .map_err(session_error)?;
                Ok(Some(success(
                    id,
                    "switch_session",
                    Some(json!({"cancelled": result.cancelled})),
                )))
            }
            "fork" => {
                let entry_id = required_str(command, "entryId")?;
                let result = self
                    .runtime
                    .fork(entry_id, None)
                    .await
                    .map_err(session_error)?;
                let mut data = Map::new();
                if let Some(text) = result.selected_text {
                    data.insert("text".into(), json!(text));
                }
                data.insert("cancelled".into(), json!(result.cancelled));
                Ok(Some(success(id, "fork", Some(Value::Object(data)))))
            }
            "clone" => {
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
                    .fork(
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
            "get_fork_messages" => {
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
            "get_entries" => {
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
            "get_tree" => {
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
            "get_last_assistant_text" => {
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
            "set_session_name" => {
                let session_name = trim_js(required_str(command, "name")?);
                if session_name.is_empty() {
                    return Ok(Some(failure(id, kind, "Session name cannot be empty")));
                }
                if let Err(message) = session.try_set_session_name(session_name) {
                    return Ok(Some(failure(id, kind, &message)));
                }
                Ok(Some(success(id, "set_session_name", None)))
            }
            "get_messages" => {
                let messages = to_value(&session.messages())?;
                Ok(Some(success(
                    id,
                    "get_messages",
                    Some(json!({"messages": messages})),
                )))
            }
            "get_commands" => {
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
            _ => Ok(Some(failure(
                id,
                kind,
                &format!("Unknown command: {}", js_string(kind)),
            ))),
        }
    }

    async fn handle_input_line(self: Arc<Self>, line: String) {
        let parsed = match parse_js(&line) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.output(&failure(
                    None,
                    Some(&json!("parse")),
                    &format!(
                        "Failed to parse command: {}",
                        json_parse_message(&line, &error)
                    ),
                ));
                self.backpressure().await;
                return;
            }
        };

        if parsed.get("type").and_then(Value::as_str) == Some("extension_ui_response") {
            let key = parsed.get("id").and_then(Value::as_str).unwrap_or_default();
            let pending = self.pending.lock().remove(key);
            if let Some(pending) = pending {
                let _ = pending.send(parsed);
            }
            return;
        }

        let empty = Map::new();
        let command = parsed.as_object().unwrap_or(&empty);
        self.active_commands.fetch_add(1, Ordering::SeqCst);
        let handled = self.handle_command(command).await;
        tokio::task::yield_now().await;
        self.active_commands.fetch_sub(1, Ordering::SeqCst);
        match handled {
            Ok(response) => {
                if let Some(response) = response {
                    self.output(&response);
                    self.backpressure().await;
                }
                self.check_shutdown_requested();
            }
            Err(message) => {
                self.output(&failure(command.get("id"), command.get("type"), &message));
                self.backpressure().await;
            }
        }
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
    io.output.take_over_stdout();
    let (finished, finished_receiver) = oneshot::channel();
    let state = Arc::new(RpcState {
        runtime: runtime_host.clone(),
        output: io.output,
        process: io.process,
        session: Mutex::new(runtime_host.session()),
        unsubscribe: Mutex::new(None),
        unsubscribe_backpressure: Mutex::new(None),
        pending: Arc::default(),
        shutdown_requested: AtomicBool::new(false),
        shutting_down: AtomicBool::new(false),
        input_ready: AtomicBool::new(false),
        active_commands: AtomicUsize::new(0),
        signal_count: AtomicUsize::new(0),
        input_task: Mutex::new(None),
        finished: Mutex::new(Some(finished)),
    });

    let weak = Arc::downgrade(&state);
    runtime_host.set_rebind_session(Some(Arc::new(move |_session| {
        let state = weak.upgrade();
        Box::pin(async move {
            let Some(state) = state else { return };
            state.rebind_session().await;
            let diagnostics = state.runtime.take_unreported_diagnostics();
            let _ = write_diagnostics_to_stderr(&state.output, &diagnostics);
        })
    })));

    state.rebind_session().await;
    state.register_signal_handlers();

    let reader_state = state.clone();
    let mut lines = JsonlLines::new(io.input);
    let task = tokio::spawn(async move {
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
    });
    *state.input_task.lock() = Some(task.abort_handle());
    state.input_ready.store(true, Ordering::SeqCst);
    state.check_shutdown_requested();

    finished_receiver.await.unwrap_or(0)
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
