//! Terminal interface for the TUI and the process-backed implementation.
//!
//! The original wires `process.stdin`/`process.stdout` callbacks and timers. Here the caller feeds
//! stdin data and resize notifications in, passes `now` (milliseconds) to every call that may start
//! or expire a timer, and calls `poll(now)` when `next_deadline()` is reached. Results come back
//! through `take_events()`. Operating system access goes through [`TerminalHost`].

use crate::js;
use crate::native_modifiers::{ModifierKey, is_native_modifier_pressed};
use crate::native_platform::Platform;
use crate::node_path;
use crate::program_status::{
    PROGRAM_STATUS_QUERY, ProgramState, ProgramStatus, format_program_status,
    is_program_status_reply,
};
use crate::stdin_buffer::{StdinBuffer, StdinBufferOptions, StdinEvent};
use crate::terminal_host::TerminalHost;
use crate::utils::replace_control_characters;

const TERMINAL_PROGRESS_KEEPALIVE_MS: f64 = 1000.0;
const TERMINAL_PROGRESS_ACTIVE_SEQUENCE: &str = "\x1b]9;4;3\x07";
const TERMINAL_PROGRESS_CLEAR_SEQUENCE: &str = "\x1b]9;4;0\x07";
const NATIVE_SHIFT_ENTER_SEQUENCE: &str = "\x1b[13;2u";
const DESIRED_KITTY_KEYBOARD_PROTOCOL_FLAGS: u32 = 7;
const KEYBOARD_PROTOCOL_RESPONSE_FRAGMENT_TIMEOUT_MS: f64 = 150.0;
const DEVICE_ATTRIBUTES_QUERY: &str = "\x1b[c";
const DEFAULT_ESCAPE_TIMEOUT_MS: f64 = 10.0;
const DEFAULT_SSH_ESCAPE_TIMEOUT_MS: f64 = 100.0;

pub const DEFAULT_DRAIN_INPUT_MAX_MS: f64 = 1000.0;
pub const DEFAULT_DRAIN_INPUT_IDLE_MS: f64 = 50.0;

fn kitty_keyboard_protocol_query() -> String {
    format!("\x1b[>{DESIRED_KITTY_KEYBOARD_PROTOCOL_FLAGS}u\x1b[?u")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyboardProtocolNegotiationSequence {
    KittyFlags(f64),
    DeviceAttributes,
}

fn all_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn parse_keyboard_protocol_negotiation_sequence(
    sequence: &str,
) -> Option<KeyboardProtocolNegotiationSequence> {
    let body = sequence.strip_prefix("\x1b[?")?;
    if let Some(flags) = body.strip_suffix('u')
        && all_ascii_digits(flags)
    {
        return Some(KeyboardProtocolNegotiationSequence::KittyFlags(
            flags.parse().unwrap_or(f64::INFINITY),
        ));
    }
    if let Some(attributes) = body.strip_suffix('c')
        && attributes
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b';')
    {
        return Some(KeyboardProtocolNegotiationSequence::DeviceAttributes);
    }
    None
}

fn is_keyboard_protocol_negotiation_sequence_prefix(sequence: &str) -> bool {
    sequence == "\x1b["
        || sequence.strip_prefix("\x1b[?").is_some_and(|body| {
            body.bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b';')
        })
}

pub fn is_apple_terminal_session(host: &dyn TerminalHost) -> bool {
    host.platform() == Platform::Darwin
        && host
            .env("TERM_PROGRAM")
            .is_some_and(|value| value == "Apple_Terminal")
}

/// Refresh terminal dimensions on POSIX platforms by sending SIGWINCH to this process.
/// Best-effort: when signal delivery is not permitted the refresh is skipped.
pub fn refresh_terminal_dimensions(host: &dyn TerminalHost) {
    if host.platform() == Platform::Win32 || host.pid() == 0 {
        return;
    }
    let _ = host.send_sigwinch_to_self();
}

fn is_native_shift_enter_candidate(data: &str) -> bool {
    data == "\r" || data == "\x1b\r"
}

pub fn normalize_native_shift_enter_input(
    data: &str,
    should_detect_native_shift_enter: bool,
    is_shift_pressed: bool,
) -> String {
    if should_detect_native_shift_enter && is_native_shift_enter_candidate(data) && is_shift_pressed
    {
        return NATIVE_SHIFT_ENTER_SEQUENCE.into();
    }
    data.into()
}

pub fn normalize_apple_terminal_input(
    data: &str,
    is_apple_terminal: bool,
    is_shift_pressed: bool,
) -> String {
    normalize_native_shift_enter_input(data, is_apple_terminal, is_shift_pressed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    Input(String),
    Resize,
}

/// Minimal terminal interface for the TUI.
pub trait Terminal {
    /// Start the terminal. Input and resize notifications are reported through `take_events`.
    fn start(&mut self);

    /// Stop the terminal and restore state.
    fn stop(&mut self);

    /// Synchronously restore terminal modes from a process exit handler when `stop` did not run.
    /// Writes `before`, then this terminal's own mode resets, then `after`.
    fn restore_on_exit(&mut self, _before: &str, _after: &str) {}

    /// Begin draining stdin before exiting so Kitty key release events do not leak to the parent
    /// shell over slow SSH connections. Draining ends after `max_ms`, or earlier once no input
    /// arrived for `idle_ms`. Call `poll_drain_input` until it returns `true`.
    fn drain_input(&mut self, now: f64, max_ms: f64, idle_ms: f64);

    fn poll_drain_input(&mut self, now: f64) -> bool;

    /// Hand stdin data read by the host to the terminal.
    fn feed_stdin(&mut self, data: &str, now: f64);

    /// Report that the terminal size may have changed.
    fn on_resize(&mut self);

    /// Run every timer that is due at `now`.
    fn poll(&mut self, now: f64);

    /// The earliest time at which `poll` has work to do.
    fn next_deadline(&self) -> Option<f64>;

    fn take_events(&mut self) -> Vec<TerminalEvent>;

    fn write(&mut self, data: &str);

    fn columns(&self) -> f64;

    fn rows(&self) -> f64;

    fn kitty_protocol_active(&self) -> bool;

    /// Move the cursor up (negative) or down (positive) by N lines.
    fn move_by(&mut self, lines: f64);

    fn hide_cursor(&mut self);

    fn show_cursor(&mut self);

    fn clear_line(&mut self);

    fn clear_from_cursor(&mut self);

    /// Clear the entire screen and move the cursor to (0,0).
    fn clear_screen(&mut self);

    fn set_title(&mut self, title: &str);

    /// Progress indicator (OSC 9;4).
    fn set_progress(&mut self, active: bool, now: f64);

    /// Report what the program is doing (OSC 7501). Sent only to terminals that support it; the
    /// latest status is re-sent when support is confirmed or the terminal restarts.
    fn set_program_status(&mut self, status: ProgramStatus);
}

/// Resolve how long to wait for the rest of an escape sequence before dispatching a lone ESC as
/// the Escape key. Legacy Alt+key input is ESC plus another byte, so high-latency transports need
/// a longer reassembly window.
pub fn resolve_escape_timeout_ms(host: &dyn TerminalHost) -> f64 {
    let configured = host.env("PI_TUI_ESC_TIMEOUT").map_or(0.0, |value| {
        js::to_number(&serde_json::Value::String(value))
    });
    if configured.is_finite() && configured > 0.0 {
        return configured;
    }
    if host
        .env("SSH_CONNECTION")
        .is_some_and(|value| !value.is_empty())
        || host.env("SSH_TTY").is_some_and(|value| !value.is_empty())
    {
        return DEFAULT_SSH_ESCAPE_TIMEOUT_MS;
    }
    DEFAULT_ESCAPE_TIMEOUT_MS
}

enum Negotiation {
    Parsed {
        parsed: KeyboardProtocolNegotiationSequence,
        sequence: String,
    },
    Pending,
    None,
}

struct Drain {
    previous_input_handler: bool,
    last_data_time: f64,
    end_time: f64,
    idle_ms: f64,
}

fn js_truthy_number(value: Option<f64>) -> Option<f64> {
    value.filter(|value| *value != 0.0 && !value.is_nan())
}

fn parse_js_number(value: &str) -> f64 {
    js::to_number(&serde_json::Value::String(value.into()))
}

/// Real terminal on top of a [`TerminalHost`].
pub struct ProcessTerminal<H: TerminalHost> {
    host: H,
    was_raw: bool,
    input_handler: bool,
    resize_handler: bool,
    kitty_protocol_active: bool,
    modify_other_keys_active: bool,
    keyboard_protocol_pushed: bool,
    pending_keyboard_protocol_device_attributes: u32,
    keyboard_protocol_negotiation_buffer: String,
    keyboard_protocol_buffer_flush_deadline: Option<f64>,
    stdin_buffer: Option<StdinBuffer>,
    progress_next_keepalive: Option<f64>,
    program_status: Option<ProgramStatus>,
    program_status_supported: bool,
    program_status_query_pending: bool,
    write_log_path: String,
    drain: Option<Drain>,
    events: Vec<TerminalEvent>,
}

impl<H: TerminalHost> ProcessTerminal<H> {
    pub fn new(host: H) -> Self {
        let write_log_path = Self::resolve_write_log_path(&host);
        Self {
            host,
            was_raw: false,
            input_handler: false,
            resize_handler: false,
            kitty_protocol_active: false,
            modify_other_keys_active: false,
            keyboard_protocol_pushed: false,
            pending_keyboard_protocol_device_attributes: 0,
            keyboard_protocol_negotiation_buffer: String::new(),
            keyboard_protocol_buffer_flush_deadline: None,
            stdin_buffer: None,
            progress_next_keepalive: None,
            program_status: None,
            program_status_supported: false,
            program_status_query_pending: false,
            write_log_path,
            drain: None,
            events: Vec::new(),
        }
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    fn resolve_write_log_path(host: &H) -> String {
        let configured = host.env("PI_TUI_WRITE_LOG").unwrap_or_default();
        if configured.is_empty() {
            return String::new();
        }
        if host.is_directory(&configured) {
            let now = host.local_time();
            let timestamp = format!(
                "{}-{:02}-{:02}_{:02}-{:02}-{:02}",
                now.year, now.month, now.day, now.hour, now.minute, now.second
            );
            return node_path::join(&[&configured, &format!("tui-{timestamp}-{}.log", host.pid())]);
        }
        configured
    }

    pub fn modify_other_keys_active(&self) -> bool {
        self.modify_other_keys_active
    }

    fn write_stdout(&self, data: &str) {
        self.host.write_stdout(data);
    }

    fn setup_stdin_buffer(&mut self) {
        self.stdin_buffer = Some(StdinBuffer::new(StdinBufferOptions {
            timeout: None,
            escape_timeout: Some(resolve_escape_timeout_ms(&self.host)),
        }));
    }

    fn handle_stdin_events(&mut self, events: Vec<StdinEvent>, now: f64) {
        for event in events {
            match event {
                StdinEvent::Data(sequence) => self.handle_stdin_sequence(&sequence, now),
                StdinEvent::Paste(content) => {
                    if self.input_handler {
                        self.events
                            .push(TerminalEvent::Input(format!("\x1b[200~{content}\x1b[201~")));
                    }
                }
            }
        }
    }

    fn handle_stdin_sequence(&mut self, sequence: &str, now: f64) {
        if is_program_status_reply(sequence) {
            if self.program_status_query_pending {
                self.program_status_query_pending = false;
                self.program_status_supported = true;
                self.write_program_status();
            }
            return;
        }
        match self.read_keyboard_protocol_negotiation_sequence(sequence) {
            Negotiation::Pending => {
                self.schedule_keyboard_protocol_negotiation_buffer_flush(now);
            }
            Negotiation::Parsed { parsed, sequence } => {
                if !self.handle_keyboard_protocol_negotiation_sequence(parsed) {
                    self.forward_input_sequence(&sequence);
                }
            }
            Negotiation::None => self.forward_input_sequence(sequence),
        }
    }

    fn query_and_enable_kitty_protocol(&mut self) {
        self.setup_stdin_buffer();
        self.keyboard_protocol_pushed = true;
        self.pending_keyboard_protocol_device_attributes += 1;
        self.clear_keyboard_protocol_negotiation_buffer();
        let override_value = self.host.env("PI_PROGRAM_STATUS");
        self.program_status_supported = override_value.as_deref() == Some("1");
        self.program_status_query_pending = !matches!(override_value.as_deref(), Some("1" | "0"));
        let program_status_query = if self.program_status_query_pending {
            PROGRAM_STATUS_QUERY
        } else {
            ""
        };
        self.write_stdout(&format!(
            "{}{program_status_query}{DEVICE_ATTRIBUTES_QUERY}",
            kitty_keyboard_protocol_query()
        ));
        self.write_program_status();
    }

    fn handle_keyboard_protocol_negotiation_sequence(
        &mut self,
        negotiation_sequence: KeyboardProtocolNegotiationSequence,
    ) -> bool {
        self.clear_keyboard_protocol_negotiation_buffer();
        if negotiation_sequence == KeyboardProtocolNegotiationSequence::DeviceAttributes {
            if self.pending_keyboard_protocol_device_attributes == 0 {
                return false;
            }
            self.pending_keyboard_protocol_device_attributes -= 1;
            if self.pending_keyboard_protocol_device_attributes == 0 {
                self.program_status_query_pending = false;
            }
        }
        if let KeyboardProtocolNegotiationSequence::KittyFlags(flags) = negotiation_sequence {
            if flags != 0.0 {
                self.disable_modify_other_keys();
                self.kitty_protocol_active = true;
            } else {
                self.enable_modify_other_keys();
            }
            return true;
        }

        if !self.kitty_protocol_active {
            self.enable_modify_other_keys();
        }
        true
    }

    fn read_keyboard_protocol_negotiation_sequence(&mut self, sequence: &str) -> Negotiation {
        if !self.keyboard_protocol_negotiation_buffer.is_empty() {
            let buffered_sequence =
                format!("{}{sequence}", self.keyboard_protocol_negotiation_buffer);
            if let Some(parsed) = parse_keyboard_protocol_negotiation_sequence(&buffered_sequence) {
                self.clear_keyboard_protocol_negotiation_buffer();
                return Negotiation::Parsed {
                    parsed,
                    sequence: buffered_sequence,
                };
            }
            if is_keyboard_protocol_negotiation_sequence_prefix(&buffered_sequence) {
                self.set_keyboard_protocol_negotiation_buffer(buffered_sequence);
                return Negotiation::Pending;
            }
            self.flush_keyboard_protocol_negotiation_buffer_as_input();
        }

        if let Some(parsed) = parse_keyboard_protocol_negotiation_sequence(sequence) {
            return Negotiation::Parsed {
                parsed,
                sequence: sequence.into(),
            };
        }
        if is_keyboard_protocol_negotiation_sequence_prefix(sequence) {
            self.set_keyboard_protocol_negotiation_buffer(sequence.into());
            return Negotiation::Pending;
        }
        Negotiation::None
    }

    fn set_keyboard_protocol_negotiation_buffer(&mut self, sequence: String) {
        self.keyboard_protocol_buffer_flush_deadline = None;
        self.keyboard_protocol_negotiation_buffer = sequence;
    }

    fn clear_keyboard_protocol_negotiation_buffer(&mut self) {
        self.keyboard_protocol_buffer_flush_deadline = None;
        self.keyboard_protocol_negotiation_buffer.clear();
    }

    fn flush_keyboard_protocol_negotiation_buffer_as_input(&mut self) {
        if self.keyboard_protocol_negotiation_buffer.is_empty() {
            return;
        }
        let sequence = std::mem::take(&mut self.keyboard_protocol_negotiation_buffer);
        self.clear_keyboard_protocol_negotiation_buffer();
        self.forward_input_sequence(&sequence);
    }

    fn schedule_keyboard_protocol_negotiation_buffer_flush(&mut self, now: f64) {
        if self.keyboard_protocol_negotiation_buffer.is_empty()
            || self.keyboard_protocol_buffer_flush_deadline.is_some()
        {
            return;
        }
        self.keyboard_protocol_buffer_flush_deadline =
            Some(now + KEYBOARD_PROTOCOL_RESPONSE_FRAGMENT_TIMEOUT_MS);
    }

    fn forward_input_sequence(&mut self, sequence: &str) {
        if !self.input_handler {
            return;
        }
        let should_detect_native_shift_enter = is_native_shift_enter_candidate(sequence)
            && (is_apple_terminal_session(&self.host) || self.host.platform() == Platform::Win32);
        let shift_pressed = should_detect_native_shift_enter && {
            let helper = self.host.native_platform_helper();
            is_native_modifier_pressed(helper.as_deref(), ModifierKey::Shift)
        };
        self.events
            .push(TerminalEvent::Input(normalize_native_shift_enter_input(
                sequence,
                should_detect_native_shift_enter,
                shift_pressed,
            )));
    }

    fn enable_modify_other_keys(&mut self) {
        if self.kitty_protocol_active || self.modify_other_keys_active {
            return;
        }
        self.write_stdout("\x1b[>4;2m");
        self.modify_other_keys_active = true;
    }

    fn disable_modify_other_keys(&mut self) {
        if !self.modify_other_keys_active {
            return;
        }
        self.write_stdout("\x1b[>4;0m");
        self.modify_other_keys_active = false;
    }

    /// On Windows, add ENABLE_VIRTUAL_TERMINAL_INPUT to the stdin console handle so the terminal
    /// sends VT sequences for modified keys. Without it Shift+Tab arrives as plain Tab.
    fn enable_windows_vt_input(&self) {
        if self.host.platform() != Platform::Win32 {
            return;
        }
        if let Some(helper) = self.host.native_platform_helper() {
            let _ = helper.enable_virtual_terminal_input();
        }
    }

    fn clear_progress_interval(&mut self) -> bool {
        self.progress_next_keepalive.take().is_some()
    }

    fn write_program_status(&self) {
        if self.program_status_supported
            && let Some(status) = &self.program_status
        {
            self.write_stdout(&format_program_status(status));
        }
    }
}

impl<H: TerminalHost> Terminal for ProcessTerminal<H> {
    fn start(&mut self) {
        self.input_handler = true;
        self.resize_handler = true;

        self.was_raw = self.host.stdin_is_raw();
        self.host.set_stdin_raw_mode(true);
        self.host.stdin_resume();

        self.write_stdout("\x1b[?2004h");

        refresh_terminal_dimensions(&self.host);

        self.enable_windows_vt_input();

        self.query_and_enable_kitty_protocol();
    }

    fn stop(&mut self) {
        if self.clear_progress_interval() {
            self.write_stdout(TERMINAL_PROGRESS_CLEAR_SEQUENCE);
        }
        if self.program_status_supported && self.program_status.is_some() {
            self.write_stdout(&format_program_status(&ProgramStatus::new(
                ProgramState::Clear,
            )));
        }
        self.program_status_supported = false;
        self.program_status_query_pending = false;

        self.write_stdout("\x1b[?2004l");

        let should_disable_kitty_protocol =
            self.keyboard_protocol_pushed || self.kitty_protocol_active;
        self.clear_keyboard_protocol_negotiation_buffer();

        if should_disable_kitty_protocol {
            self.write_stdout("\x1b[<u");
            self.keyboard_protocol_pushed = false;
            self.kitty_protocol_active = false;
        }
        self.disable_modify_other_keys();

        if let Some(mut buffer) = self.stdin_buffer.take() {
            buffer.destroy();
        }

        self.input_handler = false;
        self.resize_handler = false;

        self.host.stdin_pause();

        self.host.set_stdin_raw_mode(self.was_raw);
    }

    fn restore_on_exit(&mut self, before: &str, after: &str) {
        let mut sequence = before.to_string();
        if self.progress_next_keepalive.is_some() {
            sequence.push_str(TERMINAL_PROGRESS_CLEAR_SEQUENCE);
        }
        sequence.push_str("\x1b[?2004l");
        if self.keyboard_protocol_pushed || self.kitty_protocol_active {
            sequence.push_str("\x1b[<u");
        }
        if self.modify_other_keys_active {
            sequence.push_str("\x1b[>4;0m");
        }
        sequence.push_str(after);
        let _ = self.host.write_stdout_sync(&sequence);
    }

    fn drain_input(&mut self, now: f64, max_ms: f64, idle_ms: f64) {
        let should_disable_kitty_protocol =
            self.keyboard_protocol_pushed || self.kitty_protocol_active;
        self.clear_keyboard_protocol_negotiation_buffer();
        if should_disable_kitty_protocol {
            self.write_stdout("\x1b[<u");
            self.keyboard_protocol_pushed = false;
            self.kitty_protocol_active = false;
        }
        self.disable_modify_other_keys();

        let previous_input_handler = self.input_handler;
        self.input_handler = false;
        self.drain = Some(Drain {
            previous_input_handler,
            last_data_time: now,
            end_time: now + max_ms,
            idle_ms,
        });
    }

    fn poll_drain_input(&mut self, now: f64) -> bool {
        let Some(drain) = &self.drain else {
            return true;
        };
        if drain.end_time - now > 0.0 && now - drain.last_data_time < drain.idle_ms {
            return false;
        }
        self.input_handler = drain.previous_input_handler;
        self.drain = None;
        true
    }

    fn feed_stdin(&mut self, data: &str, now: f64) {
        self.poll(now);
        let Some(buffer) = self.stdin_buffer.as_mut() else {
            return;
        };
        let events = buffer.process(data, now);
        self.handle_stdin_events(events, now);
        if let Some(drain) = &mut self.drain {
            drain.last_data_time = now;
        }
    }

    fn on_resize(&mut self) {
        if self.resize_handler {
            self.events.push(TerminalEvent::Resize);
        }
    }

    fn poll(&mut self, now: f64) {
        if let Some(buffer) = self.stdin_buffer.as_mut() {
            let events = buffer.poll(now);
            self.handle_stdin_events(events, now);
        }
        if self
            .keyboard_protocol_buffer_flush_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.keyboard_protocol_buffer_flush_deadline = None;
            self.flush_keyboard_protocol_negotiation_buffer_as_input();
        }
        if self
            .progress_next_keepalive
            .is_some_and(|deadline| deadline <= now)
        {
            self.write_stdout(TERMINAL_PROGRESS_ACTIVE_SEQUENCE);
            self.progress_next_keepalive = Some(now + TERMINAL_PROGRESS_KEEPALIVE_MS);
        }
    }

    fn next_deadline(&self) -> Option<f64> {
        let drain_deadline = self
            .drain
            .as_ref()
            .map(|drain| drain.end_time.min(drain.last_data_time + drain.idle_ms));
        [
            self.stdin_buffer.as_ref().and_then(StdinBuffer::deadline),
            self.keyboard_protocol_buffer_flush_deadline,
            self.progress_next_keepalive,
            drain_deadline,
        ]
        .into_iter()
        .flatten()
        .reduce(f64::min)
    }

    fn take_events(&mut self) -> Vec<TerminalEvent> {
        std::mem::take(&mut self.events)
    }

    fn write(&mut self, data: &str) {
        self.write_stdout(data);
        if !self.write_log_path.is_empty() {
            let _ = self.host.append_file(&self.write_log_path, data);
        }
    }

    fn columns(&self) -> f64 {
        js_truthy_number(self.host.stdout_columns())
            .or_else(|| {
                js_truthy_number(
                    self.host
                        .env("COLUMNS")
                        .map(|value| parse_js_number(&value)),
                )
            })
            .unwrap_or(80.0)
    }

    fn rows(&self) -> f64 {
        js_truthy_number(self.host.stdout_rows())
            .or_else(|| {
                js_truthy_number(self.host.env("LINES").map(|value| parse_js_number(&value)))
            })
            .unwrap_or(24.0)
    }

    fn kitty_protocol_active(&self) -> bool {
        self.kitty_protocol_active
    }

    fn move_by(&mut self, lines: f64) {
        if lines > 0.0 {
            self.write_stdout(&format!("\x1b[{}B", js::number_string(lines)));
        } else if lines < 0.0 {
            self.write_stdout(&format!("\x1b[{}A", js::number_string(-lines)));
        }
    }

    fn hide_cursor(&mut self) {
        self.write_stdout("\x1b[?25l");
    }

    fn show_cursor(&mut self) {
        self.write_stdout("\x1b[?25h");
    }

    fn clear_line(&mut self) {
        self.write_stdout("\x1b[K");
    }

    fn clear_from_cursor(&mut self) {
        self.write_stdout("\x1b[J");
    }

    fn clear_screen(&mut self) {
        self.write_stdout("\x1b[2J\x1b[H");
    }

    fn set_title(&mut self, title: &str) {
        self.write_stdout(&format!("\x1b]0;{}\x07", replace_control_characters(title)));
    }

    fn set_program_status(&mut self, status: ProgramStatus) {
        self.program_status = if status.state == ProgramState::Clear {
            None
        } else {
            Some(status.clone())
        };
        if self.program_status_supported {
            self.write_stdout(&format_program_status(&status));
        }
    }

    fn set_progress(&mut self, active: bool, now: f64) {
        if active {
            self.write_stdout(TERMINAL_PROGRESS_ACTIVE_SEQUENCE);
            if self.progress_next_keepalive.is_none() {
                self.progress_next_keepalive = Some(now + TERMINAL_PROGRESS_KEEPALIVE_MS);
            }
        } else {
            self.clear_progress_interval();
            self.write_stdout(TERMINAL_PROGRESS_CLEAR_SEQUENCE);
        }
    }
}
