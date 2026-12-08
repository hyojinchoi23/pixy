use std::{
    fmt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use pixy_agent::types::{AgentToolResult, AgentToolUpdateCallback, ToolExecution};
use pixy_ai::types::{ConstrainedSampling, InputContent, TextContent};
use pixy_identity::{
    PROMPT_SESSION_ENVIRONMENT, TEMP_BASH_PREFIX,
    product_env::{ChildMetadata, SessionMetadata, current_env_name, serialize_child_env},
};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use super::{
    SystemPromptContribution,
    output_accumulator::{OutputAccumulator, OutputAccumulatorOptions, OutputSnapshot},
    strict_sampling,
    truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, format_size},
};
use super::{declared_tool, set_constrained_sampling};
use crate::{
    core::{
        extensions::types::{ExtensionToolContext, ToolDefinition},
        session_environment::SessionEnvironment,
    },
    utils::{
        child_process::{StdioActivity, wait_for_child_exit},
        output_files::{OutputFileResult, OutputFileSystem, StdOutputFileSystem},
        platform::{HostPlatform, temp_dir},
        shell::{
            CommandTransport, DetachedChildTracker, ProcessControl, ShellConfig, ShellContext,
            ShellError, SystemProcessControl, SystemShellProbe, bash_command_env, get_shell_config,
            get_shell_env, kill_process_tree,
        },
    },
};

const MAX_TIMEOUT_MS: f64 = 2_147_483_647.0;
const MAX_TIMEOUT_SECONDS: f64 = MAX_TIMEOUT_MS / 1000.0;
/// Output limit of `structuredContent.output`, which programmatic callers such as codemode scripts receive.
const STRUCTURED_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
pub const BASH_UPDATE_THROTTLE_MS: u64 = 100;
const READ_CHUNK_BYTES: usize = 64 * 1024;
const UNSET_MICROS: u64 = u64::MAX;
pub const PENDING_OUTPUT_LIMIT_BYTES: usize = 4 * 1024 * 1024;

pub const BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Execute bash commands (ls, grep, find, etc.)",
        guidelines: &[PROMPT_SESSION_ENVIRONMENT],
    };

/// Environment changes applied on top of the inherited process environment: `Some` sets a variable, `None`
/// removes it.
pub type EnvOverrides = IndexMap<String, Option<String>>;
pub type DataCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

pub struct DataGate {
    pending: AtomicUsize,
    limit: usize,
    drained: tokio::sync::Notify,
}

impl DataGate {
    pub fn new(limit: usize) -> Self {
        Self {
            pending: AtomicUsize::new(0),
            limit,
            drained: tokio::sync::Notify::new(),
        }
    }

    pub fn add(&self, bytes: usize) {
        self.pending.fetch_add(bytes, Ordering::SeqCst);
    }

    pub fn release(&self, bytes: usize) {
        self.pending.fetch_sub(bytes, Ordering::SeqCst);
        self.drained.notify_waiters();
    }

    async fn wait_below_limit(&self) {
        loop {
            let notified = self.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.pending.load(Ordering::SeqCst) <= self.limit {
                return;
            }
            notified.await;
        }
    }
}

pub struct ExecOptions {
    pub on_data: DataCallback,
    pub data_gate: Option<Arc<DataGate>>,
    pub signal: Option<CancellationToken>,
    /// Timeout in seconds.
    pub timeout: Option<f64>,
    /// Replaces the default shell environment overlay when set.
    pub env: Option<EnvOverrides>,
}

/// The shell exited before the deadline: the tool was only still waiting because background processes kept
/// writing to the inherited stdout/stderr pipes (#11613).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShellExit {
    pub exit_code: i32,
    pub after_seconds: f64,
}

#[derive(Clone, Debug)]
pub enum BashExecError {
    Aborted,
    Timeout {
        timeout: String,
        shell_exit: Option<ShellExit>,
    },
    Failed(String),
}

impl BashExecError {
    pub fn message(&self) -> String {
        match self {
            Self::Aborted => "aborted".to_owned(),
            Self::Timeout { timeout, .. } => format!("timeout:{timeout}"),
            Self::Failed(message) => message.clone(),
        }
    }
}

impl fmt::Display for BashExecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for BashExecError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecOutcome {
    /// Signal terminations are reported as 128 + signal number; `None` is treated as a failed command.
    pub exit_code: Option<i32>,
}

/// Pluggable operations for the bash tool. Override these to delegate command execution to remote systems.
pub trait BashOperations: Send + Sync {
    fn exec(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>>;
}

impl<F> BashOperations for F
where
    F: Fn(String, PathBuf, ExecOptions) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>>
        + Send
        + Sync,
{
    fn exec(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        self(command, cwd, options)
    }
}

pub(crate) fn js_number(value: f64) -> String {
    ryu_js::Buffer::new().format(value).to_owned()
}

fn resolve_timeout_ms(timeout: Option<f64>) -> Result<Option<f64>, BashExecError> {
    let Some(timeout) = timeout else {
        return Ok(None);
    };
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(BashExecError::Failed(
            "Invalid timeout: must be a finite number of seconds".into(),
        ));
    }
    let timeout_ms = timeout * 1000.0;
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(BashExecError::Failed(format!(
            "Invalid timeout: maximum is {} seconds",
            js_number(MAX_TIMEOUT_SECONDS)
        )));
    }
    Ok(Some(timeout_ms))
}

pub type ShellConfigResolver =
    Arc<dyn Fn(&SessionEnvironment) -> Result<ShellConfig, ShellError> + Send + Sync>;

/// Shared process execution used by the built-in shell tools.
#[derive(Clone)]
pub struct LocalShellOperations {
    shell_name: String,
    environment: SessionEnvironment,
    resolve_shell_config: ShellConfigResolver,
    platform: HostPlatform,
    process_control: Arc<dyn ProcessControl>,
    detached_children: Arc<DetachedChildTracker>,
}

impl LocalShellOperations {
    pub fn new(
        shell_name: impl Into<String>,
        environment: SessionEnvironment,
        resolve_shell_config: ShellConfigResolver,
    ) -> Self {
        Self {
            shell_name: shell_name.into(),
            environment,
            resolve_shell_config,
            platform: HostPlatform::current(),
            process_control: Arc::new(SystemProcessControl),
            detached_children: Arc::new(DetachedChildTracker::default()),
        }
    }

    pub fn with_platform(mut self, platform: HostPlatform) -> Self {
        self.platform = platform;
        self
    }

    pub fn with_process_control(mut self, control: Arc<dyn ProcessControl>) -> Self {
        self.process_control = control;
        self
    }

    pub fn with_detached_children(mut self, tracker: Arc<DetachedChildTracker>) -> Self {
        self.detached_children = tracker;
        self
    }

    pub fn detached_children(&self) -> &Arc<DetachedChildTracker> {
        &self.detached_children
    }
}

fn spawn_error(shell: &str, error: &std::io::Error) -> String {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".to_owned(),
        std::io::ErrorKind::PermissionDenied => "EACCES".to_owned(),
        _ => error.to_string(),
    };
    format!("spawn {shell} {code}")
}

struct ReaderGuard(Vec<tokio::task::JoinHandle<()>>);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        for reader in &self.0 {
            reader.abort();
        }
    }
}

struct KillOnDrop<'a> {
    operations: &'a LocalShellOperations,
    pid: Option<u32>,
    armed: bool,
}

impl Drop for KillOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.operations.kill(self.pid);
            if let Some(pid) = self.pid {
                self.operations.detached_children.untrack(pid);
            }
        }
    }
}

fn spawn_reader<R>(
    mut reader: R,
    on_data: DataCallback,
    data_gate: Option<Arc<DataGate>>,
    sender: mpsc::UnboundedSender<StdioActivity>,
    ended: StdioActivity,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buffer = vec![0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) | Err(_) => {
                    let _ = sender.send(ended);
                    break;
                }
                Ok(read) => {
                    on_data(&buffer[..read]);
                    if sender.send(StdioActivity::Data).is_err() {
                        break;
                    }
                    if let Some(gate) = &data_gate {
                        gate.wait_below_limit().await;
                    }
                }
            }
        }
    })
}

#[cfg(unix)]
fn signal_number(status: &ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
fn signal_number(_status: &ExitStatus) -> Option<i32> {
    None
}

fn resolved_exit_code(status: &ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| signal_number(status).map(|signal| 128 + signal))
        .unwrap_or(1)
}

fn round_to_tenths(seconds: f64) -> f64 {
    (seconds * 10.0).round() / 10.0
}

fn default_shell_env(
    environment: &SessionEnvironment,
    platform: HostPlatform,
) -> std::io::Result<EnvOverrides> {
    let probe = SystemShellProbe::for_session(environment);
    let context = ShellContext {
        platform,
        environment,
        probe: &probe,
    };
    let mut vars: EnvOverrides = environment
        .env_vars()
        .into_iter()
        .map(|(name, value)| (name, Some(value)))
        .collect();
    for (name, value) in get_shell_env(&context)? {
        vars.insert(name, Some(value));
    }
    Ok(vars)
}

impl LocalShellOperations {
    async fn run(
        self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> Result<ExecOutcome, BashExecError> {
        let ExecOptions {
            on_data,
            data_gate,
            signal,
            timeout,
            env,
        } = options;
        let timeout_ms = resolve_timeout_ms(timeout)?;
        if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(BashExecError::Aborted);
        }
        let shell_config = (self.resolve_shell_config)(&self.environment)
            .map_err(|error| BashExecError::Failed(error.0))?;
        if tokio::fs::metadata(&cwd).await.is_err() {
            return Err(BashExecError::Failed(format!(
                "Working directory does not exist: {}\nCannot execute {} commands.",
                cwd.display(),
                self.shell_name
            )));
        }

        let transport = shell_config
            .command_transport
            .unwrap_or(CommandTransport::Argv);
        let command_from_stdin = transport == CommandTransport::Stdin;
        let shell_env = match env {
            Some(env) => env,
            None => default_shell_env(&self.environment, self.platform)
                .map_err(|error| BashExecError::Failed(error.to_string()))?,
        };

        let mut process = tokio::process::Command::new(&shell_config.shell);
        process.args(&shell_config.args);
        if transport == CommandTransport::Argv {
            process.arg(&command);
        }
        process.current_dir(&cwd);
        process.env_clear();
        for (name, value) in &shell_env {
            if let Some(value) = value {
                process.env(name, value);
            }
        }
        if transport == CommandTransport::Env {
            process.envs(bash_command_env(command.clone()));
        }
        process
            .stdin(if command_from_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        process.process_group(0);
        #[cfg(windows)]
        process.creation_flags(0x0800_0000);

        let mut child = process
            .spawn()
            .map_err(|error| BashExecError::Failed(spawn_error(&shell_config.shell, &error)))?;
        if command_from_stdin && let Some(mut stdin) = child.stdin.take() {
            let input = command.into_bytes();
            tokio::spawn(async move {
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            });
        }
        let pid = child.id();
        if let Some(pid) = pid {
            self.detached_children.track(pid);
        }
        let mut kill_guard = KillOnDrop {
            operations: &self,
            pid,
            armed: true,
        };
        let result = self
            .wait_for_shell(
                &mut child,
                pid,
                (on_data, data_gate),
                signal,
                timeout,
                timeout_ms,
            )
            .await;
        kill_guard.armed = false;
        if let Some(pid) = pid {
            self.detached_children.untrack(pid);
        }
        result
    }

    fn kill(&self, pid: Option<u32>) {
        if let Some(pid) = pid {
            kill_process_tree(
                pid,
                self.platform,
                &self.environment,
                &*self.process_control,
            );
        }
    }

    async fn wait_for_shell(
        &self,
        child: &mut tokio::process::Child,
        pid: Option<u32>,
        (on_data, data_gate): (DataCallback, Option<Arc<DataGate>>),
        signal: Option<CancellationToken>,
        timeout: Option<f64>,
        timeout_ms: Option<f64>,
    ) -> Result<ExecOutcome, BashExecError> {
        let started = Instant::now();
        let exited_after_micros = Arc::new(AtomicU64::new(UNSET_MICROS));
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let mut readers = ReaderGuard(Vec::new());
        let has_stdout = child.stdout.is_some();
        let has_stderr = child.stderr.is_some();
        if let Some(stdout) = child.stdout.take() {
            readers.0.push(spawn_reader(
                stdout,
                on_data.clone(),
                data_gate.clone(),
                sender.clone(),
                StdioActivity::StdoutEnded,
            ));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.0.push(spawn_reader(
                stderr,
                on_data,
                data_gate,
                sender.clone(),
                StdioActivity::StderrEnded,
            ));
        }
        drop(sender);

        let mut timeout_sleep =
            timeout_ms.map(|ms| Box::pin(tokio::time::sleep(Duration::from_secs_f64(ms / 1000.0))));
        let mut timeout_armed = timeout_sleep.is_some();
        let mut abort_armed = signal.is_some();
        let mut timed_out = false;
        let mut exited_before_deadline_micros = UNSET_MICROS;

        let exit_marker = exited_after_micros.clone();
        let wait = wait_for_child_exit(child, &mut receiver, has_stdout, has_stderr, move || {
            exit_marker.store(
                u64::try_from(started.elapsed().as_micros()).unwrap_or(UNSET_MICROS - 1),
                Ordering::SeqCst,
            );
        });
        tokio::pin!(wait);
        let status = loop {
            tokio::select! {
                biased;
                status = &mut wait => break status,
                () = async {
                    match timeout_sleep.as_mut() {
                        Some(sleep) => sleep.await,
                        None => std::future::pending().await,
                    }
                }, if timeout_armed => {
                    timeout_armed = false;
                    timed_out = true;
                    exited_before_deadline_micros = exited_after_micros.load(Ordering::SeqCst);
                    self.kill(pid);
                }
                () = async {
                    match &signal {
                        Some(signal) => signal.cancelled().await,
                        None => std::future::pending().await,
                    }
                }, if abort_armed => {
                    abort_armed = false;
                    self.kill(pid);
                }
            }
        };
        drop(readers);

        let status = status.map_err(|error| BashExecError::Failed(error.to_string()))?;
        if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(BashExecError::Aborted);
        }
        let exit_code = resolved_exit_code(&status);
        if timed_out {
            return Err(BashExecError::Timeout {
                timeout: timeout.map(js_number).unwrap_or_default(),
                shell_exit: (exited_before_deadline_micros != UNSET_MICROS).then(|| ShellExit {
                    exit_code,
                    after_seconds: round_to_tenths(exited_before_deadline_micros as f64 / 1e6),
                }),
            });
        }
        Ok(ExecOutcome {
            exit_code: Some(exit_code),
        })
    }
}

impl BashOperations for LocalShellOperations {
    fn exec(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        Box::pin(self.clone().run(command, cwd, options))
    }
}

/// Create bash operations using the built-in local shell execution backend.
///
/// This is useful for extensions that intercept `user_bash` and still want the standard local shell behavior
/// while wrapping or rewriting commands.
pub fn create_local_bash_operations(
    environment: SessionEnvironment,
    shell_path: Option<String>,
) -> LocalShellOperations {
    let resolver: ShellConfigResolver = Arc::new(move |environment| {
        get_shell_config(
            &ShellContext {
                platform: HostPlatform::current(),
                environment,
                probe: &SystemShellProbe::for_session(environment),
            },
            shell_path.as_deref(),
        )
    });
    LocalShellOperations::new("bash", environment, resolver)
}

#[derive(Clone, Debug)]
pub struct BashSpawnContext {
    pub command: String,
    pub cwd: PathBuf,
    pub env: EnvOverrides,
}

pub type BashSpawnHook = Arc<dyn Fn(BashSpawnContext) -> BashSpawnContext + Send + Sync>;

#[derive(Clone)]
pub struct BashToolOptions {
    /// Custom operations for command execution. Default: local shell.
    pub operations: Option<Arc<dyn BashOperations>>,
    /// Command prefix prepended to every command (for example shell setup commands).
    pub command_prefix: Option<String>,
    /// Optional explicit shell path from settings.
    pub shell_path: Option<String>,
    /// Expose current session metadata as product environment variables. Default: true.
    pub expose_session_environment: bool,
    /// Hook to adjust command, cwd, or env before execution.
    pub spawn_hook: Option<BashSpawnHook>,
    /// Where full output files are created. Default: the real file system.
    pub output_file_system: Option<Arc<dyn OutputFileSystem>>,
    /// Shell processes of the default local operations are tracked here so shutdown can kill them.
    pub detached_children: Option<Arc<DetachedChildTracker>>,
}

impl Default for BashToolOptions {
    fn default() -> Self {
        Self {
            operations: None,
            command_prefix: None,
            shell_path: None,
            expose_session_environment: true,
            spawn_hook: None,
            output_file_system: None,
            detached_children: None,
        }
    }
}

impl fmt::Debug for BashToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BashToolOptions")
            .field("operations", &self.operations.is_some())
            .field("command_prefix", &self.command_prefix)
            .field("shell_path", &self.shell_path)
            .field(
                "expose_session_environment",
                &self.expose_session_environment,
            )
            .field("spawn_hook", &self.spawn_hook.is_some())
            .field("output_file_system", &self.output_file_system.is_some())
            .field("detached_children", &self.detached_children.is_some())
            .finish()
    }
}

#[derive(Clone)]
pub struct ShellToolConfig {
    pub name: &'static str,
    pub label: &'static str,
    pub shell_name: &'static str,
    pub contribution: SystemPromptContribution,
    pub temp_file_prefix: &'static str,
    pub local_operations: fn(&SessionEnvironment, &BashToolOptions) -> Arc<dyn BashOperations>,
}

fn bash_output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["output", "truncated", "exit_code", "wall_time_seconds"],
        "properties": {
            "output": {"type": "string", "description": "Combined stdout and stderr, possibly truncated"},
            "truncated": {"type": "boolean"},
            "full_output_path": {"type": "string", "description": "Full output, when truncated"},
            "full_output_error": {"type": "string", "description": "Why the full output could not be saved, when truncated and saving failed"},
            "exit_code": {"type": "number"},
            "wall_time_seconds": {"type": "number"}
        }
    })
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn output_file_details(snapshot: &OutputSnapshot, details: &mut Map<String, Value>) {
    match &snapshot.full_output_file {
        None => {}
        Some(OutputFileResult::Saved { path }) => {
            details.insert("fullOutputPath".into(), Value::String(path_text(path)));
        }
        Some(OutputFileResult::Failed { error }) => {
            details.insert("fullOutputError".into(), Value::String(error.clone()));
        }
    }
}

fn truncation_json(snapshot: &OutputSnapshot) -> Value {
    // INFALLIBLE: a plain struct of numbers, booleans and strings serializes.
    serde_json::to_value(&snapshot.truncation).expect("truncation result serializes")
}

fn text_content(text: String) -> Option<Vec<InputContent>> {
    Some(vec![InputContent::Text(TextContent {
        text,
        text_signature: None,
    })])
}

fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}

struct FormattedOutput {
    text: String,
    details: Option<Value>,
}

fn format_output(
    snapshot: &OutputSnapshot,
    last_line_bytes: usize,
    empty_text: &str,
) -> FormattedOutput {
    let truncation = &snapshot.truncation;
    let mut text = if snapshot.content.is_empty() {
        empty_text.to_owned()
    } else {
        snapshot.content.clone()
    };
    let mut details = None;
    if truncation.truncated {
        let mut map = Map::new();
        map.insert("truncation".into(), truncation_json(snapshot));
        output_file_details(snapshot, &mut map);
        details = Some(Value::Object(map));
        let full_output = match &snapshot.full_output_file {
            Some(OutputFileResult::Failed { error }) => {
                format!("Could not save the full output: {error}")
            }
            Some(OutputFileResult::Saved { path }) => {
                format!("Full output: {}", path.display())
            }
            None => "Full output: undefined".to_owned(),
        };
        let start_line = truncation.total_lines as i64 - truncation.output_lines as i64 + 1;
        let end_line = truncation.total_lines;
        if truncation.last_line_partial {
            text.push_str(&format!(
                "\n\n[Showing last {} of line {start_line} (line is {}). {full_output}]",
                format_size(truncation.output_bytes),
                format_size(last_line_bytes)
            ));
        } else if truncation.truncated_by == Some(TruncatedBy::Lines) {
            text.push_str(&format!(
                "\n\n[Showing lines {start_line}-{end_line} of {}. {full_output}]",
                truncation.total_lines
            ));
        } else {
            text.push_str(&format!(
                "\n\n[Showing lines {start_line}-{end_line} of {} ({} limit). {full_output}]",
                truncation.total_lines,
                format_size(DEFAULT_MAX_BYTES)
            ));
        }
    }
    FormattedOutput { text, details }
}

struct ShellToolRuntime {
    config: ShellToolConfig,
    options: BashToolOptions,
}

struct UpdateState {
    dirty: bool,
    last_update_at: Option<Instant>,
    deadline: Option<Instant>,
}

fn emit_output_update(
    state: &mut UpdateState,
    output: &mut OutputAccumulator<'_>,
    on_update: &AgentToolUpdateCallback,
) {
    if !state.dirty {
        return;
    }
    state.dirty = false;
    state.last_update_at = Some(Instant::now());
    let snapshot = output.snapshot(true);
    let mut details = Map::new();
    if snapshot.truncation.truncated {
        details.insert("truncation".into(), truncation_json(&snapshot));
    }
    output_file_details(&snapshot, &mut details);
    on_update(AgentToolResult {
        content: text_content(snapshot.content.clone()),
        details: Some(Value::Object(details)),
        ..AgentToolResult::default()
    });
}

fn schedule_output_update(
    state: &mut UpdateState,
    output: &mut OutputAccumulator<'_>,
    on_update: &AgentToolUpdateCallback,
) {
    state.dirty = true;
    let throttle = Duration::from_millis(BASH_UPDATE_THROTTLE_MS);
    match state.last_update_at.map(|at| at + throttle) {
        Some(due) if due > Instant::now() => {
            state.deadline.get_or_insert(due);
        }
        _ => {
            state.deadline = None;
            emit_output_update(state, output, on_update);
        }
    }
}

fn parse_arguments(args: &Value) -> Result<(String, Option<f64>), String> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .ok_or("Invalid arguments: command must be a string")?
        .to_owned();
    let timeout = match args.get("timeout") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_f64()
                .ok_or("Invalid arguments: timeout must be a number")?,
        ),
    };
    Ok((command, timeout))
}

fn session_metadata(ctx: &ExtensionToolContext) -> SessionMetadata {
    let (id, file) = ctx
        .session
        .with_session_manager(|manager| {
            (
                Some(manager.get_session_id().to_owned()),
                manager.get_session_file().map(path_text),
            )
        })
        .unwrap_or_default();
    let model = ctx.session.model().ok().flatten();
    let reasoning_level = ctx
        .session
        .thinking_level()
        .ok()
        .flatten()
        .and_then(|level| match serde_json::to_value(level).ok()? {
            Value::String(level) => Some(level),
            _ => None,
        });
    SessionMetadata {
        id,
        file,
        provider: model.as_ref().map(|model| model.provider.clone()),
        model: model.map(|model| model.id.clone()),
        reasoning_level,
    }
}

async fn run_shell_tool(
    runtime: Arc<ShellToolRuntime>,
    execution: ToolExecution,
    ctx: ExtensionToolContext,
) -> Result<AgentToolResult, String> {
    let (command, timeout) = parse_arguments(&execution.args)?;
    let options = &runtime.options;
    let environment = ctx.session.environment()?;
    let cwd = ctx.session.cwd()?;
    let ops: Arc<dyn BashOperations> = match &options.operations {
        Some(operations) => operations.clone(),
        None => (runtime.config.local_operations)(&environment, options),
    };
    let resolved_command = match options.command_prefix.as_deref() {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}\n{command}"),
        _ => command,
    };

    let mut env = default_shell_env(&environment, HostPlatform::current())
        .map_err(|error| error.to_string())?;
    let metadata = if options.expose_session_environment {
        session_metadata(&ctx)
    } else {
        SessionMetadata::default()
    };
    env.extend(
        serialize_child_env(ChildMetadata::Session(metadata), current_env_name)
            .into_iter()
            .map(|(name, value)| (name.into_owned(), value)),
    );
    let spawn_context = BashSpawnContext {
        command: resolved_command,
        cwd,
        env,
    };
    let spawn_context = match &options.spawn_hook {
        Some(hook) => hook(spawn_context),
        None => spawn_context,
    };

    let default_file_system = StdOutputFileSystem;
    let file_system: &dyn OutputFileSystem = match &options.output_file_system {
        Some(file_system) => &**file_system,
        None => &default_file_system,
    };
    let mut output = OutputAccumulator::new(
        file_system,
        temp_dir(HostPlatform::current(), &environment),
        OutputAccumulatorOptions {
            temp_file_prefix: Some(runtime.config.temp_file_prefix.to_owned()),
            ..OutputAccumulatorOptions::default()
        },
    );
    let on_update = execution.on_update.clone();
    let mut update = UpdateState {
        dirty: false,
        last_update_at: None,
        deadline: None,
    };

    on_update(AgentToolResult {
        content: Some(Vec::new()),
        ..AgentToolResult::default()
    });

    let started = Instant::now();
    let (sender, mut receiver) = mpsc::unbounded_channel::<Vec<u8>>();
    let gate = Arc::new(DataGate::new(PENDING_OUTPUT_LIMIT_BYTES));
    let producer_gate = gate.clone();
    let exec_future = ops.exec(
        spawn_context.command,
        spawn_context.cwd,
        ExecOptions {
            on_data: Arc::new(move |data: &[u8]| {
                producer_gate.add(data.len());
                let _ = sender.send(data.to_vec());
            }),
            data_gate: Some(gate.clone()),
            signal: execution.signal.clone(),
            timeout,
            env: Some(spawn_context.env),
        },
    );
    tokio::pin!(exec_future);

    let mut receiver_open = true;
    let exec_result = loop {
        tokio::select! {
            biased;
            chunk = receiver.recv(), if receiver_open => match chunk {
                Some(chunk) => {
                    gate.release(chunk.len());
                    output.append(&chunk)?;
                    schedule_output_update(&mut update, &mut output, &on_update);
                }
                None => receiver_open = false,
            },
            () = async {
                match update.deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if update.deadline.is_some() => {
                update.deadline = None;
                emit_output_update(&mut update, &mut output, &on_update);
            },
            result = &mut exec_future => break result,
        }
    };
    while let Ok(chunk) = receiver.try_recv() {
        output.append(&chunk)?;
        schedule_output_update(&mut update, &mut output, &on_update);
    }
    drop(receiver);

    output.finish();
    update.deadline = None;
    emit_output_update(&mut update, &mut output, &on_update);
    output.close_temp_file();
    let snapshot = output.snapshot(true);

    let exit_code = match exec_result {
        Ok(outcome) => outcome.exit_code,
        Err(error) => {
            let FormattedOutput { text, .. } =
                format_output(&snapshot, output.last_line_bytes(), "");
            return Err(match error {
                BashExecError::Aborted => append_status(&text, "Command aborted"),
                BashExecError::Timeout {
                    timeout,
                    shell_exit,
                } => {
                    let mut status = format!("Command timed out after {timeout} seconds");
                    if let Some(shell_exit) = shell_exit {
                        status.push_str(&format!(
                            ". The shell exited with code {} after {} seconds, but background processes it started kept writing output until the timeout.",
                            shell_exit.exit_code,
                            js_number(shell_exit.after_seconds)
                        ));
                    }
                    append_status(&text, &status)
                }
                BashExecError::Failed(message) => message,
            });
        }
    };

    let FormattedOutput {
        text: output_text,
        details,
    } = format_output(&snapshot, output.last_line_bytes(), "(no output)");
    let Some(exit_code) = exit_code else {
        return Err(append_status(
            &output_text,
            "Command terminated without an exit code",
        ));
    };
    let wall_time_seconds = round_to_tenths(started.elapsed().as_secs_f64());
    let full_output = output
        .read_full_output(STRUCTURED_OUTPUT_MAX_BYTES)
        .await
        .map_err(|error| error.to_string())?;
    let mut structured = Map::new();
    structured.insert("output".into(), Value::String(full_output.content));
    structured.insert("truncated".into(), Value::Bool(full_output.truncated));
    if full_output.truncated {
        match &snapshot.full_output_file {
            Some(OutputFileResult::Saved { path }) => {
                structured.insert("full_output_path".into(), Value::String(path_text(path)));
            }
            Some(OutputFileResult::Failed { error }) => {
                structured.insert("full_output_error".into(), Value::String(error.clone()));
            }
            None => {}
        }
    }
    structured.insert("exit_code".into(), json!(exit_code));
    structured.insert("wall_time_seconds".into(), json!(wall_time_seconds));
    if exit_code != 0 {
        return Ok(AgentToolResult {
            content: text_content(append_status(
                &output_text,
                &format!("Command exited with code {exit_code}"),
            )),
            details,
            structured_content: Some(Value::Object(structured)),
            is_error: Some(true),
            ..AgentToolResult::default()
        });
    }
    Ok(AgentToolResult {
        content: text_content(output_text),
        details,
        structured_content: Some(Value::Object(structured)),
        ..AgentToolResult::default()
    })
}

pub fn create_shell_tool_definition(
    config: &ShellToolConfig,
    options: Option<&BashToolOptions>,
) -> ToolDefinition {
    let options = options.cloned().unwrap_or_default();
    let expose_session_environment = options.expose_session_environment;
    let mut definition = declared_tool(
        config.name,
        format!(
            "Execute a {} command in the current working directory. Returns stdout and stderr. Output is truncated to last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.",
            config.shell_name,
            DEFAULT_MAX_BYTES / 1024
        ),
        json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": {"type": "string", "description": "Shell command to execute"},
                "timeout": {"type": "number", "description": "Timeout in seconds (optional, no default timeout)"}
            }
        }),
    );
    definition.label = config.label.to_owned();
    definition.options.prompt_snippet = Some(config.contribution.snippet.to_owned());
    definition.options.prompt_guidelines =
        if expose_session_environment && !config.contribution.guidelines.is_empty() {
            config.contribution.guidelines_vec()
        } else {
            Vec::new()
        };
    definition.options.output_schema = Some(bash_output_schema());
    set_constrained_sampling(
        &mut definition,
        ConstrainedSampling::Config(strict_sampling()),
    );
    let runtime = Arc::new(ShellToolRuntime {
        config: config.clone(),
        options,
    });
    definition.execute = Arc::new(move |(execution, ctx)| {
        let runtime = runtime.clone();
        Box::pin(run_shell_tool(runtime, execution, ctx))
    });
    definition
}

fn local_bash_operations(
    environment: &SessionEnvironment,
    options: &BashToolOptions,
) -> Arc<dyn BashOperations> {
    let mut operations =
        create_local_bash_operations(environment.clone(), options.shell_path.clone());
    if let Some(tracker) = &options.detached_children {
        operations = operations.with_detached_children(tracker.clone());
    }
    Arc::new(operations)
}

pub fn create_bash_tool_definition(options: Option<&BashToolOptions>) -> ToolDefinition {
    create_shell_tool_definition(
        &ShellToolConfig {
            name: "bash",
            label: "bash",
            shell_name: "bash",
            contribution: BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
            temp_file_prefix: TEMP_BASH_PREFIX,
            local_operations: local_bash_operations,
        },
        options,
    )
}
