use std::rc::Rc;

use pixy_identity::{ENV_PROGRAM_STATUS, ENV_TUI_ESC_TIMEOUT, ENV_TUI_WRITE_LOG};
use pixy_tui::native_platform::Platform;
use pixy_tui::program_status::{ProgramState, ProgramStatus};
use pixy_tui::terminal::{
    DEFAULT_DRAIN_INPUT_IDLE_MS, DEFAULT_DRAIN_INPUT_MAX_MS, KeyboardProtocolNegotiationSequence,
    ProcessTerminal, Terminal, TerminalEvent, normalize_apple_terminal_input,
    normalize_native_shift_enter_input, parse_keyboard_protocol_negotiation_sequence,
    refresh_terminal_dimensions, resolve_escape_timeout_ms,
};
use std::cell::Cell;

use crate::virtual_terminal::{FakeHelper, FakeHost, VirtualTerminal};

const KITTY_QUERY: &str = "\x1b[>7u\x1b[?u\x1b]7501;?\x1b\\\x1b[c";
const QUERY_WITHOUT_STATUS: &str = "\x1b[>7u\x1b[?u\x1b[c";
const WORKING: &str = "\x1b]7501;state=working:app=pi\x1b\\";
const CLEAR: &str = "\x1b]7501;state=clear\x1b\\";
const DEVICE_ATTRIBUTES_REPLY: &str = "\x1b[?62;4;52c";

fn escape_timeout(env: &[(&str, &str)]) -> f64 {
    resolve_escape_timeout_ms(&FakeHost::with_env(env))
}

#[test]
fn uses_pixy_tui_esc_timeout_when_configured() {
    assert_eq!(escape_timeout(&[(ENV_TUI_ESC_TIMEOUT, "80")]), 80.0);
    assert_eq!(
        escape_timeout(&[(ENV_TUI_ESC_TIMEOUT, "80"), ("SSH_TTY", "/dev/pts/1")]),
        80.0
    );
}

#[test]
fn ignores_invalid_pixy_tui_esc_timeout_values() {
    for value in ["abc", "0", "-5", ""] {
        assert_eq!(escape_timeout(&[(ENV_TUI_ESC_TIMEOUT, value)]), 10.0);
    }
}

#[test]
fn defaults_to_100ms_over_ssh() {
    assert_eq!(escape_timeout(&[("SSH_CONNECTION", "10.0.0.1 22")]), 100.0);
    assert_eq!(escape_timeout(&[("SSH_TTY", "/dev/pts/1")]), 100.0);
}

#[test]
fn defaults_to_10ms_otherwise() {
    assert_eq!(escape_timeout(&[]), 10.0);
}

#[test]
fn rewrites_return_to_csi_u_shift_enter_when_native_shift_detection_is_enabled_and_shift_is_pressed()
 {
    assert_eq!(
        normalize_native_shift_enter_input("\r", true, true),
        "\x1b[13;2u"
    );
}

#[test]
fn rewrites_esc_cr_to_csi_u_shift_enter_when_shift_is_pressed() {
    assert_eq!(
        normalize_native_shift_enter_input("\x1b\r", true, true),
        "\x1b[13;2u"
    );
    assert_eq!(
        normalize_native_shift_enter_input("\x1b\r", true, false),
        "\x1b\r"
    );
    assert_eq!(
        normalize_native_shift_enter_input("\x1b\r", false, true),
        "\x1b\r"
    );
}

#[test]
fn leaves_return_unchanged_when_native_shift_detection_is_disabled() {
    assert_eq!(normalize_native_shift_enter_input("\r", false, true), "\r");
}

#[test]
fn leaves_return_unchanged_when_shift_is_not_pressed() {
    assert_eq!(normalize_native_shift_enter_input("\r", true, false), "\r");
}

#[test]
fn leaves_non_return_input_unchanged() {
    assert_eq!(
        normalize_native_shift_enter_input("\x1b[13;2u", true, true),
        "\x1b[13;2u"
    );
    assert_eq!(normalize_native_shift_enter_input("a", true, true), "a");
}

#[test]
fn rewrites_apple_terminal_return_to_csi_u_shift_enter_when_shift_is_pressed() {
    assert_eq!(
        normalize_apple_terminal_input("\r", true, true),
        "\x1b[13;2u"
    );
}

#[test]
fn leaves_apple_terminal_return_unchanged_when_shift_is_not_pressed() {
    assert_eq!(normalize_apple_terminal_input("\r", true, false), "\r");
}

#[test]
fn leaves_non_apple_terminal_return_unchanged_when_shift_is_pressed() {
    assert_eq!(normalize_apple_terminal_input("\r", false, true), "\r");
}

#[test]
fn apple_terminal_leaves_non_return_input_unchanged() {
    assert_eq!(
        normalize_apple_terminal_input("\x1b[13;2u", true, true),
        "\x1b[13;2u"
    );
    assert_eq!(normalize_apple_terminal_input("a", true, true), "a");
}

struct Harness {
    terminal: ProcessTerminal<FakeHost>,
    now: f64,
    input: Option<String>,
}

impl Harness {
    fn new() -> Self {
        Self::with_host(FakeHost::new())
    }

    fn with_env(env: &[(&str, &str)]) -> Self {
        Self::with_host(FakeHost::with_env(env))
    }

    fn with_host(host: FakeHost) -> Self {
        let mut harness = Self {
            terminal: ProcessTerminal::new(host),
            now: 0.0,
            input: None,
        };
        harness.terminal.start();
        harness
    }

    fn collect(&mut self) {
        for event in self.terminal.take_events() {
            if let TerminalEvent::Input(data) = event {
                self.input = Some(data);
            }
        }
    }

    fn send(&mut self, data: &str) {
        self.terminal.feed_stdin(data, self.now);
        self.collect();
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        self.terminal.poll(self.now);
        self.collect();
    }

    fn writes(&self) -> Vec<String> {
        self.terminal.host().writes()
    }

    fn count(&self, sequence: &str) -> usize {
        self.writes()
            .iter()
            .filter(|write| *write == sequence)
            .count()
    }

    fn wrote(&self, sequence: &str) -> bool {
        self.count(sequence) > 0
    }
}

fn working_status() -> ProgramStatus {
    ProgramStatus {
        app: Some("pi".into()),
        ..ProgramStatus::new(ProgramState::Working)
    }
}

#[test]
fn queries_kitty_mode_before_enabling_modify_other_keys_fallback() {
    let harness = Harness::new();
    assert_eq!(harness.writes()[0], "\x1b[?2004h");
    assert_eq!(harness.writes()[1], KITTY_QUERY);
    assert!(!harness.wrote("\x1b[>4;2m"));
    assert!(!harness.terminal.kitty_protocol_active());
}

#[test]
fn activates_kitty_mode_for_non_zero_negotiated_flags() {
    let mut harness = Harness::new();
    harness.send("\x1b[?7u");

    assert_eq!(harness.input, None);
    assert!(harness.terminal.kitty_protocol_active());
    assert!(!harness.wrote("\x1b[>4;2m"));
    assert!(!harness.wrote("\x1b[>4;0m"));

    harness.terminal.stop();
    assert_eq!(harness.count("\x1b[<u"), 1);
    assert!(!harness.wrote("\x1b[>4;0m"));
    assert!(!harness.terminal.kitty_protocol_active());
}

#[test]
fn falls_back_to_modify_other_keys_for_zero_kitty_flags() {
    let mut harness = Harness::new();
    harness.send("\x1b[?0u");

    assert_eq!(harness.input, None);
    assert!(!harness.terminal.kitty_protocol_active());
    assert_eq!(harness.count("\x1b[>4;2m"), 1);

    harness.terminal.stop();
    assert_eq!(harness.count("\x1b[>4;0m"), 1);
}

#[test]
fn falls_back_to_modify_other_keys_for_device_attributes_without_kitty_flags() {
    let mut harness = Harness::new();
    harness.send("\x1b[?62;4;52c");

    assert_eq!(harness.input, None);
    assert!(!harness.terminal.kitty_protocol_active());
    assert_eq!(harness.count("\x1b[>4;2m"), 1);
    assert!(harness.terminal.modify_other_keys_active());
}

#[test]
fn forwards_device_attributes_replies_that_answer_other_queries() {
    let mut harness = Harness::new();
    harness.send("\x1b[?7u");
    harness.send(DEVICE_ATTRIBUTES_REPLY);
    assert_eq!(harness.input, None);

    harness.send(DEVICE_ATTRIBUTES_REPLY);
    assert_eq!(harness.input.as_deref(), Some(DEVICE_ATTRIBUTES_REPLY));
}

#[test]
fn forwards_normal_input_while_waiting_for_kitty_response() {
    let mut harness = Harness::new();
    harness.send("a");

    assert_eq!(harness.input.as_deref(), Some("a"));
    assert!(!harness.terminal.kitty_protocol_active());
}

#[test]
fn tracks_split_kitty_confirmation() {
    let mut harness = Harness::new();
    harness.send("\x1b[?7");
    harness.tick(10.0);

    assert_eq!(harness.input, None);

    harness.send("u");

    assert!(harness.terminal.kitty_protocol_active());
    assert!(!harness.wrote("\x1b[>4;2m"));
    assert_eq!(harness.input, None);
}

#[test]
fn reports_the_latest_status_once_the_terminal_answers_the_query_before_da() {
    let mut harness = Harness::new();
    harness.terminal.set_program_status(working_status());
    assert!(!harness.wrote(WORKING));

    harness.send("\x1b]7501;?\x1b\\");
    assert_eq!(harness.input, None);
    assert_eq!(harness.count(WORKING), 1);
    harness.send(DEVICE_ATTRIBUTES_REPLY);

    harness
        .terminal
        .set_program_status(ProgramStatus::new(ProgramState::Done));
    assert_eq!(
        harness.writes().last().map(String::as_str),
        Some("\x1b]7501;state=done\x1b\\")
    );
}

#[test]
fn reports_nothing_when_da_arrives_first_and_swallows_late_replies() {
    let mut harness = Harness::new();
    harness.send(DEVICE_ATTRIBUTES_REPLY);
    harness.send("\x1b]7501;?\x07");
    harness.terminal.set_program_status(working_status());

    assert_eq!(harness.input, None);
    assert!(
        !harness
            .writes()
            .iter()
            .any(|write| write.starts_with("\x1b]7501;state="))
    );
}

#[test]
fn skips_the_query_when_pixy_program_status_is_set() {
    let mut enabled = Harness::with_env(&[(ENV_PROGRAM_STATUS, "1")]);
    assert_eq!(enabled.writes()[1], QUERY_WITHOUT_STATUS);
    enabled.terminal.set_program_status(working_status());
    assert_eq!(enabled.writes().last().map(String::as_str), Some(WORKING));

    let mut disabled = Harness::with_env(&[(ENV_PROGRAM_STATUS, "0")]);
    assert_eq!(disabled.writes()[1], QUERY_WITHOUT_STATUS);
    disabled.terminal.set_program_status(working_status());
    assert!(!disabled.wrote(WORKING));
}

#[test]
fn does_not_let_a_da_reply_from_before_a_restart_end_the_new_query() {
    let mut harness = Harness::new();
    harness.terminal.set_program_status(working_status());
    harness.terminal.stop();
    harness.terminal.start();

    harness.send(DEVICE_ATTRIBUTES_REPLY);
    harness.send("\x1b]7501;?\x1b\\");
    harness.send(DEVICE_ATTRIBUTES_REPLY);
    assert_eq!(harness.writes().last().map(String::as_str), Some(WORKING));
    assert_eq!(harness.input, None);
}

#[test]
fn clears_the_status_on_stop_and_reports_it_again_after_restart() {
    let mut harness = Harness::new();
    harness.terminal.set_program_status(working_status());
    harness.send("\x1b]7501;?\x1b\\");
    harness.terminal.stop();
    assert!(harness.wrote(CLEAR));

    let writes_before_restart = harness.writes().len();
    harness.terminal.set_program_status(working_status());
    assert_eq!(harness.writes().len(), writes_before_restart);

    harness.terminal.start();
    harness.send("\x1b]7501;?\x1b\\");
    assert_eq!(harness.writes().last().map(String::as_str), Some(WORKING));
}

#[test]
fn replays_buffered_csi_prefix_input_when_it_is_not_a_kitty_response() {
    let mut harness = Harness::new();
    harness.send("\x1b[");
    harness.tick(50.0);

    assert_eq!(harness.input, None);

    harness.tick(150.0);

    assert_eq!(harness.input.as_deref(), Some("\x1b["));
}

#[test]
fn writes_a_valid_osc_9_4_clear_sequence() {
    let mut terminal = ProcessTerminal::new(FakeHost::new());
    terminal.set_progress(false, 0.0);
    assert_eq!(terminal.host().writes(), ["\x1b]9;4;0\x07"]);
}

#[test]
fn repeats_the_progress_sequence_until_progress_is_cleared() {
    let mut terminal = ProcessTerminal::new(FakeHost::new());
    terminal.set_progress(true, 100.0);
    assert_eq!(terminal.next_deadline(), Some(1100.0));
    terminal.poll(1099.0);
    assert_eq!(terminal.host().writes(), ["\x1b]9;4;3\x07"]);
    terminal.poll(1100.0);
    assert_eq!(terminal.host().writes().len(), 2);
    assert_eq!(terminal.next_deadline(), Some(2100.0));
    terminal.set_progress(false, 1500.0);
    assert_eq!(terminal.next_deadline(), None);
    assert_eq!(
        terminal.host().writes().last().map(String::as_str),
        Some("\x1b]9;4;0\x07")
    );
}

#[test]
fn replaces_control_characters_so_the_title_cannot_end_the_osc_sequence() {
    let mut terminal = ProcessTerminal::new(FakeHost::new());
    terminal.set_title("pi - work\x07\x1b]52;c;Zm9v\x07\u{9b}2J - repo");
    assert_eq!(
        terminal.host().writes(),
        ["\x1b]0;pi - work ]52;c;Zm9v 2J - repo\x07"]
    );
}

#[test]
fn falls_back_to_columns_and_lines_before_default_dimensions() {
    let host = FakeHost::with_env(&[("COLUMNS", "123"), ("LINES", "45")]);
    let terminal = ProcessTerminal::new(host);
    assert_eq!(terminal.columns(), 123.0);
    assert_eq!(terminal.rows(), 45.0);

    let bare = ProcessTerminal::new(FakeHost::new());
    assert_eq!(bare.columns(), 80.0);
    assert_eq!(bare.rows(), 24.0);

    let sized = FakeHost::with_env(&[("COLUMNS", "123")]);
    sized.columns.set(Some(100.0));
    assert_eq!(ProcessTerminal::new(sized).columns(), 100.0);
}

#[test]
fn parses_negotiation_replies() {
    assert_eq!(
        parse_keyboard_protocol_negotiation_sequence("\x1b[?7u"),
        Some(KeyboardProtocolNegotiationSequence::KittyFlags(7.0))
    );
    assert_eq!(
        parse_keyboard_protocol_negotiation_sequence("\x1b[?62;4;52c"),
        Some(KeyboardProtocolNegotiationSequence::DeviceAttributes)
    );
    assert_eq!(
        parse_keyboard_protocol_negotiation_sequence("\x1b[?u"),
        None
    );
    assert_eq!(
        parse_keyboard_protocol_negotiation_sequence("\x1b[?7"),
        None
    );
}

#[test]
fn start_enables_raw_mode_and_bracketed_paste_and_stop_restores_them() {
    let host = FakeHost::new();
    host.raw.set(true);
    let mut harness = Harness::with_host(host);
    assert_eq!(harness.terminal.host().sigwinch_calls.get(), 1);
    assert_eq!(harness.terminal.host().resumes.get(), 1);
    assert_eq!(*harness.terminal.host().raw_calls.borrow(), [true]);
    harness.terminal.stop();
    assert!(harness.wrote("\x1b[?2004l"));
    assert_eq!(harness.terminal.host().pauses.get(), 1);
    assert_eq!(*harness.terminal.host().raw_calls.borrow(), [true, true]);
}

#[test]
fn skips_the_sigwinch_refresh_on_windows() {
    let host = FakeHost::new();
    host.platform.set(Platform::Win32);
    refresh_terminal_dimensions(&host);
    assert_eq!(host.sigwinch_calls.get(), 0);
    host.platform.set(Platform::Linux);
    host.pid.set(0);
    refresh_terminal_dimensions(&host);
    assert_eq!(host.sigwinch_calls.get(), 0);
    host.pid.set(7);
    refresh_terminal_dimensions(&host);
    assert_eq!(host.sigwinch_calls.get(), 1);
}

#[test]
fn enables_windows_virtual_terminal_input_through_the_native_helper() {
    let host = FakeHost::new();
    host.platform.set(Platform::Win32);
    let helper = Rc::new(FakeHelper {
        shift_pressed: false,
        vt_input_calls: Cell::new(0),
    });
    *host.helper.borrow_mut() = Some(Rc::clone(&helper));
    let _harness = Harness::with_host(host);
    assert_eq!(helper.vt_input_calls.get(), 1);
}

#[test]
fn rewrites_apple_terminal_return_when_the_native_helper_reports_shift() {
    let host = FakeHost::with_env(&[("TERM_PROGRAM", "Apple_Terminal")]);
    host.platform.set(Platform::Darwin);
    *host.helper.borrow_mut() = Some(Rc::new(FakeHelper {
        shift_pressed: true,
        vt_input_calls: Cell::new(0),
    }));
    let mut harness = Harness::with_host(host);
    harness.send("\r");
    assert_eq!(harness.input.as_deref(), Some("\x1b[13;2u"));
    harness.send("a");
    assert_eq!(harness.input.as_deref(), Some("a"));
}

#[test]
fn leaves_return_alone_outside_apple_terminal() {
    let host = FakeHost::new();
    host.platform.set(Platform::Darwin);
    *host.helper.borrow_mut() = Some(Rc::new(FakeHelper {
        shift_pressed: true,
        vt_input_calls: Cell::new(0),
    }));
    let mut harness = Harness::with_host(host);
    harness.send("\r");
    assert_eq!(harness.input.as_deref(), Some("\r"));
}

#[test]
fn rewraps_pasted_content_with_bracketed_paste_markers() {
    let mut harness = Harness::new();
    harness.send("\x1b[200~hello\nworld\x1b[201~");
    assert_eq!(
        harness.input.as_deref(),
        Some("\x1b[200~hello\nworld\x1b[201~")
    );
}

#[test]
fn reports_resizes_only_while_started() {
    let mut harness = Harness::new();
    harness.terminal.on_resize();
    assert_eq!(harness.terminal.take_events(), [TerminalEvent::Resize]);
    harness.terminal.stop();
    harness.terminal.on_resize();
    assert_eq!(harness.terminal.take_events(), []);
}

#[test]
fn drains_input_until_idle_and_discards_what_arrives_meanwhile() {
    let mut harness = Harness::new();
    harness.send("\x1b[?7u");
    harness
        .terminal
        .drain_input(0.0, DEFAULT_DRAIN_INPUT_MAX_MS, DEFAULT_DRAIN_INPUT_IDLE_MS);
    assert!(!harness.terminal.kitty_protocol_active());
    assert_eq!(harness.count("\x1b[<u"), 1);
    assert_eq!(harness.terminal.next_deadline(), Some(50.0));

    harness.now = 30.0;
    harness.send("late key release");
    assert_eq!(harness.input, None);
    assert!(!harness.terminal.poll_drain_input(60.0));
    assert!(harness.terminal.poll_drain_input(80.0));

    harness.send("b");
    assert_eq!(harness.input.as_deref(), Some("b"));
}

#[test]
fn stops_draining_at_the_maximum_time_even_while_input_keeps_arriving() {
    let mut harness = Harness::new();
    harness.terminal.drain_input(0.0, 100.0, 50.0);
    harness.now = 40.0;
    harness.send("x");
    harness.now = 90.0;
    harness.send("y");
    assert!(!harness.terminal.poll_drain_input(99.0));
    assert!(harness.terminal.poll_drain_input(100.0));
}

#[test]
fn restores_terminal_modes_synchronously_on_exit() {
    let mut harness = Harness::new();
    harness.send("\x1b[?0u");
    harness.terminal.set_progress(true, 0.0);
    harness.terminal.restore_on_exit("<", ">");
    assert_eq!(
        *harness.terminal.host().sync_writes.borrow(),
        ["<\x1b]9;4;0\x07\x1b[?2004l\x1b[<u\x1b[>4;0m>"]
    );
}

#[test]
fn mirrors_writes_into_the_write_log() {
    let host = FakeHost::with_env(&[(ENV_TUI_WRITE_LOG, "/logs")]);
    host.directories.borrow_mut().insert("/logs".into());
    let mut terminal = ProcessTerminal::new(host);
    terminal.write("hello");
    assert_eq!(
        *terminal.host().appended.borrow(),
        [(
            if cfg!(windows) {
                "\\logs\\tui-2026-01-02_03-04-05-4242.log".to_string()
            } else {
                "/logs/tui-2026-01-02_03-04-05-4242.log".to_string()
            },
            "hello".to_string()
        )]
    );

    let file_host = FakeHost::with_env(&[(ENV_TUI_WRITE_LOG, "/tmp/out.log")]);
    let mut file_terminal = ProcessTerminal::new(file_host);
    file_terminal.write("x");
    assert_eq!(file_terminal.host().appended.borrow()[0].0, "/tmp/out.log");
}

#[test]
fn writes_cursor_and_clear_sequences() {
    let mut terminal = ProcessTerminal::new(FakeHost::new());
    terminal.move_by(3.0);
    terminal.move_by(-2.0);
    terminal.move_by(0.0);
    terminal.hide_cursor();
    terminal.show_cursor();
    terminal.clear_line();
    terminal.clear_from_cursor();
    terminal.clear_screen();
    assert_eq!(
        terminal.host().writes(),
        [
            "\x1b[3B",
            "\x1b[2A",
            "\x1b[?25l",
            "\x1b[?25h",
            "\x1b[K",
            "\x1b[J",
            "\x1b[2J\x1b[H"
        ]
    );
}

#[test]
fn runs_through_the_terminal_trait_object() {
    let mut terminal: Box<dyn Terminal> = Box::new(VirtualTerminal::new(80.0, 24.0));
    terminal.start();
    terminal.feed_stdin("q", 0.0);
    terminal.write("hi");
    terminal.set_title("t");
    assert_eq!(terminal.take_events(), [TerminalEvent::Input("q".into())]);
    assert_eq!((terminal.columns(), terminal.rows()), (80.0, 24.0));
    terminal.stop();
}

#[test]
fn virtual_terminal_records_what_was_written() {
    let mut terminal = VirtualTerminal::new(10.0, 5.0);
    terminal.start();
    terminal.write("abc");
    terminal.move_by(-1.0);
    terminal.clear_screen();
    terminal.set_program_status(ProgramStatus::new(ProgramState::Idle));
    assert!(terminal.is_started());
    assert_eq!(terminal.output(), "\x1b[?2004habc\x1b[1A\x1b[2J\x1b[H");
    assert_eq!(terminal.program_statuses.len(), 1);
}
