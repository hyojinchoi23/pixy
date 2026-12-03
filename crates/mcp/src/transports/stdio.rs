use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::watch;

use super::lines::{JsonRpcLineReader, JsonRpcLineReaderOptions, StderrTail};
use super::transport::{
    McpTransport, McpTransportCloseListener, McpTransportErrorListener,
    McpTransportMessageListener, McpTransportSendOptions, TransportEvents,
};
use crate::abort::Dispose;
use crate::protocol::jsonrpc::{JsonRpcMessage, McpFailure};

const DEFAULT_CLOSE_TIMEOUT_MS: u64 = 2_000;
const STDIN_CLOSE_GRACE_MS: u64 = 500;
const USE_PROCESS_GROUPS: bool = cfg!(unix);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KillSignal {
    Term,
    Kill,
}

#[cfg(unix)]
fn kill_process_tree(pid: u32, signal: KillSignal) {
    let signal = match signal {
        KillSignal::Term => libc::SIGTERM,
        KillSignal::Kill => libc::SIGKILL,
    };
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    if pid <= 1 {
        return;
    }
    // SAFETY: kill(2) takes plain integers and has no memory-safety preconditions.
    unsafe {
        libc::kill(-pid, signal);
    }
}

#[cfg(windows)]
fn kill_process_tree(pid: u32, _signal: KillSignal) {
    let _ = std::process::Command::new("taskkill")
        .args(["/pid", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn env_value<'a>(
    env: &'a IndexMap<String, String>,
    name: &str,
    case_insensitive: bool,
) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| {
            if case_insensitive {
                key.eq_ignore_ascii_case(name)
            } else {
                key.as_str() == name
            }
        })
        .map(|(_, value)| value.as_str())
}

pub fn resolve_windows_command(
    command: &str,
    cwd: Option<&Path>,
    path: Option<&str>,
    pathext: Option<&str>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let extensions: Vec<String> = pathext
        .filter(|value| !value.is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(str::to_owned)
        .collect();
    let has_separator = command.contains('/') || command.contains('\\');
    let command_path = Path::new(command);
    let has_extension = command_path.extension().is_some();
    let try_in = |directory: &Path| -> Option<PathBuf> {
        let base = directory.join(command);
        if has_extension && is_file(&base) {
            return Some(base);
        }
        extensions.iter().find_map(|extension| {
            let mut name = base.clone().into_os_string();
            name.push(extension);
            let candidate = PathBuf::from(name);
            is_file(&candidate).then_some(candidate)
        })
    };
    if has_separator || command_path.is_absolute() {
        let directory = if command_path.is_absolute() {
            PathBuf::new()
        } else {
            cwd.map(Path::to_path_buf).unwrap_or_default()
        };
        return try_in(&directory);
    }
    cwd.into_iter()
        .map(Path::to_path_buf)
        .chain(
            path.unwrap_or_default()
                .split(';')
                .filter(|directory| !directory.is_empty())
                .map(|directory| {
                    let directory = PathBuf::from(directory.trim_matches('"'));
                    match cwd {
                        Some(cwd) if directory.is_relative() => cwd.join(directory),
                        _ => directory,
                    }
                }),
        )
        .find_map(|directory| try_in(&directory))
}

fn resolve_program(options: &StdioTransportOptions) -> PathBuf {
    if !cfg!(windows) {
        return PathBuf::from(&options.command);
    }
    let empty = IndexMap::new();
    let env = options.env.as_ref().unwrap_or(&empty);
    let path = env_value(env, "PATH", true);
    if path.is_none() && options.inherit_env != Some(false) {
        return PathBuf::from(&options.command);
    }
    resolve_windows_command(
        &options.command,
        options.cwd.as_deref().map(Path::new),
        path,
        env_value(env, "PATHEXT", true),
        Path::is_file,
    )
    .unwrap_or_else(|| PathBuf::from(&options.command))
}

fn spawn_error_text(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".to_owned(),
        std::io::ErrorKind::PermissionDenied => "EACCES".to_owned(),
        _ => error.to_string(),
    }
}

#[derive(Clone, Default)]
pub struct StdioTransportOptions {
    pub command: String,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub env: Option<IndexMap<String, String>>,
    pub inherit_env: Option<bool>,
    /// `true` passes the server's stderr through to the host's instead of capturing it.
    pub inherit_stderr: bool,
    pub on_stderr: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub max_message_bytes: Option<usize>,
    pub max_stderr_bytes: Option<usize>,
    /// Time to wait for the server to exit after SIGTERM before sending SIGKILL. Default: 2000.
    pub close_timeout_ms: Option<u64>,
}

impl StdioTransportOptions {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            ..Self::default()
        }
    }
}

struct StdioState {
    pid: Option<u32>,
    started: bool,
    closed: bool,
}

struct StdioShared {
    events: TransportEvents,
    lines: Arc<Mutex<JsonRpcLineReader>>,
    state: Mutex<StdioState>,
    child_closed: watch::Sender<bool>,
    close_done: watch::Sender<bool>,
}

struct StdioInner {
    options: StdioTransportOptions,
    shared: Arc<StdioShared>,
    stderr: StderrTail,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Drop for StdioInner {
    fn drop(&mut self) {
        if USE_PROCESS_GROUPS && !*self.shared.child_closed.borrow() {
            let pid = lock(&self.shared.state).pid;
            if let Some(pid) = pid {
                kill_process_tree(pid, KillSignal::Term);
            }
        }
    }
}

impl StdioInner {
    async fn shutdown(&self, pid: u32) {
        let mut closed = self.shared.child_closed.subscribe();
        let close_timeout_ms = self
            .options
            .close_timeout_ms
            .unwrap_or(DEFAULT_CLOSE_TIMEOUT_MS);
        let grace = STDIN_CLOSE_GRACE_MS.min(close_timeout_ms);
        let release_stdin = async {
            drop(self.stdin.lock().await.take());
            std::future::pending::<()>().await;
        };
        let escalate = async {
            tokio::time::sleep(Duration::from_millis(grace)).await;
            kill_process_tree(pid, KillSignal::Term);
            tokio::time::sleep(Duration::from_millis(close_timeout_ms)).await;
            kill_process_tree(pid, KillSignal::Kill);
            std::future::pending::<()>().await;
        };
        tokio::select! {
            _ = closed.wait_for(|closed| *closed) => {}
            () = escalate => {}
            () = release_stdin => {}
        }
        kill_process_tree(pid, KillSignal::Term);
    }
}

#[derive(Clone)]
pub struct StdioTransport(Arc<StdioInner>);

impl StdioTransport {
    pub fn new(options: StdioTransportOptions) -> Self {
        let events = TransportEvents::new();
        let reader = JsonRpcLineReader::new(JsonRpcLineReaderOptions {
            max_message_bytes: options.max_message_bytes,
            max_stderr_bytes: options.max_stderr_bytes,
            on_stderr: options.on_stderr.clone(),
            on_message: {
                let events = events.clone();
                Box::new(move |message| events.emit_message(message))
            },
            on_error: {
                let events = events.clone();
                Box::new(move |error| events.emit_error(error))
            },
        });
        let stderr = reader.stderr_tail();
        let (child_closed, _) = watch::channel(false);
        let (close_done, _) = watch::channel(false);
        Self(Arc::new(StdioInner {
            options,
            shared: Arc::new(StdioShared {
                events,
                lines: Arc::new(Mutex::new(reader)),
                state: Mutex::new(StdioState {
                    pid: None,
                    started: false,
                    closed: false,
                }),
                child_closed,
                close_done,
            }),
            stderr,
            stdin: tokio::sync::Mutex::new(None),
        }))
    }

    pub fn options(&self) -> &StdioTransportOptions {
        &self.0.options
    }

    pub fn pid(&self) -> Option<u32> {
        lock(&self.0.shared.state).pid
    }

    pub fn stderr(&self) -> String {
        self.0.stderr.text()
    }
}

fn io_failure(error: &std::io::Error) -> McpFailure {
    McpFailure::Io {
        message: error.to_string(),
        broken_pipe: error.kind() == std::io::ErrorKind::BrokenPipe,
    }
}

async fn pump(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    feed: impl Fn(&[u8]),
    events: TransportEvents,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => feed(&buffer[..count]),
            Err(error) => {
                events.emit_error(io_failure(&error));
                break;
            }
        }
    }
}

impl McpTransport for StdioTransport {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            {
                let mut state = lock(&self.0.shared.state);
                if state.started {
                    return Err(McpFailure::other("MCP stdio transport already started"));
                }
                if state.closed {
                    return Err(McpFailure::closed());
                }
                state.started = true;
            }
            let options = &self.0.options;
            let mut command = Command::new(resolve_program(options));
            command.args(options.args.iter().flatten());
            if let Some(cwd) = &options.cwd {
                command.current_dir(cwd);
            }
            if options.inherit_env == Some(false) {
                command.env_clear();
            }
            for (name, value) in options.env.iter().flatten() {
                command.env(name, value);
            }
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(
                if options.inherit_stderr {
                    Stdio::inherit()
                } else {
                    Stdio::piped()
                },
            );
            #[cfg(unix)]
            command.process_group(0);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            let mut child = command.spawn().map_err(|error| McpFailure::Io {
                message: format!("spawn {} {}", options.command, spawn_error_text(&error)),
                broken_pipe: false,
            })?;
            {
                let mut state = lock(&self.0.shared.state);
                if state.closed {
                    if let Some(pid) = child.id() {
                        kill_process_tree(pid, KillSignal::Kill);
                    }
                    let _ = child.start_kill();
                    return Err(McpFailure::closed());
                }
                state.pid = child.id();
            }
            *self.0.stdin.lock().await = child.stdin.take();

            let mut readers = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                let lines = self.0.shared.lines.clone();
                readers.push(tokio::spawn(pump(
                    stdout,
                    move |bytes| lock(&lines).read_stdout(bytes),
                    self.0.shared.events.clone(),
                )));
            }
            if let Some(stderr) = child.stderr.take() {
                let lines = self.0.shared.lines.clone();
                readers.push(tokio::spawn(pump(
                    stderr,
                    move |bytes| lock(&lines).read_stderr(bytes),
                    self.0.shared.events.clone(),
                )));
            }
            let inner = self.0.shared.clone();
            tokio::spawn(async move {
                let _ = child.wait().await;
                for reader in readers {
                    let _ = reader.await;
                }
                lock(&inner.state).pid = None;
                lock(&inner.lines).end();
                inner.child_closed.send_replace(true);
                inner.events.emit_close();
            });
            Ok(())
        })
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        _options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            {
                let state = lock(&self.0.shared.state);
                if !state.started || state.closed {
                    return Err(McpFailure::closed());
                }
            }
            let payload = format!("{}\n", message.to_json());
            let mut stdin = self.0.stdin.lock().await;
            let Some(stdin) = stdin.as_mut() else {
                return Err(McpFailure::closed());
            };
            stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|error| io_failure(&error))?;
            stdin.flush().await.map_err(|error| io_failure(&error))
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let (first, pid) = {
                let mut state = lock(&self.0.shared.state);
                let first = !state.closed;
                state.closed = true;
                (first, state.pid)
            };
            if first {
                match pid {
                    None => {
                        self.0.shared.events.emit_close();
                        self.0.shared.close_done.send_replace(true);
                    }
                    Some(pid) => {
                        let inner = self.0.clone();
                        tokio::spawn(async move {
                            inner.shutdown(pid).await;
                            inner.shared.close_done.send_replace(true);
                        });
                    }
                }
            }
            let mut done = self.0.shared.close_done.subscribe();
            let _ = done.wait_for(|done| *done).await;
        })
    }

    fn on_message(&self, listener: McpTransportMessageListener) -> Dispose {
        self.0.shared.events.on_message(listener)
    }

    fn on_error(&self, listener: McpTransportErrorListener) -> Dispose {
        self.0.shared.events.on_error(listener)
    }

    fn on_close(&self, listener: McpTransportCloseListener) -> Dispose {
        self.0.shared.events.on_close(listener)
    }
}
