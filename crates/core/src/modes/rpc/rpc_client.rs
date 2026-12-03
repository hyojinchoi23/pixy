//! RPC client for programmatic access to the coding agent.
//!
//! Spawns the agent in RPC mode and provides a typed API for all operations.

use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::{mpsc, oneshot, watch},
};

use crate::modes::rpc::jsonl::{JsonlEvent, JsonlLines, serialize_json_line};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const START_DELAY: Duration = Duration::from_millis(100);
const STOP_GRACE: Duration = Duration::from_secs(1);
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default)]
pub struct RpcClientOptions {
    /// Path to the CLI entry point (default: `dist/cli.js`).
    pub cli_path: Option<String>,
    /// Working directory for the agent.
    pub cwd: Option<PathBuf>,
    /// The only environment variables the agent process gets; nothing is inherited.
    pub env: HashMap<String, String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Additional CLI arguments.
    pub args: Vec<String>,
    /// Per-request response limit (default: 30 seconds).
    pub request_timeout: Option<Duration>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct RpcClientError(pub String);

pub type RpcResult<T> = Result<T, RpcClientError>;

fn fail<T>(message: impl Into<String>) -> RpcResult<T> {
    Err(RpcClientError(message.into()))
}

pub type RpcEventListener = Arc<dyn Fn(&Value) + Send + Sync>;

type Pending = HashMap<String, oneshot::Sender<RpcResult<Value>>>;

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    listeners: Mutex<Vec<(u64, RpcEventListener)>>,
    next_listener: AtomicU64,
    stderr: Mutex<String>,
    exit_error: Mutex<Option<RpcClientError>>,
    request_id: AtomicU64,
}

impl Shared {
    fn stderr(&self) -> String {
        self.stderr.lock().clone()
    }

    fn reject_pending(&self, error: &RpcClientError) {
        let pending = std::mem::take(&mut *self.pending.lock());
        for (_, sender) in pending {
            let _ = sender.send(Err(error.clone()));
        }
    }

    fn handle_line(&self, line: &str) {
        let Ok(data) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if data["type"] == "response"
            && let Some(id) = data["id"].as_str()
            && let Some(sender) = self.pending.lock().remove(id)
        {
            let _ = sender.send(Ok(data));
            return;
        }
        let listeners: Vec<RpcEventListener> = self
            .listeners
            .lock()
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(&data);
        }
    }
}

enum Control {
    Terminate,
}

struct Running {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    exit: watch::Receiver<Option<(Option<i32>, Option<String>)>>,
    control: mpsc::UnboundedSender<Control>,
    stopped: Arc<AtomicBool>,
}

pub struct RpcClient {
    options: RpcClientOptions,
    shared: Arc<Shared>,
    running: Mutex<Option<Arc<Running>>>,
    lifecycle: tokio::sync::Mutex<()>,
}

struct PendingGuard {
    shared: Arc<Shared>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.shared.pending.lock().remove(&self.id);
    }
}

struct Subscription(Option<Box<dyn FnOnce() + Send>>);

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(unsubscribe) = self.0.take() {
            unsubscribe();
        }
    }
}

struct RecordWrite<'a> {
    stdin: tokio::sync::MutexGuard<'a, Option<ChildStdin>>,
    complete: bool,
}

impl Drop for RecordWrite<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.stdin.take();
        }
    }
}

fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: `child.id()` is `Some` only before the child is reaped, so the pid is still ours.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    #[cfg(not(unix))]
    let _ = child.start_kill();
}

#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        3 => "SIGQUIT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        13 => "SIGPIPE".to_owned(),
        14 => "SIGALRM".to_owned(),
        15 => "SIGTERM".to_owned(),
        other => format!("SIG{other}"),
    }
}

#[cfg(unix)]
fn exit_parts(status: std::process::ExitStatus) -> (Option<i32>, Option<String>) {
    use std::os::unix::process::ExitStatusExt;
    (status.code(), status.signal().map(signal_name))
}

#[cfg(not(unix))]
fn exit_parts(status: std::process::ExitStatus) -> (Option<i32>, Option<String>) {
    (status.code(), None)
}

fn exit_error(code: Option<i32>, signal: Option<&str>, stderr: &str) -> RpcClientError {
    RpcClientError(format!(
        "Agent process exited (code={} signal={}). Stderr: {stderr}",
        code.map_or_else(|| "null".to_owned(), |code| code.to_string()),
        signal.unwrap_or("null"),
    ))
}

fn without_id(command: Value) -> Map<String, Value> {
    match command {
        Value::Object(map) => map
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect(),
        _ => Map::new(),
    }
}

impl RpcClient {
    pub fn new(options: RpcClientOptions) -> Self {
        Self {
            options,
            shared: Arc::default(),
            running: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
        }
    }

    /// Starts the RPC agent process.
    pub async fn start(&self) -> RpcResult<()> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.running.lock().is_some() {
            return fail("Client already started");
        }
        *self.shared.exit_error.lock() = None;

        let cli_path = self
            .options
            .cli_path
            .clone()
            .unwrap_or_else(|| "dist/cli.js".to_owned());
        let mut args: Vec<OsString> = vec![cli_path.into(), "--mode".into(), "rpc".into()];
        if let Some(provider) = &self.options.provider {
            args.extend(["--provider".into(), provider.into()]);
        }
        if let Some(model) = &self.options.model {
            args.extend(["--model".into(), model.into()]);
        }
        args.extend(self.options.args.iter().map(OsString::from));

        let mut command = Command::new("node");
        command
            .args(&args)
            .env_clear()
            .envs(&self.options.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cwd) = &self.options.cwd {
            command.current_dir(cwd);
        }
        let mut child: Child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let error = RpcClientError(format!(
                    "Agent process error: {error}. Stderr: {}",
                    self.shared.stderr()
                ));
                *self.shared.exit_error.lock() = Some(error.clone());
                return Err(error);
            }
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let stopped = Arc::new(AtomicBool::new(false));
        let (exit_sender, exit) = watch::channel(None);
        let (control, mut control_receiver) = mpsc::unbounded_channel::<Control>();
        let running = Arc::new(Running {
            stdin: tokio::sync::Mutex::new(stdin),
            exit,
            control,
            stopped: stopped.clone(),
        });
        *self.running.lock() = Some(running.clone());

        if let Some(mut stderr) = stderr {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let mut buffer = [0_u8; 4096];
                while let Ok(read) = stderr.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    shared.stderr.lock().push_str(&text);
                    eprint!("{text}");
                }
            });
        }
        if let Some(stdout) = stdout {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let mut lines = JsonlLines::new(stdout);
                loop {
                    match lines.next_event().await {
                        JsonlEvent::Line(line) => shared.handle_line(&line),
                        JsonlEvent::End(last) => {
                            if let Some(line) = last {
                                shared.handle_line(&line);
                            }
                            break;
                        }
                    }
                }
            });
        }
        let shared = self.shared.clone();
        tokio::spawn(async move {
            let mut kill_at: Option<tokio::time::Instant> = None;
            let mut control_open = true;
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status,
                    command = control_receiver.recv(), if control_open => match command {
                        Some(Control::Terminate) => {
                            terminate(&mut child);
                            kill_at.get_or_insert_with(|| tokio::time::Instant::now() + STOP_GRACE);
                        }
                        None => {
                            control_open = false;
                            if kill_at.is_none() {
                                terminate(&mut child);
                                kill_at = Some(tokio::time::Instant::now() + STOP_GRACE);
                            }
                        }
                    },
                    () = async {
                        match kill_at {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let _ = child.start_kill();
                        kill_at = None;
                    }
                }
            };
            let parts = match status {
                Ok(status) => exit_parts(status),
                Err(_) => (None, None),
            };
            if !stopped.load(Ordering::SeqCst) {
                let error = exit_error(parts.0, parts.1.as_deref(), &shared.stderr());
                *shared.exit_error.lock() = Some(error.clone());
                shared.reject_pending(&error);
            }
            let _ = exit_sender.send(Some(parts));
        });

        tokio::time::sleep(START_DELAY).await;

        let exited = running.exit.borrow().clone();
        if let Some((code, signal)) = exited {
            let error = self
                .shared
                .exit_error
                .lock()
                .clone()
                .unwrap_or_else(|| exit_error(code, signal.as_deref(), &self.shared.stderr()));
            *self.shared.exit_error.lock() = Some(error.clone());
            return Err(error);
        }
        Ok(())
    }

    /// Stops the RPC agent process.
    pub async fn stop(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        let Some(running) = self.running.lock().take() else {
            return;
        };
        running.stopped.store(true, Ordering::SeqCst);
        let _ = running.control.send(Control::Terminate);
        let mut exit = running.exit.clone();
        while exit.borrow().is_none() {
            if exit.changed().await.is_err() {
                break;
            }
        }
        self.shared.pending.lock().clear();
    }

    /// Subscribes to agent events. The returned function unsubscribes.
    pub fn on_event(&self, listener: RpcEventListener) -> Box<dyn FnOnce() + Send> {
        let id = self.shared.next_listener.fetch_add(1, Ordering::SeqCst);
        self.shared.listeners.lock().push((id, listener));
        let shared = self.shared.clone();
        Box::new(move || shared.listeners.lock().retain(|(entry, _)| *entry != id))
    }

    /// Collected stderr output, useful for debugging.
    pub fn get_stderr(&self) -> String {
        self.shared.stderr()
    }

    async fn send(&self, command: Value) -> RpcResult<Value> {
        let running = self.running.lock().clone();
        let Some(running) = running else {
            return fail("Client not started");
        };
        if let Some(error) = self.shared.exit_error.lock().clone() {
            return Err(error);
        }
        let exited = running.exit.borrow().clone();
        if let Some((code, signal)) = exited {
            let error = exit_error(code, signal.as_deref(), &self.shared.stderr());
            *self.shared.exit_error.lock() = Some(error.clone());
            return Err(error);
        }

        let command_type = command["type"].as_str().unwrap_or_default().to_owned();
        let id = format!(
            "req_{}",
            self.shared.request_id.fetch_add(1, Ordering::SeqCst) + 1
        );
        let mut full = without_id(command);
        full.insert("id".into(), json!(id));
        let line = serialize_json_line(&Value::Object(full))
            .map_err(|error| RpcClientError(error.to_string()))?;

        let (sender, receiver) = oneshot::channel();
        self.shared.pending.lock().insert(id.clone(), sender);
        let _pending = PendingGuard {
            shared: self.shared.clone(),
            id: id.clone(),
        };
        let outcome = tokio::time::timeout(
            self.options.request_timeout.unwrap_or(REQUEST_TIMEOUT),
            async {
                let result = {
                    let mut record = RecordWrite {
                        stdin: running.stdin.lock().await,
                        complete: false,
                    };
                    let result = match record.stdin.as_mut() {
                        Some(stdin) => match stdin.write_all(line.as_bytes()).await {
                            Ok(()) => stdin.flush().await,
                            Err(error) => Err(error),
                        },
                        None => Err(std::io::ErrorKind::BrokenPipe.into()),
                    };
                    record.complete = result.is_ok();
                    result
                };
                result?;
                Ok::<_, std::io::Error>(receiver.await)
            },
        )
        .await;
        match outcome {
            Ok(Ok(Ok(response))) => response,
            Ok(Ok(Err(_))) => {
                let exit = self.shared.exit_error.lock().clone();
                Err(exit.unwrap_or_else(|| RpcClientError("Client stopped".to_owned())))
            }
            Ok(Err(error)) => {
                let exit = self.shared.exit_error.lock().clone();
                Err(exit.unwrap_or_else(|| {
                    RpcClientError(format!(
                        "Agent process stdin error: {error}. Stderr: {}",
                        self.shared.stderr()
                    ))
                }))
            }
            Err(_) => fail(format!(
                "Timeout waiting for response to {command_type}. Stderr: {}",
                self.shared.stderr()
            )),
        }
    }

    fn get_data(response: &Value) -> RpcResult<Value> {
        if response["success"] != true {
            return fail(response["error"].as_str().unwrap_or_default());
        }
        Ok(response.get("data").cloned().unwrap_or(Value::Null))
    }

    async fn data(&self, command: Value) -> RpcResult<Value> {
        Self::get_data(&self.send(command).await?)
    }

    async fn ack(&self, command: Value) -> RpcResult<()> {
        self.data(command).await.map(|_| ())
    }

    fn images(images: Option<Vec<Value>>) -> Value {
        images.map_or(Value::Null, Value::Array)
    }

    /// Sends a prompt and returns its disposition after acceptance. When the disposition is
    /// `handled`, no run started for this prompt, so do not wait for `agent_settled`.
    pub async fn prompt(
        &self,
        message: &str,
        images: Option<Vec<Value>>,
        streaming_behavior: Option<&str>,
    ) -> RpcResult<String> {
        let data = self
            .data(json!({
                "type": "prompt",
                "message": message,
                "images": Self::images(images),
                "streamingBehavior": streaming_behavior,
            }))
            .await?;
        Ok(data["disposition"].as_str().unwrap_or_default().to_owned())
    }

    /// Queues a steering message to interrupt the agent mid-run.
    pub async fn steer(&self, message: &str, images: Option<Vec<Value>>) -> RpcResult<String> {
        let data = self
            .data(json!({"type": "steer", "message": message, "images": Self::images(images)}))
            .await?;
        Ok(data["disposition"].as_str().unwrap_or_default().to_owned())
    }

    /// Queues a follow-up message to be processed after the agent finishes.
    pub async fn follow_up(&self, message: &str, images: Option<Vec<Value>>) -> RpcResult<String> {
        let data = self
            .data(json!({"type": "follow_up", "message": message, "images": Self::images(images)}))
            .await?;
        Ok(data["disposition"].as_str().unwrap_or_default().to_owned())
    }

    pub async fn abort(&self) -> RpcResult<()> {
        self.ack(json!({"type": "abort"})).await
    }

    /// Clears queued steering and follow-up messages and returns their text.
    pub async fn clear_queue(&self) -> RpcResult<Value> {
        self.data(json!({"type": "clear_queue"})).await
    }

    /// Starts a new session, optionally with parent tracking. `cancelled` is true when an
    /// extension cancelled the new session.
    pub async fn new_session(&self, parent_session: Option<&str>) -> RpcResult<Value> {
        self.data(json!({"type": "new_session", "parentSession": parent_session}))
            .await
    }

    pub async fn get_state(&self) -> RpcResult<Value> {
        self.data(json!({"type": "get_state"})).await
    }

    pub async fn set_model(&self, provider: &str, model_id: &str) -> RpcResult<Value> {
        self.data(json!({"type": "set_model", "provider": provider, "modelId": model_id}))
            .await
    }

    pub async fn cycle_model(&self) -> RpcResult<Value> {
        self.data(json!({"type": "cycle_model"})).await
    }

    pub async fn get_available_models(&self) -> RpcResult<Vec<Value>> {
        let data = self.data(json!({"type": "get_available_models"})).await?;
        Ok(data["models"].as_array().cloned().unwrap_or_default())
    }

    pub async fn set_thinking_level(&self, level: &str) -> RpcResult<()> {
        self.ack(json!({"type": "set_thinking_level", "level": level}))
            .await
    }

    pub async fn cycle_thinking_level(&self) -> RpcResult<Value> {
        self.data(json!({"type": "cycle_thinking_level"})).await
    }

    pub async fn get_available_thinking_levels(&self) -> RpcResult<Vec<String>> {
        let data = self
            .data(json!({"type": "get_available_thinking_levels"}))
            .await?;
        Ok(data["levels"]
            .as_array()
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|level| level.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub async fn set_steering_mode(&self, mode: &str) -> RpcResult<()> {
        self.ack(json!({"type": "set_steering_mode", "mode": mode}))
            .await
    }

    pub async fn set_follow_up_mode(&self, mode: &str) -> RpcResult<()> {
        self.ack(json!({"type": "set_follow_up_mode", "mode": mode}))
            .await
    }

    pub async fn compact(&self, custom_instructions: Option<&str>) -> RpcResult<Value> {
        self.data(json!({"type": "compact", "customInstructions": custom_instructions}))
            .await
    }

    pub async fn set_auto_compaction(&self, enabled: bool) -> RpcResult<()> {
        self.ack(json!({"type": "set_auto_compaction", "enabled": enabled}))
            .await
    }

    pub async fn set_auto_retry(&self, enabled: bool) -> RpcResult<()> {
        self.ack(json!({"type": "set_auto_retry", "enabled": enabled}))
            .await
    }

    pub async fn abort_retry(&self) -> RpcResult<()> {
        self.ack(json!({"type": "abort_retry"})).await
    }

    pub async fn bash(&self, command: &str) -> RpcResult<Value> {
        self.data(json!({"type": "bash", "command": command})).await
    }

    pub async fn abort_bash(&self) -> RpcResult<()> {
        self.ack(json!({"type": "abort_bash"})).await
    }

    pub async fn get_session_stats(&self) -> RpcResult<Value> {
        self.data(json!({"type": "get_session_stats"})).await
    }

    pub async fn export_html(&self, output_path: Option<&str>) -> RpcResult<Value> {
        self.data(json!({"type": "export_html", "outputPath": output_path}))
            .await
    }

    /// Switches to a different session file. `cancelled` is true when an extension cancelled
    /// the switch.
    pub async fn switch_session(&self, session_path: &str) -> RpcResult<Value> {
        self.data(json!({"type": "switch_session", "sessionPath": session_path}))
            .await
    }

    /// Forks from a specific message. The result holds the message `text` and `cancelled`.
    pub async fn fork(&self, entry_id: &str) -> RpcResult<Value> {
        self.data(json!({"type": "fork", "entryId": entry_id}))
            .await
    }

    /// Clones the current active branch into a new session.
    pub async fn clone_session(&self) -> RpcResult<Value> {
        self.data(json!({"type": "clone"})).await
    }

    pub async fn get_fork_messages(&self) -> RpcResult<Vec<Value>> {
        let data = self.data(json!({"type": "get_fork_messages"})).await?;
        Ok(data["messages"].as_array().cloned().unwrap_or_default())
    }

    /// Session entries in append order, optionally only those after the `since` entry id.
    pub async fn get_entries(&self, since: Option<&str>) -> RpcResult<Value> {
        self.data(json!({"type": "get_entries", "since": since}))
            .await
    }

    pub async fn get_tree(&self) -> RpcResult<Value> {
        self.data(json!({"type": "get_tree"})).await
    }

    pub async fn get_last_assistant_text(&self) -> RpcResult<Option<String>> {
        let data = self
            .data(json!({"type": "get_last_assistant_text"}))
            .await?;
        Ok(data["text"].as_str().map(str::to_owned))
    }

    pub async fn set_session_name(&self, name: &str) -> RpcResult<()> {
        self.ack(json!({"type": "set_session_name", "name": name}))
            .await
    }

    pub async fn get_messages(&self) -> RpcResult<Vec<Value>> {
        let data = self.data(json!({"type": "get_messages"})).await?;
        Ok(data["messages"].as_array().cloned().unwrap_or_default())
    }

    /// Available commands: extension commands, prompt templates and skills.
    pub async fn get_commands(&self) -> RpcResult<Vec<Value>> {
        let data = self.data(json!({"type": "get_commands"})).await?;
        Ok(data["commands"].as_array().cloned().unwrap_or_default())
    }

    /// Resolves when an `agent_settled` event arrives.
    pub async fn wait_for_idle(&self, timeout: Option<Duration>) -> RpcResult<()> {
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let _subscription = Subscription(Some(self.on_event(Arc::new(move |event| {
            if event["type"] == "agent_settled"
                && let Some(sender) = sender.lock().take()
            {
                let _ = sender.send(());
            }
        }))));
        let result = tokio::time::timeout(timeout.unwrap_or(DEFAULT_WAIT), receiver).await;
        match result {
            Ok(_) => Ok(()),
            Err(_) => fail(format!(
                "Timeout waiting for agent to become idle. Stderr: {}",
                self.shared.stderr()
            )),
        }
    }

    /// Collects events until the agent settles. Start it before the prompt that causes them.
    pub fn collect_events(
        &self,
        timeout: Option<Duration>,
    ) -> impl std::future::Future<Output = RpcResult<Vec<Value>>> + use<> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (sender, receiver) = oneshot::channel();
        let sender = Mutex::new(Some(sender));
        let collected = events.clone();
        let subscription = Subscription(Some(self.on_event(Arc::new(move |event| {
            collected.lock().push(event.clone());
            if event["type"] == "agent_settled"
                && let Some(sender) = sender.lock().take()
            {
                let _ = sender.send(());
            }
        }))));
        let shared = self.shared.clone();
        async move {
            let _subscription = subscription;
            let result = tokio::time::timeout(timeout.unwrap_or(DEFAULT_WAIT), receiver).await;
            match result {
                Ok(_) => Ok(std::mem::take(&mut *events.lock())),
                Err(_) => fail(format!(
                    "Timeout collecting events. Stderr: {}",
                    shared.stderr()
                )),
            }
        }
    }

    /// Sends a prompt and waits for completion, returning all events.
    pub async fn prompt_and_wait(
        &self,
        message: &str,
        images: Option<Vec<Value>>,
        timeout: Option<Duration>,
    ) -> RpcResult<Vec<Value>> {
        let events = self.collect_events(timeout);
        self.prompt(message, images, None).await?;
        events.await
    }
}
