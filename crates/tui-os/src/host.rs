use std::cell::Cell;
use std::collections::HashMap;
use std::io::Read as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pixy_tui::native_platform::{NativePlatformHelper, Platform};
use pixy_tui::terminal_host::{LocalTime, TerminalHost};
use pixy_tui::tui::TuiHost;

use crate::decoder::Utf8Decoder;
use crate::reader::Read;
use crate::sys::{Console, Reader};
use crate::time::{iso_from_unix_millis, unix_millis_now};

const TMUX_TIMEOUT: Duration = Duration::from_millis(250);
const READ_POLL_MS: i32 = 100;
const PAUSE_POLL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEvent {
    Stdin(String),
    Resize,
}

#[derive(Default)]
pub struct OsHostConfig {
    pub env: HashMap<String, String>,
    pub home_dir: Option<String>,
    pub cwd: Option<String>,
    pub pid: u32,
    pub tmp_dir: String,
    pub native_platform_helper: Option<Rc<dyn NativePlatformHelper>>,
}

#[derive(Default)]
struct FlowState {
    flowing: bool,
    closed: bool,
    reading: bool,
}

#[derive(Default)]
struct Flow {
    state: Mutex<FlowState>,
    changed: Condvar,
}

impl Flow {
    fn update(&self, change: impl FnOnce(&mut FlowState)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut state);
        self.changed.notify_all();
    }

    fn wait(&self) -> (bool, bool) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = if state.flowing || state.closed {
            state
        } else {
            self.changed
                .wait_timeout(state, PAUSE_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0
        };
        let flowing = state.flowing && !state.closed;
        state.reading = flowing;
        (state.flowing, state.closed)
    }

    fn finish_read(&self) {
        self.update(|state| state.reading = false);
    }

    fn wait_until_not_reading(&self) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        drop(
            self.changed
                .wait_while(state, |state| state.reading)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

struct ReadingGuard(Arc<Flow>);

impl Drop for ReadingGuard {
    fn drop(&mut self) {
        self.0.finish_read();
    }
}

fn run_reader(mut reader: Reader, flow: Arc<Flow>, events: Sender<HostEvent>) {
    let _guard = ReadingGuard(flow.clone());
    let mut decoder = Utf8Decoder::new();
    loop {
        let (flowing, closed) = flow.wait();
        if closed {
            return;
        }
        let event = if flowing {
            let read = reader.read(READ_POLL_MS);
            flow.finish_read();
            match read {
                Read::Bytes(bytes) => {
                    let text = decoder.push(&bytes);
                    (!text.is_empty()).then_some(HostEvent::Stdin(text))
                }
                Read::Text(text) => Some(HostEvent::Stdin(text)),
                Read::Idle => None,
                Read::Eof => return,
            }
        } else {
            None
        };
        if let Some(event) = event
            && events.send(event).is_err()
        {
            return;
        }
        if reader.poll_resize() && events.send(HostEvent::Resize).is_err() {
            return;
        }
    }
}

/// [`TerminalHost`] and [`TuiHost`] backed by the real process: its terminal device, clock and
/// file system. Environment facts come from the config given at creation.
pub struct OsTerminalHost {
    config: OsHostConfig,
    console: Console,
    raw: Cell<bool>,
    flow: Arc<Flow>,
    events: Receiver<HostEvent>,
    sender: Sender<HostEvent>,
    reader_started: Cell<bool>,
    suffix: Cell<u64>,
    #[cfg(unix)]
    signals: signal_hook::iterator::backend::Handle,
}

impl OsTerminalHost {
    pub fn new(config: OsHostConfig) -> std::io::Result<Self> {
        Self::with_console(config, Console::standard()?)
    }

    #[cfg(unix)]
    pub fn with_fds(
        config: OsHostConfig,
        stdin_fd: std::os::fd::BorrowedFd<'_>,
        stdout_fd: std::os::fd::BorrowedFd<'_>,
    ) -> std::io::Result<Self> {
        Self::with_console(config, Console::with_fds(stdin_fd, stdout_fd)?)
    }

    fn with_console(config: OsHostConfig, console: Console) -> std::io::Result<Self> {
        let (sender, events) = channel();
        #[cfg(unix)]
        let signals = {
            let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH])?;
            let handle = signals.handle();
            let resize_sender = sender.clone();
            std::thread::spawn(move || {
                for _ in signals.forever() {
                    if resize_sender.send(HostEvent::Resize).is_err() {
                        return;
                    }
                }
            });
            handle
        };
        Ok(Self {
            config,
            console,
            raw: Cell::new(false),
            flow: Arc::new(Flow::default()),
            events,
            sender,
            reader_started: Cell::new(false),
            suffix: Cell::new(0),
            #[cfg(unix)]
            signals,
        })
    }

    pub fn try_next_event(&self) -> Option<HostEvent> {
        self.events.try_recv().ok()
    }

    pub fn next_event(&self, timeout: Duration) -> Option<HostEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    pub fn drain_events(&self) -> Vec<HostEvent> {
        self.events.try_iter().collect()
    }

    fn resolve_path(&self, path: &str) -> std::path::PathBuf {
        let path = std::path::Path::new(path);
        match &self.config.cwd {
            Some(cwd) if path.is_relative() => std::path::Path::new(cwd).join(path),
            _ => path.to_path_buf(),
        }
    }

    fn start_reader(&self) {
        if self.reader_started.replace(true) {
            return;
        }
        let reader = self.console.reader();
        let flow = Arc::clone(&self.flow);
        let events = self.sender.clone();
        std::thread::spawn(move || run_reader(reader, flow, events));
    }
}

impl Drop for OsTerminalHost {
    fn drop(&mut self) {
        self.flow.update(|state| {
            state.closed = true;
            state.flowing = false;
        });
        self.flow.wait_until_not_reading();
        #[cfg(unix)]
        self.signals.close();
    }
}

fn run_tmux(env: &HashMap<String, String>, cwd: Option<&str>) -> Option<String> {
    let mut command = Command::new("tmux");
    command
        .args(["display-message", "-p", "#{client_termfeatures}"])
        .env_clear()
        .envs(env);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + TMUX_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut output = String::new();
                child.stdout.take()?.read_to_string(&mut output).ok()?;
                return Some(output);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

impl TerminalHost for OsTerminalHost {
    fn env(&self, name: &str) -> Option<String> {
        self.config.env.get(name).cloned()
    }

    fn platform(&self) -> Platform {
        Platform::current()
    }

    fn home_dir(&self) -> Option<String> {
        self.config.home_dir.clone()
    }

    fn pid(&self) -> u32 {
        self.config.pid
    }

    fn local_time(&self) -> LocalTime {
        self.console.local_time()
    }

    fn tmux_client_termfeatures(&self) -> Option<String> {
        run_tmux(&self.config.env, self.config.cwd.as_deref())
    }

    fn is_directory(&self, path: &str) -> bool {
        self.resolve_path(path).is_dir()
    }

    fn append_file(&self, path: &str, data: &str) -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.resolve_path(path))
            .map_err(|error| error.to_string())?;
        file.write_all(data.as_bytes())
            .map_err(|error| error.to_string())
    }

    fn write_stdout(&self, data: &str) {
        let _ = self.console.write(data);
    }

    fn write_stdout_sync(&self, data: &str) -> Result<(), String> {
        self.console.write(data)
    }

    fn stdout_columns(&self) -> Option<f64> {
        self.console.size().map(|(columns, _)| columns)
    }

    fn stdout_rows(&self) -> Option<f64> {
        self.console.size().map(|(_, rows)| rows)
    }

    fn stdin_is_raw(&self) -> bool {
        self.raw.get()
    }

    fn set_stdin_raw_mode(&self, raw: bool) {
        if self.raw.get() == raw {
            return;
        }
        if self.console.set_raw_mode(raw) {
            self.raw.set(raw);
        }
    }

    fn stdin_resume(&self) {
        self.start_reader();
        self.flow.update(|state| state.flowing = true);
    }

    fn stdin_pause(&self) {
        self.flow.update(|state| state.flowing = false);
        self.flow.wait_until_not_reading();
    }

    fn send_sigwinch_to_self(&self) -> Result<(), String> {
        self.console.send_sigwinch_to_self()
    }

    fn native_platform_helper(&self) -> Option<Rc<dyn NativePlatformHelper>> {
        self.config.native_platform_helper.clone()
    }
}

impl TuiHost for OsTerminalHost {
    fn tmp_dir(&self) -> String {
        self.config.tmp_dir.clone()
    }

    fn write_file(&self, path: &str, data: &str, append: bool) -> Result<(), String> {
        let path = self.resolve_path(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true);
        if append {
            options.append(true);
        } else {
            options.truncate(true);
        }
        let mut file = options.open(path).map_err(|error| error.to_string())?;
        file.write_all(data.as_bytes())
            .map_err(|error| error.to_string())
    }

    fn iso_timestamp(&self) -> String {
        iso_from_unix_millis(unix_millis_now())
    }

    fn unique_suffix(&self) -> String {
        let count = self.suffix.get() + 1;
        self.suffix.set(count);
        format!("{}-{count}", unix_millis_now())
    }
}
