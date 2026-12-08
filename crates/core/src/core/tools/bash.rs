use std::{
    fmt,
    ops::Range,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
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
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
    sync::{mpsc, oneshot},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use super::{
    SystemPromptContribution, ToolName, is_command_shell_tool,
    output_accumulator::{
        FullOutput, FullOutputSource, OutputAccumulator, OutputAccumulatorOptions,
        OutputMatchPosition, OutputSnapshot, legacy_output_reader,
    },
    strict_sampling,
    truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, format_size},
};
use super::{declared_tool, set_constrained_sampling};
use crate::core::agent_session::{
    bash_commands::{BashCommandCall, BashCommands},
    shell_tasks::{ShellTask, ShellTaskProcess, ShellTasks, TaskState},
};
use crate::core::settings_schema::bash_commands_note;
#[cfg(not(unix))]
use crate::utils::child_process::wait_for_child_exit;
#[cfg(windows)]
use crate::utils::shell::ShellJob;
#[cfg(unix)]
use crate::utils::{
    child_process::wait_for_exit_and_stdio,
    shell::{stop_shell_leftovers, wait_for_shell_group, wait_for_unreaped_child},
};
#[cfg(not(windows))]
use crate::{core::agent_session::shell_tasks::ProcessTree, utils::shell::kill_process_tree};
use crate::{
    core::{
        extensions::types::{ExtensionToolContext, ToolDefinition},
        session_environment::SessionEnvironment,
        settings_manager::{bash_background_tasks_enabled, effective_bash_settings},
        settings_schema::BashOutputShape,
    },
    utils::{
        child_process::StdioActivity,
        output_files::{OutputFileResult, OutputFileSystem, StdOutputFileSystem},
        platform::{HostPlatform, temp_dir},
        shell::{
            CommandTransport, DetachedChildTracker, ProcessControl, ShellConfig, ShellContext,
            ShellError, SystemProcessControl, SystemShellProbe, bash_command_env,
            get_power_shell_config, get_shell_config, get_shell_env, oem_output_encoding,
        },
    },
};

mod no_match;
mod shape;
#[cfg(test)]
mod tests;

const MAX_TIMEOUT_MS: f64 = 2_147_483_647.0;
const MAX_TIMEOUT_SECONDS: f64 = MAX_TIMEOUT_MS / 1000.0;
/// Output limit of `structuredContent.output`, which programmatic callers such as codemode scripts receive.
const STRUCTURED_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
pub const BASH_UPDATE_THROTTLE_MS: u64 = 100;
const READ_CHUNK_BYTES: usize = 64 * 1024;
const BACKGROUND_START_LIMIT: Duration = Duration::from_secs(1);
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

    fn exec_with_task_process(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
        _process: Arc<ShellTaskProcess>,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        self.exec(command, cwd, options)
    }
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
    task_process: Option<&'a ShellTaskProcess>,
    pid: Option<u32>,
    armed: bool,
}

#[cfg(unix)]
impl KillOnDrop<'_> {
    fn disarm(&mut self) {
        if let Some(process) = self.task_process {
            process.clear();
        }
        if let Some(pid) = self.pid {
            self.operations.detached_children.untrack(pid);
        }
        self.armed = false;
    }
}

impl Drop for KillOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(process) = self.task_process {
            if self.armed {
                process.kill();
            } else {
                #[cfg(not(any(unix, windows)))]
                process.clear();
                #[cfg(windows)]
                process.clear_finished_job();
            }
        }
        if self.armed {
            #[cfg(not(windows))]
            if self.task_process.is_none() {
                self.operations.kill(self.pid);
            }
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
        task_process: Option<Arc<ShellTaskProcess>>,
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

        #[cfg(not(windows))]
        let mut child = process
            .spawn()
            .map_err(|error| BashExecError::Failed(spawn_error(&shell_config.shell, &error)))?;
        #[cfg(windows)]
        let (mut child, job) = ShellJob::spawn(&mut process)
            .map_err(|error| BashExecError::Failed(spawn_error(&shell_config.shell, &error)))?;
        #[cfg(windows)]
        let task_process = {
            let process =
                task_process.unwrap_or_else(|| Arc::new(ShellTaskProcess::new(false, true)));
            process.attach(job);
            Some(process)
        };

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
            #[cfg(not(windows))]
            if let Some(process) = &task_process {
                process.attach(ProcessTree {
                    pid,
                    platform: self.platform,
                    environment: self.environment.clone(),
                    control: self.process_control.clone(),
                });
            }
        }
        let mut kill_guard = KillOnDrop {
            operations: &self,
            task_process: task_process.as_deref(),
            pid,
            armed: true,
        };
        let result = self
            .wait_for_shell(
                &mut child,
                #[cfg(unix)]
                &mut kill_guard,
                #[cfg(not(any(unix, windows)))]
                pid,
                (on_data, data_gate),
                signal,
                (timeout, timeout_ms),
                task_process.as_deref(),
            )
            .await;
        #[cfg(windows)]
        if result.is_ok()
            && let Some(process) = &task_process
        {
            process
                .release_unmanaged_job()
                .map_err(|error| BashExecError::Failed(error.to_string()))?;
        }
        #[cfg(not(unix))]
        {
            if result.is_err()
                && let Some(process) = &task_process
            {
                process.kill();
            }
            kill_guard.armed = false;
            if let Some(pid) = pid {
                self.detached_children.untrack(pid);
            }
        }
        result
    }

    #[cfg(not(windows))]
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
        #[cfg(unix)] kill_guard: &mut KillOnDrop<'_>,
        #[cfg(not(any(unix, windows)))] pid: Option<u32>,
        (on_data, data_gate): (DataCallback, Option<Arc<DataGate>>),
        signal: Option<CancellationToken>,
        (timeout, timeout_ms): (Option<f64>, Option<f64>),
        task_process: Option<&ShellTaskProcess>,
    ) -> Result<ExecOutcome, BashExecError> {
        #[cfg(unix)]
        let pid = kill_guard
            .pid
            .ok_or_else(|| BashExecError::Failed("Shell process is unavailable".to_owned()))?;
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
        let (exited, exit_event) = oneshot::channel();
        let mut exited = Some(exited);
        let wait_for_exit = move || {
            exit_marker.store(
                u64::try_from(started.elapsed().as_micros()).unwrap_or(UNSET_MICROS - 1),
                Ordering::SeqCst,
            );
            if let Some(exited) = exited.take() {
                let cleanup = task_process.is_some_and(ShellTaskProcess::begin_foreground_cleanup);
                let event = cleanup.then_some(());
                let _ = exited.send(event);
            }
        };
        let wait = async {
            #[cfg(unix)]
            {
                wait_for_exit_and_stdio(
                    wait_for_unreaped_child(pid),
                    &mut receiver,
                    has_stdout,
                    has_stderr,
                    wait_for_exit,
                )
                .await?;
                if task_process.is_some_and(ShellTaskProcess::is_background) {
                    let group = wait_for_shell_group(pid);
                    tokio::pin!(group);
                    let mut activity_open = true;
                    loop {
                        tokio::select! {
                            result = &mut group => break result?,
                            event = receiver.recv(), if activity_open => activity_open = event.is_some(),
                        }
                    }
                }
                Ok::<_, std::io::Error>(())
            }
            #[cfg(not(unix))]
            {
                wait_for_child_exit(child, &mut receiver, has_stdout, has_stderr, wait_for_exit)
                    .await
            }
        };
        #[cfg(unix)]
        let cleanup_leftovers = |()| async move {
            if let Some(process) = task_process {
                let stopped = stop_shell_leftovers(pid, &*self.process_control).await;
                *process.stopped_leftovers.lock() = stopped;
            }
        };
        #[cfg(not(any(unix, windows)))]
        let cleanup_leftovers = |()| async {};
        #[cfg(windows)]
        let cleanup_leftovers = |()| async move {
            if let Some(process) = task_process {
                process.stop_leftovers().await;
            }
        };
        let cleanup = async {
            if let Ok(Some(exited_by)) = exit_event.await {
                cleanup_leftovers(exited_by).await;
            }
        };
        let kill_shell = || {
            #[cfg(unix)]
            self.kill(Some(pid));
            #[cfg(not(any(unix, windows)))]
            self.kill(pid);
            #[cfg(windows)]
            if let Some(process) = task_process {
                process.kill();
            }
        };
        tokio::pin!(wait, cleanup);
        let mut cleaned_up = false;
        let status = loop {
            tokio::select! {
                biased;
                status = &mut wait => break status,
                () = &mut cleanup, if !cleaned_up => cleaned_up = true,
                () = async {
                    match timeout_sleep.as_mut() {
                        Some(sleep) => sleep.await,
                        None => std::future::pending().await,
                    }
                }, if timeout_armed => {
                    timeout_armed = false;
                    timed_out = true;
                    exited_before_deadline_micros = exited_after_micros.load(Ordering::SeqCst);
                    kill_shell();
                }
                () = async {
                    match &signal {
                        Some(signal) => signal.cancelled().await,
                        None => std::future::pending().await,
                    }
                }, if abort_armed => {
                    abort_armed = false;
                    kill_shell();
                }
            }
        };
        #[cfg(unix)]
        if status
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
        {
            kill_guard.disarm();
        }
        #[cfg(unix)]
        status.map_err(|error| BashExecError::Failed(error.to_string()))?;
        #[cfg(not(unix))]
        let status = status.map_err(|error| BashExecError::Failed(error.to_string()))?;
        if !cleaned_up {
            cleanup.await;
        }
        #[cfg(unix)]
        let status = {
            kill_guard.disarm();
            child
                .wait()
                .await
                .map_err(|error| BashExecError::Failed(error.to_string()))?
        };
        drop(readers);
        if let Some(process) = task_process {
            process.record_signal_exit(signal_number(&status).is_some());
        }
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
        Box::pin(self.clone().run(command, cwd, options, None))
    }

    fn exec_with_task_process(
        &self,
        command: String,
        cwd: PathBuf,
        options: ExecOptions,
        process: Arc<ShellTaskProcess>,
    ) -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
        Box::pin(self.clone().run(command, cwd, options, Some(process)))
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
    pub description_notes: Vec<String>,
    pub truncation_description: Option<String>,
    pub background_tasks: bool,
    pub default_timeout_seconds: Option<f64>,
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
            description_notes: Vec::new(),
            truncation_description: None,
            background_tasks: true,
            default_timeout_seconds: None,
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
            .field("description_notes", &self.description_notes)
            .field("truncation_description", &self.truncation_description)
            .field("background_tasks", &self.background_tasks)
            .field("default_timeout_seconds", &self.default_timeout_seconds)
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

pub(crate) fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}

pub(crate) struct FormattedOutput {
    pub(crate) text: String,
    details: Option<Value>,
}

fn format_output(
    snapshot: &OutputSnapshot,
    last_line_bytes: usize,
    empty_text: &str,
    binary_size: Option<usize>,
) -> FormattedOutput {
    if let Some(size) = binary_size {
        let full_output = match &snapshot.full_output_file {
            Some(OutputFileResult::Saved { path }) => format!("Full output: {}", path.display()),
            Some(OutputFileResult::Failed { error }) => {
                format!("Could not save the full output: {error}")
            }
            None => "Could not save the full output: output was not saved".to_owned(),
        };
        let mut details = Map::new();
        output_file_details(snapshot, &mut details);
        return FormattedOutput {
            text: format!(
                "[binary output suppressed: {}. {full_output}]",
                format_size(size)
            ),
            details: Some(Value::Object(details)),
        };
    }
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
                format_size(truncation.max_bytes)
            ));
        }
    }
    FormattedOutput { text, details }
}

async fn shaped_output_text(
    source: FullOutputSource,
    total_lines: usize,
    total_bytes: usize,
    snapshot: &OutputSnapshot,
    output_shape: shape::OutputShape,
    power_shell: bool,
    raw_range: Range<usize>,
) -> Result<Option<String>, String> {
    let truncation = &snapshot.truncation;
    let scanned = match source {
        FullOutputSource::Memory(text) => {
            shape::scan_output(
                text.as_bytes(),
                output_shape,
                truncation.max_bytes,
                truncation.max_lines,
                true,
            )
            .await
        }
        FullOutputSource::Retained(text) => {
            shape::scan_output(
                text.as_bytes(),
                output_shape,
                truncation.max_bytes,
                truncation.max_lines,
                false,
            )
            .await
        }
        FullOutputSource::File { path, encoding } => {
            let mut file = tokio::fs::File::open(&path)
                .await
                .map_err(|error| error.to_string())?;
            if raw_range.start != 0 {
                file.seek(SeekFrom::Start(raw_range.start as u64))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            let file = file.take(raw_range.len() as u64);
            match encoding {
                Some(encoding) => {
                    shape::scan_output(
                        legacy_output_reader(file, encoding),
                        output_shape,
                        truncation.max_bytes,
                        truncation.max_lines,
                        true,
                    )
                    .await
                }
                None => {
                    shape::scan_output(
                        file,
                        output_shape,
                        truncation.max_bytes,
                        truncation.max_lines,
                        true,
                    )
                    .await
                }
            }
        }
    }
    .map_err(|error| error.to_string())?;
    let full_output = match &snapshot.full_output_file {
        Some(OutputFileResult::Saved { path }) => Ok(path_text(path)),
        Some(OutputFileResult::Failed { error }) => Err(error.clone()),
        None => Err("output was not saved".to_owned()),
    };
    Ok(shape::shape_output(
        &scanned,
        output_shape,
        &shape::ShapeLimits {
            total_lines,
            total_bytes,
            max_bytes: truncation.max_bytes,
            max_lines: truncation.max_lines,
            full_output: full_output.as_deref().map_err(String::as_str),
            power_shell,
        },
    ))
}

struct ShellToolRuntime {
    config: ShellToolConfig,
    options: BashToolOptions,
    commands: Option<Arc<BashCommands>>,
    tasks: Weak<ShellTasks>,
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
    let binary_size = output.binary_size();
    let mut details = Map::new();
    if binary_size.is_none() && snapshot.truncation.truncated {
        details.insert("truncation".into(), truncation_json(&snapshot));
    }
    output_file_details(&snapshot, &mut details);
    let text = match binary_size {
        Some(size) => format!("[binary output suppressed: {}]", format_size(size)),
        None => snapshot.content,
    };
    on_update(AgentToolResult {
        content: text_content(text),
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

fn parse_arguments(args: &Value) -> Result<(String, Option<f64>, bool), String> {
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
    let background = match args.get("background") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or("Invalid arguments: background must be a boolean")?,
    };
    Ok((command, timeout, background))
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

struct ShellExecution {
    future: BoxFuture<'static, Result<ExecOutcome, BashExecError>>,
    output: mpsc::UnboundedReceiver<Vec<u8>>,
    gate: Arc<DataGate>,
}

impl ShellExecution {
    fn new(
        operations: &dyn BashOperations,
        spawn: BashSpawnContext,
        signal: Option<CancellationToken>,
        timeout: Option<f64>,
        process: Option<Arc<ShellTaskProcess>>,
    ) -> Self {
        let (sender, output) = mpsc::unbounded_channel::<Vec<u8>>();
        let gate = Arc::new(DataGate::new(PENDING_OUTPUT_LIMIT_BYTES));
        let producer_gate = gate.clone();
        let options = ExecOptions {
            on_data: Arc::new(move |data: &[u8]| {
                producer_gate.add(data.len());
                let _ = sender.send(data.to_vec());
            }),
            data_gate: Some(gate.clone()),
            signal,
            timeout,
            env: Some(spawn.env),
        };
        let future = match process {
            Some(process) => {
                operations.exec_with_task_process(spawn.command, spawn.cwd, options, process)
            }
            None => operations.exec(spawn.command, spawn.cwd, options),
        };
        Self {
            future,
            output,
            gate,
        }
    }

    async fn run_task(mut self, task: Arc<ShellTask>, _commands: Option<BashCommandCall>) {
        let mut output_open = true;
        let result = loop {
            tokio::select! {
                chunk = self.output.recv(), if output_open => match chunk {
                    Some(chunk) => {
                        self.gate.release(chunk.len());
                        task.append_output(&chunk);
                    }
                    None => output_open = false,
                },
                result = &mut self.future => break result,
            }
        };
        while let Ok(chunk) = self.output.try_recv() {
            task.append_output(&chunk);
        }
        task.complete(result);
    }
}

impl ShellTask {
    fn append_output(&self, chunk: &[u8]) {
        self.output.lock().append(chunk);
        self.notify_output();
    }

    fn complete(&self, result: Result<ExecOutcome, BashExecError>) {
        {
            let mut output = self.output.lock();
            output.accumulator.finish();
            output.accumulator.close_temp_file();
            output.unseen.finish();
        }
        let state = match result {
            Ok(outcome) => TaskState::Exited(outcome.exit_code.unwrap_or(1)),
            Err(BashExecError::Aborted) => TaskState::Killed,
            Err(BashExecError::Timeout { .. }) => TaskState::TimedOut,
            Err(BashExecError::Failed(_)) => TaskState::Failed,
        };
        self.finish(state);
    }
}

pub(crate) struct ShellTaskOutput {
    accumulator: OutputAccumulator<'static>,
    unseen: OutputAccumulator<'static>,
    shown_bytes: usize,
    match_position: OutputMatchPosition,
    shape: shape::OutputShape,
    power_shell: bool,
}

impl ShellTaskOutput {
    fn append(&mut self, data: &[u8]) {
        let _ = self.accumulator.append(data);
        let _ = self.unseen.append(data);
    }

    pub(crate) fn shown_bytes(&self) -> usize {
        self.shown_bytes
    }

    pub(crate) fn match_offset(&self) -> usize {
        self.match_position.raw
    }

    pub(crate) fn match_preview(&self) -> Option<(&str, bool)> {
        (self.accumulator.raw_bytes() - self.match_position.raw <= DEFAULT_MAX_BYTES)
            .then(|| self.accumulator.match_retained_text(self.match_position))
    }

    pub(crate) fn match_source(&self) -> (Range<usize>, FullOutputSource, bool) {
        let (source, skipped) = match self.accumulator.output_file_result() {
            saved @ Some(OutputFileResult::Saved { .. }) => {
                (self.accumulator.task_source(saved), false)
            }
            _ => {
                let (text, skipped) = self.accumulator.match_retained_text(self.match_position);
                (FullOutputSource::Retained(text.to_owned()), skipped)
            }
        };
        (
            self.match_position.raw..self.accumulator.raw_bytes(),
            source,
            skipped,
        )
    }

    pub(crate) fn take_view(
        &mut self,
        all: bool,
        deadline: Option<Instant>,
    ) -> Option<ShellTaskView> {
        let start = if all { 0 } else { self.shown_bytes };
        let end = self.accumulator.raw_bytes();
        let view = (end != start || (start != 0 && self.unseen.has_decoded_output()))
            .then(|| self.view(start, deadline));
        self.shown_bytes = end;
        self.match_position = self.accumulator.match_position();
        self.unseen.reset_preview();
        view
    }

    fn view(&mut self, start: usize, deadline: Option<Instant>) -> ShellTaskView {
        let end = self.accumulator.raw_bytes();
        let binary_size = self.accumulator.binary_size();
        let file = self.accumulator.output_file_result();
        let output = if start == 0 {
            &mut self.accumulator
        } else {
            &mut self.unseen
        };
        let mut snapshot = output.snapshot(false);
        let source = output.task_source(file.clone());
        snapshot.full_output_file = file;
        ShellTaskView {
            snapshot,
            source,
            raw_range: start..end,
            last_line_bytes: output.last_line_bytes(),
            binary_size,
            shape: self.shape,
            power_shell: self.power_shell,
            deadline,
            preview: deadline.and_then(|_| output.retained_preview()),
        }
    }
}

pub(crate) struct ShellTaskView {
    snapshot: OutputSnapshot,
    source: FullOutputSource,
    raw_range: Range<usize>,
    last_line_bytes: usize,
    binary_size: Option<usize>,
    shape: shape::OutputShape,
    power_shell: bool,
    deadline: Option<Instant>,
    preview: Option<String>,
}

impl ShellTaskView {
    pub(crate) async fn format(self) -> FormattedOutput {
        let mut formatted = format_output(
            &self.snapshot,
            self.last_line_bytes,
            "(no output)",
            self.binary_size,
        );
        if self.binary_size.is_none() && self.shape.reshapes() && self.snapshot.truncation.truncated
        {
            let render = |source, shape| {
                shaped_output_text(
                    source,
                    self.snapshot.truncation.total_lines,
                    self.snapshot.truncation.total_bytes,
                    &self.snapshot,
                    shape,
                    self.power_shell,
                    self.raw_range.clone(),
                )
            };
            let shaped = match self.deadline {
                None => render(self.source, self.shape).await,
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline, render(self.source, self.shape)).await {
                        Ok(shaped) => shaped,
                        Err(_) => match self.preview {
                            Some(preview) if self.shape.kind != BashOutputShape::Tail => {
                                let preview_shape =
                                    if preview.len() == self.snapshot.truncation.total_bytes {
                                        self.shape
                                    } else {
                                        shape::OutputShape {
                                            kind: BashOutputShape::Middle,
                                            ..self.shape
                                        }
                                    };
                                render(FullOutputSource::Memory(preview), preview_shape).await
                            }
                            _ => Ok(None),
                        },
                    }
                }
            };
            if let Ok(Some(shaped)) = shaped {
                formatted.text = shaped;
            }
        }
        formatted
    }
}

struct ShellDetach<'a> {
    process: &'a ShellTaskProcess,
    bridge_call: Option<&'a BashCommandCall>,
    delay: Duration,
    on_output: bool,
    cancel: &'a CancellationToken,
}

async fn collect_foreground(
    shell: &mut ShellExecution,
    output: &mut OutputAccumulator<'_>,
    update: &mut UpdateState,
    on_update: &AgentToolUpdateCallback,
    signal: Option<&CancellationToken>,
    detach: Option<ShellDetach<'_>>,
) -> Result<Option<Result<ExecOutcome, BashExecError>>, String> {
    let detach_timer = async {
        let Some(detach) = &detach else {
            return std::future::pending().await;
        };
        let deadline = detach.process.started().await + detach.delay;
        if let Some(call) = detach.bridge_call {
            return call.auto_detach(deadline, || detach.process.detach()).await;
        }
        tokio::time::sleep_until(deadline).await;
        detach.process.detach()
    };
    tokio::pin!(detach_timer);
    let mut receiver_open = true;
    let mut can_detach = detach.is_some();
    loop {
        tokio::select! {
            biased;
            () = async {
                if let Some(signal) = signal {
                    signal.cancelled().await;
                }
            }, if can_detach && signal.is_some() => {
                can_detach = false;
                if let Some(detach) = &detach {
                    detach.cancel.cancel();
                }
            },
            result = &mut shell.future => break Ok(Some(result)),
            detached = &mut detach_timer, if can_detach => {
                if detached {
                    break Ok(None);
                }
                can_detach = false;
            },
            chunk = shell.output.recv(), if receiver_open => match chunk {
                Some(chunk) => {
                    shell.gate.release(chunk.len());
                    output.append(&chunk)?;
                    schedule_output_update(update, output, on_update);
                    if can_detach && detach.as_ref().is_some_and(|detach| detach.on_output) {
                        break Ok(None);
                    }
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
                emit_output_update(update, output, on_update);
            },
        }
    }
}

async fn run_shell_tool(
    runtime: Arc<ShellToolRuntime>,
    execution: ToolExecution,
    ctx: ExtensionToolContext,
) -> Result<AgentToolResult, String> {
    let (command, timeout, background) = parse_arguments(&execution.args)?;
    let options = &runtime.options;
    let timeout = timeout.or(options.default_timeout_seconds);
    let environment = ctx.session.environment()?;
    let cwd = ctx.session.cwd()?;
    let tasks = runtime.tasks.upgrade().filter(|_| {
        (background || timeout.is_none())
            && options.operations.is_none()
            && options.output_file_system.is_none()
    });
    if background && tasks.is_none() {
        return Err(
            "Background tasks require a local shell with Pixy commands enabled.".to_owned(),
        );
    }
    let task_process = Arc::new(ShellTaskProcess::new(background, options.background_tasks));
    let task_signal = tasks.as_ref().map(|_| CancellationToken::new());
    let shell_signal = task_signal.as_ref().or(execution.signal.as_ref());
    let ops: Arc<dyn BashOperations> = match &options.operations {
        Some(operations) => operations.clone(),
        None => (runtime.config.local_operations)(&environment, options),
    };
    let task_command = tasks.as_ref().map(|_| command.clone());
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
    let (spawn_context, commands) = {
        let mut spawn_context = spawn_context;
        let commands = match &runtime.commands {
            Some(commands) => Some(
                commands
                    .begin(
                        execution.tool_call_id.clone(),
                        shell_signal,
                        &mut spawn_context.env,
                    )
                    .await?,
            ),
            None => None,
        };
        (spawn_context, commands)
    };
    let command_shell = is_command_shell_tool(runtime.config.name);
    let power_shell = runtime.config.name == ToolName::Powershell.as_str();
    let settings = command_shell.then(|| ctx.session.settings().ok()).flatten();
    let bash_settings = settings.as_ref().map(effective_bash_settings);
    let search_no_match_ok = bash_settings
        .as_ref()
        .is_some_and(|settings| settings.get("noMatch").and_then(Value::as_str) == Some("ok"))
        && no_match::is_single_search(&spawn_context.command, power_shell);
    let output_shape = bash_settings
        .as_deref()
        .map(shape::OutputShape::from_bash_settings)
        .unwrap_or_default();

    let output_options = OutputAccumulatorOptions {
        temp_file_prefix: Some(runtime.config.temp_file_prefix.to_owned()),
        max_bytes: output_shape.inline_bytes,
        max_lines: (output_shape.kind == BashOutputShape::Middle).then_some(usize::MAX),
        fallback_encoding: oem_output_encoding(),
    };
    let temp = temp_dir(HostPlatform::current(), &environment);
    let mut task_output = tasks.as_ref().map(|_| {
        let mut output =
            OutputAccumulator::new(&StdOutputFileSystem, temp.clone(), output_options.clone());
        if output_shape.kind != BashOutputShape::Tail {
            output.retain_preview_head();
        }
        output
    });
    let mut ordinary_output = task_output.is_none().then(|| {
        let file_system = options
            .output_file_system
            .as_deref()
            .unwrap_or(&StdOutputFileSystem);
        OutputAccumulator::new(file_system, temp, output_options)
    });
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
    let start_time = SystemTime::now();
    let mut shell = ShellExecution::new(
        &*ops,
        spawn_context,
        shell_signal.cloned(),
        timeout,
        Some(task_process.clone()),
    );
    let exec_result = if let Some(output) = task_output.as_mut() {
        let detach = tasks
            .as_ref()
            .zip(task_signal.as_ref())
            .map(|(tasks, cancel)| ShellDetach {
                process: &task_process,
                bridge_call: commands.as_ref().filter(|_| !background),
                delay: if background {
                    BACKGROUND_START_LIMIT
                } else {
                    tasks.foreground_limit()
                },
                on_output: background,
                cancel,
            });
        collect_foreground(
            &mut shell,
            output,
            &mut update,
            &on_update,
            execution.signal.as_ref(),
            detach,
        )
        .await?
    } else {
        let output = ordinary_output
            .as_mut()
            .ok_or("Shell output is unavailable")?;
        collect_foreground(&mut shell, output, &mut update, &on_update, None, None).await?
    };
    if (exec_result.is_none()
        || background
            && matches!(
                &exec_result,
                Some(Ok(_)) | Some(Err(BashExecError::Timeout { .. }))
            ))
        && let (Some(tasks), Some(command), Some(mut accumulator), Some(bridge_call)) = (
            tasks.as_ref(),
            task_command,
            task_output.take(),
            commands.as_ref(),
        )
    {
        for _ in 0..shell.output.len() {
            if let Ok(chunk) = shell.output.try_recv() {
                shell.gate.release(chunk.len());
                accumulator.append(&chunk)?;
            }
        }
        accumulator.persist();
        let mut output = ShellTaskOutput {
            unseen: accumulator.new_preview(),
            shown_bytes: accumulator.raw_bytes(),
            match_position: accumulator.match_position(),
            accumulator,
            shape: output_shape,
            power_shell,
        };
        let view = output.view(0, None);
        let mut details = Map::new();
        output_file_details(&view.snapshot, &mut details);
        let images = bridge_call.close_image_attachments();
        let task = Arc::new(ShellTask::new(
            bridge_call.generation(),
            command,
            start_time,
            task_process,
            output,
        ));
        let id = tasks.insert(task.clone())?;
        if let Some(result) = exec_result {
            task.complete(result);
        } else {
            tokio::spawn(shell.run_task(task, commands));
        }
        let formatted = view.format().await;
        if let Some(Value::Object(formatted_details)) = formatted.details {
            details.extend(formatted_details);
        }
        details.insert("taskId".into(), json!(id));
        return Ok(AgentToolResult {
            content: shell_result_content(
                append_status(
                    &formatted.text,
                    &format!(
                        "Task {id}. Follow with `pixy task output {id}` or `pixy task wait {id}`."
                    ),
                ),
                images,
            ),
            details: Some(Value::Object(details)),
            ..AgentToolResult::default()
        });
    }
    let exec_result = exec_result.ok_or("Shell task is unavailable")?;
    let mut output = ordinary_output
        .or(task_output)
        .ok_or("Shell output is unavailable")?;
    let output = &mut output;
    let images = commands.map(BashCommandCall::finish).unwrap_or_default();
    while let Ok(chunk) = shell.output.try_recv() {
        output.append(&chunk)?;
        schedule_output_update(&mut update, output, &on_update);
    }
    drop(shell);

    output.finish();
    update.deadline = None;
    emit_output_update(&mut update, output, &on_update);
    output.close_temp_file();
    let snapshot = output.snapshot(true);
    let binary_size = output.binary_size();
    let shaped_text =
        if binary_size.is_none() && output_shape.reshapes() && snapshot.truncation.truncated {
            shaped_output_text(
                output.full_output_source(),
                output.total_lines(),
                output.total_bytes(),
                &snapshot,
                output_shape,
                power_shell,
                0..output.raw_bytes(),
            )
            .await?
        } else {
            None
        };

    let leftover_notice = match *task_process.stopped_leftovers.lock() {
        Some(0) => None,
        Some(1) => Some("Stopped 1 background process.".to_owned()),
        Some(count) => Some(format!("Stopped {count} background processes.")),
        None => Some("Stopped at least 1 background process.".to_owned()),
    }
    .map(|mut notice| {
        if runtime.commands.is_some() {
            notice.push_str(" Use `background: true` for long-running processes.");
        }
        notice
    });
    let with_leftover_notice = |text: String| match leftover_notice.as_deref() {
        Some(notice) => append_status(&text, notice),
        None => text,
    };
    let exit_code = match exec_result {
        Ok(outcome) => outcome.exit_code,
        Err(error) => {
            let FormattedOutput { text, .. } =
                format_output(&snapshot, output.last_line_bytes(), "", binary_size);
            let text = shaped_text.unwrap_or(text);
            let message = match error {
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
            };
            return shell_error(with_leftover_notice(message), images);
        }
    };

    let no_matches = search_no_match_ok && exit_code == Some(1) && !output.has_decoded_output();
    let empty_text = if no_matches {
        "(no matches)"
    } else {
        "(no output)"
    };
    let FormattedOutput {
        text: output_text,
        details,
    } = format_output(&snapshot, output.last_line_bytes(), empty_text, binary_size);
    let output_text = shaped_text.unwrap_or(output_text);
    let Some(exit_code) = exit_code else {
        let message = append_status(&output_text, "Command terminated without an exit code");
        return shell_error(with_leftover_notice(message), images);
    };
    let exit_code = if no_matches { 0 } else { exit_code };
    let wall_time_seconds = round_to_tenths(started.elapsed().as_secs_f64());
    let full_output = if binary_size.is_some() {
        FullOutput {
            content: output_text.clone(),
            truncated: true,
        }
    } else {
        output
            .read_full_output(STRUCTURED_OUTPUT_MAX_BYTES)
            .await
            .map_err(|error| error.to_string())?
    };
    let mut structured = Map::new();
    let structured_output = if no_matches {
        output_text.clone()
    } else {
        full_output.content
    };
    structured.insert("output".into(), Value::String(structured_output));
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
            content: shell_result_content(
                with_leftover_notice(append_status(
                    &output_text,
                    &format!("Command exited with code {exit_code}"),
                )),
                images,
            ),
            details,
            structured_content: Some(Value::Object(structured)),
            is_error: Some(true),
            ..AgentToolResult::default()
        });
    }
    Ok(AgentToolResult {
        content: shell_result_content(with_leftover_notice(output_text), images),
        details,
        structured_content: Some(Value::Object(structured)),
        ..AgentToolResult::default()
    })
}

fn shell_error(message: String, images: Vec<InputContent>) -> Result<AgentToolResult, String> {
    if images.is_empty() {
        return Err(message);
    }
    Ok(AgentToolResult {
        content: shell_result_content(message, images),
        is_error: Some(true),
        ..AgentToolResult::default()
    })
}

fn shell_result_content(text: String, images: Vec<InputContent>) -> Option<Vec<InputContent>> {
    let mut content = vec![InputContent::Text(TextContent {
        text,
        text_signature: None,
    })];
    content.extend(images);
    Some(content)
}

pub fn create_shell_tool_definition(
    config: &ShellToolConfig,
    options: Option<&BashToolOptions>,
) -> ToolDefinition {
    shell_tool_definition(config, options, None, Weak::new())
}

pub(super) fn shell_tool_definition(
    config: &ShellToolConfig,
    options: Option<&BashToolOptions>,
    commands: Option<Arc<BashCommands>>,
    tasks: Weak<ShellTasks>,
) -> ToolDefinition {
    let has_commands = commands.is_some();
    let options = options.cloned().unwrap_or_default();
    let tasks = if has_commands && options.background_tasks {
        tasks
    } else {
        Weak::new()
    };
    let expose_session_environment = options.expose_session_environment;
    let truncation = options.truncation_description.clone().unwrap_or_else(|| {
        format!(
            "Output is truncated to last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). If truncated, full output is saved to a temp file.",
            DEFAULT_MAX_BYTES / 1024
        )
    });
    let timeout_description = options.default_timeout_seconds.map_or_else(
        || "Timeout in seconds (optional, no default timeout)".to_owned(),
        |seconds| {
            format!(
                "Timeout in seconds (optional, default: {})",
                js_number(seconds)
            )
        },
    );
    let mut definition = declared_tool(
        config.name,
        format!(
            "Execute a {} command in the current working directory. Returns stdout and stderr. {truncation} Optionally provide a timeout in seconds.",
            config.shell_name
        ),
        json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": {"type": "string", "description": "Shell command to execute"},
                "timeout": {"type": "number", "description": timeout_description}
            }
        }),
    );
    if tasks.strong_count() != 0 {
        Arc::make_mut(&mut definition.declaration).parameters["properties"]["background"] =
            json!({"type": "boolean", "description": "Start as a background task (optional)"});
    }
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
    if !options.description_notes.is_empty() {
        let description = &mut Arc::make_mut(&mut definition.declaration).description;
        for note in &options.description_notes {
            description.push('\n');
            description.push_str(note);
        }
    }
    if has_commands {
        use crate::core::extensions::ToolReach;
        definition.options.reaches_tools = Some(Arc::new(|_| ToolReach::All));
    }
    let runtime = Arc::new(ShellToolRuntime {
        config: config.clone(),
        options,
        commands,
        tasks,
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
    bash_tool_definition(options, None, Weak::new())
}

pub(crate) fn bash_tool_definition(
    options: Option<&BashToolOptions>,
    commands: Option<Arc<BashCommands>>,
    tasks: Weak<ShellTasks>,
) -> ToolDefinition {
    shell_tool_definition(
        &ShellToolConfig {
            name: ToolName::Bash.as_str(),
            label: ToolName::Bash.as_str(),
            shell_name: "bash",
            contribution: BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
            temp_file_prefix: TEMP_BASH_PREFIX,
            local_operations: local_bash_operations,
        },
        options,
        commands,
        tasks,
    )
}

pub(crate) fn bash_truncation_description(settings: &Value) -> Option<String> {
    let shape = shape::OutputShape::from_bash_settings(settings);
    let size = || format_size(shape.inline_bytes.unwrap_or(DEFAULT_MAX_BYTES));
    match shape.kind {
        BashOutputShape::Tail => None,
        BashOutputShape::HeadTail => Some(format!(
            "Long output keeps its first and last lines within {}, with the omitted line range and the path of the saved full output.",
            size()
        )),
        BashOutputShape::Middle => Some(format!(
            "Long output keeps its first and last halves within {}, with the path of the saved full output.",
            size()
        )),
    }
}

pub(crate) fn bash_description_notes(
    settings: &Value,
    environment: &SessionEnvironment,
    shell_path: Option<&str>,
    shell: ToolName,
) -> Vec<String> {
    let enabled = |key| settings.get(key) == Some(&Value::Bool(true));
    let power_shell = shell == ToolName::Powershell;
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        arch => arch,
    };
    let platform = HostPlatform::current();
    let note = match platform {
        HostPlatform::Darwin => format!(
            "Runs on macOS ({arch}): BSD userland (no GNU-only flags such as cat -A, sed -i without '', ls DIR -la order)."
        ),
        HostPlatform::Linux => format!("Runs on Linux ({arch}) with GNU userland."),
        HostPlatform::Win32 => {
            let context = ShellContext {
                platform,
                environment,
                probe: &SystemShellProbe::for_session(environment),
            };
            let config = if power_shell {
                get_power_shell_config(&context)
            } else {
                get_shell_config(&context, shell_path)
            };
            match config {
                Ok(config) => {
                    let shell = Path::new(&config.shell)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(shell.as_str())
                        .replace(['\r', '\n'], " ");
                    format!("Runs on Windows ({arch}) with {shell}.")
                }
                Err(_) if power_shell => {
                    format!("Runs on Windows ({arch}). PowerShell unavailable.")
                }
                Err(_) => format!("Runs on Windows ({arch}). Bash shell unavailable."),
            }
        }
        HostPlatform::Android => format!("Runs on Android ({arch})."),
        HostPlatform::Other => format!("Runs on {} ({arch}).", std::env::consts::OS),
    };
    let mut notes = vec![note];
    if enabled("heredocHint") {
        notes.push(if power_shell {
            "For multi-line programs or text containing quotes, use a single-quoted here-string (@'...'@ on its own lines) piped to the program instead of -c/-e strings.".to_owned()
        } else {
            "For multi-line programs or text containing quotes, use a quoted heredoc (python3 - <<'PY' ... PY) instead of -c/-e strings.".to_owned()
        });
    }
    if bash_commands_enabled(settings) {
        const COMMANDS_NOTE: &str = "Pixy commands in this shell: webfetch URL (use instead of curl for pages); pixy tool --list | pixy tool NAME --help for other tools (images from read are attached).";
        const TASKS_NOTE: &str =
            " Set `background: true` to start a task. Manage tasks with `pixy task`.";
        const MCP_NOTE: &str = "MCP servers the person has set up are reached from this shell: `mcp list` lists their tools, `mcp describe SERVER TOOL` shows one with its input schema, and";
        let tasks_note = if bash_background_tasks_enabled(settings) {
            TASKS_NOTE
        } else {
            ""
        };
        notes.push(match bash_commands_note(settings) {
            Some(note) => note.to_owned(),
            None if power_shell => format!("{COMMANDS_NOTE}{tasks_note} {MCP_NOTE} `'<JSON arguments>' | mcp call SERVER TOOL` calls it with the JSON on stdin."),
            None => format!("{COMMANDS_NOTE}{tasks_note} {MCP_NOTE} `mcp call SERVER TOOL '<JSON arguments>'` calls it."),
        });
        if enabled("imageHint") {
            notes.push(BASH_IMAGE_HINT.to_owned());
        }
    }
    if enabled("detachHint") {
        notes.push(if power_shell {
            "For a job that should keep running, start it detached with Start-Process, use -RedirectStandardOutput and -RedirectStandardError to log to files, then read the logs later.".to_owned()
        } else {
            "For a job that should keep running, start it detached and log to a file: nohup CMD > LOG 2>&1 &  then read LOG later.".to_owned()
        });
    }
    notes
}

pub(crate) const BASH_IMAGE_HINT: &str = "To look at an image file, run pixy tool read --path FILE: the image is attached for you to see.";

pub(crate) fn bash_commands_enabled(settings: &Value) -> bool {
    settings.get("commands") == Some(&Value::Bool(true))
}
