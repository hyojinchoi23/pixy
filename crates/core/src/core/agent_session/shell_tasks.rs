use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader, SeekFrom},
    sync::watch,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use crate::utils::shell::{ShellJob, stop_shell_leftovers};
use crate::{
    cli::tool_command::{Response, task_match_regex},
    core::tools::{
        bash::{ShellTaskOutput, append_status},
        output_accumulator::{FullOutputSource, Utf8StreamDecoder},
        truncate::DEFAULT_MAX_BYTES,
    },
};
#[cfg(not(windows))]
use crate::{
    core::session_environment::SessionEnvironment,
    utils::{
        platform::HostPlatform,
        shell::{ProcessControl, kill_process_tree},
    },
};

const FOREGROUND_LIMIT: Duration = Duration::from_secs(120);
const DEFAULT_WAIT: Duration = Duration::from_secs(300);
const KILL_CONFIRMATION_WAIT: Duration = Duration::from_secs(30);
pub(super) const TASK_NOTICE_GROUP: &str = "shellTasks";

pub struct ShellTaskProcess {
    tree: Mutex<Option<ProcessTree>>,
    started: watch::Sender<Option<Instant>>,
    phase: Mutex<ShellPhase>,
    pub(crate) stopped_leftovers: Mutex<Option<usize>>,
    signalled: AtomicBool,
}

#[derive(PartialEq, Eq)]
enum ShellPhase {
    Unmanaged,
    Foreground,
    FinishingForeground,
    Background,
}

#[cfg(windows)]
type ProcessTree = ShellJob;

#[cfg(not(windows))]
pub(crate) struct ProcessTree {
    pub pid: u32,
    pub platform: HostPlatform,
    pub environment: SessionEnvironment,
    pub control: Arc<dyn ProcessControl>,
}

impl ShellTaskProcess {
    pub(crate) fn new(background: bool, managed: bool) -> Self {
        Self {
            tree: Mutex::new(None),
            started: watch::Sender::new(None),
            phase: Mutex::new(if !managed {
                ShellPhase::Unmanaged
            } else if background {
                ShellPhase::Background
            } else {
                ShellPhase::Foreground
            }),
            stopped_leftovers: Mutex::new(Some(0)),
            signalled: AtomicBool::new(false),
        }
    }

    pub(crate) fn attach(&self, tree: ProcessTree) {
        *self.tree.lock() = Some(tree);
        self.started.send_replace(Some(Instant::now()));
    }

    #[cfg(not(windows))]
    pub(crate) fn clear(&self) {
        self.tree.lock().take();
    }

    #[cfg(windows)]
    pub(crate) fn release_unmanaged_job(&self) -> std::io::Result<()> {
        if *self.phase.lock() == ShellPhase::Unmanaged
            && let Some(job) = self.tree.lock().take()
        {
            job.preserve_leftovers()?;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn clear_finished_job(&self) {
        let mut job = self.tree.lock();
        if job
            .as_ref()
            .is_some_and(|job| matches!(job.active_processes(), Ok(0)))
        {
            job.take();
        }
    }

    #[cfg(windows)]
    pub(crate) async fn stop_leftovers(&self) {
        let has_leftovers = self
            .tree
            .lock()
            .as_ref()
            .is_some_and(|job| !matches!(job.active_processes(), Ok(0)));
        if has_leftovers {
            tokio::time::sleep(crate::utils::child_process::EXIT_STDIO_GRACE).await;
        }
        if let Some(job) = self.tree.lock().take() {
            *self.stopped_leftovers.lock() = stop_shell_leftovers(&job);
        }
    }

    #[cfg(unix)]
    pub(crate) fn is_background(&self) -> bool {
        *self.phase.lock() == ShellPhase::Background
    }

    pub(crate) async fn started(&self) -> Instant {
        let mut started = self.started.subscribe();
        let _ = started.wait_for(Option::is_some).await;
        (*started.borrow()).unwrap_or_else(Instant::now)
    }

    pub(crate) fn detach(&self) -> bool {
        let mut phase = self.phase.lock();
        match *phase {
            ShellPhase::Unmanaged | ShellPhase::FinishingForeground => false,
            ShellPhase::Foreground | ShellPhase::Background => {
                *phase = ShellPhase::Background;
                true
            }
        }
    }

    pub(crate) fn begin_foreground_cleanup(&self) -> bool {
        let mut phase = self.phase.lock();
        if *phase != ShellPhase::Foreground {
            return false;
        }
        *phase = ShellPhase::FinishingForeground;
        true
    }

    pub(crate) fn record_signal_exit(&self, signalled: bool) {
        self.signalled.store(signalled, Ordering::Relaxed);
    }

    #[cfg(not(windows))]
    pub(crate) fn kill(&self) {
        let mut tree = self.tree.lock();
        if let Some(tree) = tree.take() {
            kill_process_tree(tree.pid, tree.platform, &tree.environment, &*tree.control);
        }
    }

    #[cfg(windows)]
    pub(crate) fn kill(&self) {
        self.tree.lock().take();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskState {
    Running,
    Exited(i32),
    Killed,
    KilledWithCode(i32),
    TimedOut,
    Failed,
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Running => f.write_str("running"),
            Self::Exited(code) => write!(f, "exited with code {code}"),
            Self::Killed => f.write_str("killed"),
            Self::KilledWithCode(code) => write!(f, "killed (exit code {code})"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Failed => f.write_str("failed"),
        }
    }
}

pub(crate) struct ShellTask {
    generation: u64,
    command: String,
    started: SystemTime,
    state: watch::Sender<TaskState>,
    reported: AtomicBool,
    stop: CancellationToken,
    process: Arc<ShellTaskProcess>,
    pub(crate) output: Mutex<ShellTaskOutput>,
}

enum WaitOutcome {
    Ended,
    Matched,
    TimedOut,
}

impl ShellTask {
    pub(crate) fn new(
        generation: u64,
        command: String,
        started: SystemTime,
        process: Arc<ShellTaskProcess>,
        output: ShellTaskOutput,
    ) -> Self {
        Self {
            generation,
            command,
            started,
            state: watch::Sender::new(TaskState::Running),
            reported: AtomicBool::new(false),
            stop: CancellationToken::new(),
            process,
            output: Mutex::new(output),
        }
    }

    pub(crate) fn finish(&self, state: TaskState) {
        let state = match state {
            TaskState::Exited(code) if self.process.signalled.load(Ordering::Relaxed) => {
                TaskState::KilledWithCode(code)
            }
            state => state,
        };
        self.state.send_replace(if self.stop.is_cancelled() {
            TaskState::Killed
        } else {
            state
        });
    }

    pub(crate) fn notify_output(&self) {
        self.state.send_modify(|_| {});
    }

    fn kill(&self) {
        if *self.state.borrow() == TaskState::Running {
            self.stop.cancel();
            #[cfg(not(windows))]
            self.process.kill();
        }
        #[cfg(windows)]
        self.process.kill();
    }

    async fn wait(
        &self,
        deadline: Instant,
        signal: &CancellationToken,
        pattern: Option<&Regex>,
    ) -> Result<(WaitOutcome, bool), String> {
        let mut state = self.state.subscribe();
        let mut skipped = false;
        let waiting = async {
            if let Some(pattern) = pattern {
                self.wait_for_match(pattern, &mut state, &mut skipped).await
            } else {
                let _ = state.wait_for(|state| *state != TaskState::Running).await;
                Ok(WaitOutcome::Ended)
            }
        };
        let outcome = tokio::select! {
            biased;
            outcome = waiting => outcome,
            _ = signal.cancelled() => Err("Task wait aborted".to_owned()),
            _ = tokio::time::sleep_until(deadline) => Ok(if *self.state.borrow() == TaskState::Running {
                WaitOutcome::TimedOut
            } else {
                WaitOutcome::Ended
            }),
        }?;
        Ok((outcome, skipped))
    }

    async fn wait_for_match(
        &self,
        pattern: &Regex,
        state: &mut watch::Receiver<TaskState>,
        skipped: &mut bool,
    ) -> Result<WaitOutcome, String> {
        let ended = *state.borrow() != TaskState::Running;
        let mut mark = {
            let output = self.output.lock();
            if output.match_preview().is_some_and(|(text, omitted)| {
                *skipped |= omitted;
                matches_task_text(pattern, text, ended, skipped)
            }) {
                return Ok(WaitOutcome::Matched);
            }
            output.match_offset()
        };
        let mut offset = mark;
        let mut reader = None;
        let mut line = Vec::with_capacity(DEFAULT_MAX_BYTES);
        let mut line_truncated = false;
        let mut decoder = Utf8StreamDecoder::default();
        loop {
            let ended = *state.borrow_and_update() != TaskState::Running;
            let (range, source, omitted) = self.output.lock().match_source();
            *skipped |= omitted;
            if range.start != mark {
                mark = range.start;
                offset = mark;
                reader = None;
                line.clear();
                line_truncated = false;
                decoder = Utf8StreamDecoder::default();
            }
            match source {
                FullOutputSource::File { path, encoding } => {
                    let mut matches_line = |line: &[u8], truncated| {
                        let text = match encoding {
                            Some(encoding) => {
                                let (text, _) = encoding.decode_without_bom_handling(line);
                                decoder.decode_shell(text.as_bytes(), false)
                            }
                            None => {
                                let line = if truncated {
                                    complete_utf8_prefix(line)
                                } else {
                                    line
                                };
                                decoder.decode_shell(line, false)
                            }
                        };
                        let text = if truncated {
                            &text
                        } else {
                            let text = text.strip_suffix('\n').unwrap_or(&text);
                            text.strip_suffix('\r').unwrap_or(text)
                        };
                        matches_task_line(pattern, text, truncated)
                    };
                    if range.end > offset {
                        let reader = match &mut reader {
                            Some(reader) => reader,
                            None => {
                                let mut file = tokio::fs::File::open(path)
                                    .await
                                    .map_err(task_output_read_error)?;
                                if offset != 0 {
                                    file.seek(SeekFrom::Start(offset as u64))
                                        .await
                                        .map_err(task_output_read_error)?;
                                }
                                reader.insert(BufReader::new(file))
                            }
                        };
                        let mut input = reader.take((range.end - offset) as u64);
                        loop {
                            let chunk = input.fill_buf().await.map_err(task_output_read_error)?;
                            if chunk.is_empty() {
                                break;
                            }
                            let newline = chunk.iter().position(|&byte| byte == b'\n');
                            let bytes = newline.unwrap_or(chunk.len());
                            let retained = bytes.min(DEFAULT_MAX_BYTES - line.len());
                            line.extend_from_slice(&chunk[..retained]);
                            line_truncated |= bytes != retained;
                            *skipped |= line_truncated;
                            let consumed = bytes + usize::from(newline.is_some());
                            input.consume(consumed);
                            offset += consumed;
                            if newline.is_some() {
                                if line.len() < DEFAULT_MAX_BYTES {
                                    line.push(b'\n');
                                }
                                if matches_line(&line, line_truncated) {
                                    return Ok(WaitOutcome::Matched);
                                }
                                line.clear();
                                line_truncated = false;
                            }
                        }
                    }
                    if ended && !line.is_empty() && matches_line(&line, line_truncated) {
                        return Ok(WaitOutcome::Matched);
                    }
                }
                FullOutputSource::Retained(text) | FullOutputSource::Memory(text) => {
                    if matches_task_text(pattern, &text, ended, skipped) {
                        return Ok(WaitOutcome::Matched);
                    }
                }
            }
            if ended {
                return Ok(WaitOutcome::Ended);
            }
            let _ = state.changed().await;
        }
    }
}

fn matches_task_text(pattern: &Regex, text: &str, ended: bool, skipped: &mut bool) -> bool {
    let completed = if ended {
        text
    } else {
        text.rfind('\n').map_or("", |end| &text[..=end])
    };
    *skipped |= text.len() - completed.len() > DEFAULT_MAX_BYTES;
    completed.lines().any(|line| {
        let end = line.floor_char_boundary(DEFAULT_MAX_BYTES);
        let truncated = end < line.len();
        *skipped |= truncated;
        matches_task_line(pattern, &line[..end], truncated)
    })
}

fn matches_task_line(pattern: &Regex, text: &str, truncated: bool) -> bool {
    if truncated {
        pattern
            .find(text)
            .is_some_and(|matched| matched.end() < text.len())
    } else {
        pattern.is_match(text)
    }
}

fn complete_utf8_prefix(bytes: &[u8]) -> &[u8] {
    let tail = bytes.len().saturating_sub(3);
    if let Some(start) = bytes[tail..].iter().rposition(|byte| byte & 0xc0 != 0x80)
        && let Err(error) = std::str::from_utf8(&bytes[tail + start..])
        && error.error_len().is_none()
    {
        &bytes[..tail + start]
    } else {
        bytes
    }
}

fn task_output_read_error(error: std::io::Error) -> String {
    format!("Could not read task output: {error}")
}

#[derive(Default)]
struct Registry {
    closed: bool,
    tasks: IndexMap<String, Arc<ShellTask>>,
}

pub(crate) struct ShellTasks {
    registry: Mutex<Registry>,
    generation: watch::Sender<u64>,
    foreground_limit: Duration,
}

impl Default for ShellTasks {
    fn default() -> Self {
        Self {
            registry: Mutex::default(),
            generation: watch::Sender::new(1),
            foreground_limit: FOREGROUND_LIMIT,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum TaskCommand {
    List,
    Output {
        id: String,
        #[serde(default)]
        all: bool,
    },
    Wait {
        id: String,
        timeout: Option<f64>,
        #[serde(rename = "match")]
        pattern: Option<String>,
    },
    Kill {
        id: String,
    },
}

impl ShellTasks {
    pub(crate) fn foreground_limit(&self) -> Duration {
        self.foreground_limit
    }

    pub(super) fn generation(&self) -> u64 {
        *self.generation.borrow()
    }

    pub(super) fn watch_generation(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    pub(super) fn advance_generation(&self) {
        let _registry = self.registry.lock();
        self.generation.send_modify(|generation| *generation += 1);
    }

    pub(super) fn set_generation(&self, generation: u64) {
        let _registry = self.registry.lock();
        self.generation.send_if_modified(|previous| {
            if *previous == generation {
                return false;
            }
            *previous = generation;
            true
        });
    }

    pub(super) fn transfer_to(&self, replacement: &Self, generation: u64) {
        let mut registry = self.registry.lock();
        let mut next = replacement.registry.lock();
        registry.closed = true;
        self.generation.send_replace(generation);
        replacement.generation.send_replace(generation);
        next.tasks = std::mem::take(&mut registry.tasks);
    }

    pub(super) fn report_completions<E>(
        &self,
        report: impl FnOnce(String) -> Result<(), E>,
    ) -> Result<(), E> {
        let registry = self.registry.lock();
        let generation = self.generation();
        let mut pending = Vec::new();
        let mut content = String::from("<host_context>\nBackground shell tasks finished:\n");
        for (id, task) in &registry.tasks {
            let state = *task.state.borrow();
            if task.generation != generation
                || state == TaskState::Running
                || task.reported.load(Ordering::Relaxed)
            {
                continue;
            }
            let mut chars = task.command.chars();
            let mut command: String = chars
                .by_ref()
                .take(80)
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            if chars.next().is_some() {
                command.push('…');
            }
            use fmt::Write as _;
            let _ = writeln!(
                content,
                "{id}: {command} — {state}. See `pixy task output {id}`."
            );
            pending.push(task);
        }
        if !pending.is_empty() {
            content.push_str("</host_context>");
            report(content)?;
            for task in pending {
                task.reported.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    pub(crate) fn insert(&self, task: Arc<ShellTask>) -> Result<String, String> {
        let mut registry = self.registry.lock();
        if registry.closed {
            return Err("Pixy session has ended".to_owned());
        }
        let id = format!("t{}", registry.tasks.len() + 1);
        registry.tasks.insert(id.clone(), task);
        Ok(id)
    }

    fn get(&self, id: &str) -> Result<Arc<ShellTask>, String> {
        let registry = self.registry.lock();
        if let Some(task) = registry.tasks.get(id) {
            return Ok(task.clone());
        }
        let known = registry
            .tasks
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let known = if known.is_empty() { "(none)" } else { &known };
        Err(format!("Unknown task ID {id}. Known IDs: {known}"))
    }

    fn list(&self) -> String {
        let registry = self.registry.lock();
        if registry.tasks.is_empty() {
            return "No tasks.".to_owned();
        }
        registry
            .tasks
            .iter()
            .map(|(id, task)| {
                let started = task.started.duration_since(UNIX_EPOCH).unwrap_or_default();
                let command = task.command.replace(['\r', '\n'], " ");
                format!(
                    "{id}\t{}\tgeneration {}\tstarted at {} (Unix time)\t{command}",
                    *task.state.borrow(),
                    task.generation,
                    started.as_secs()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) async fn handle(&self, args: Value, signal: &CancellationToken) -> Response {
        match self.execute(args, signal).await {
            Ok(text) => Response::success(text),
            Err(error) => Response::failure(error),
        }
    }

    async fn execute(&self, args: Value, signal: &CancellationToken) -> Result<String, String> {
        let command = serde_json::from_value(args)
            .map_err(|error| format!("Invalid task command: {error}"))?;
        let (id, all, deadline, pattern) = match command {
            TaskCommand::List => return Ok(self.list()),
            TaskCommand::Output { id, all } => (id, all, None, None),
            TaskCommand::Wait {
                id,
                timeout,
                pattern,
            } => {
                let pattern = pattern.as_deref().map(task_match_regex).transpose()?;
                let timeout = timeout
                    .map(Duration::try_from_secs_f64)
                    .transpose()
                    .map_err(|_| "Invalid task wait timeout")?
                    .unwrap_or(DEFAULT_WAIT);
                let deadline = Instant::now()
                    .checked_add(timeout)
                    .ok_or("Task wait timeout is too large")?;
                (id, false, Some(deadline), pattern)
            }
            TaskCommand::Kill { id } => {
                let task = self.get(&id)?;
                task.kill();
                task.wait(Instant::now() + KILL_CONFIRMATION_WAIT, signal, None)
                    .await
                    .map_err(|_| "Task kill aborted")?;
                let state = *task.state.borrow();
                if state != TaskState::Running {
                    task.reported.store(true, Ordering::Relaxed);
                }
                return Ok(format!("Stop requested for task {id} ({state})."));
            }
        };
        let task = self.get(&id)?;
        let (outcome, skipped) = match deadline {
            Some(deadline) => {
                let (outcome, skipped) = task.wait(deadline, signal, pattern.as_ref()).await?;
                (Some(outcome), skipped)
            }
            None => (None, false),
        };
        let state = *task.state.borrow();
        let (shown_bytes, view) = {
            let mut output = task.output.lock();
            (output.shown_bytes(), output.take_view(all, deadline))
        };
        let reason = match outcome {
            Some(WaitOutcome::Matched) => Some("matched"),
            Some(WaitOutcome::TimedOut) => Some("wait timed out"),
            Some(WaitOutcome::Ended) if pattern.is_some() => Some("no match"),
            _ => None,
        };
        let status = format!("Task {id}: {state}");
        let status = match (reason, view.is_none()) {
            (Some(reason), true) => format!("{status} ({reason}, no new output)"),
            (Some(reason), false) => format!("{status} ({reason})"),
            (None, true) => format!("{status} (no new output)"),
            (None, false) => status,
        };
        let status = if skipped {
            format!("[Part of a line was not searched because output was truncated.]\n\n{status}")
        } else {
            status
        };
        if state != TaskState::Running {
            task.reported.store(true, Ordering::Relaxed);
        }
        let Some(view) = view else {
            return Ok(status);
        };
        let mut text = view.format().await.text;
        if !all && shown_bytes != 0 {
            text = format!(
                "[{shown_bytes} bytes already shown. Use --all to see all output.]\n{text}"
            );
        }
        Ok(append_status(&text, &status))
    }

    pub(super) fn shutdown(&self) {
        let mut registry = self.registry.lock();
        registry.closed = true;
        for task in registry.tasks.values() {
            task.kill();
        }
    }
}

impl Drop for ShellTasks {
    fn drop(&mut self) {
        self.shutdown();
    }
}
