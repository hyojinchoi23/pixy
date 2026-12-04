use std::rc::Rc;

use pixy_identity::{ENV_TUI_DEBUG_REDRAW, TUI_CRASH_LOG, TUI_DEBUG_LOG};
use pixy_tui::components::image::{Image, ImageContext, ImageOptions, ImageTheme};
use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::terminal_image::{
    CellDimensions, ImageDimensions, ImageProtocol, KittyEncodeOptions, TerminalCapabilities,
    delete_kitty_image, encode_kitty,
};
use pixy_tui::tui::{
    CURSOR_MARKER, FAKE_CURSOR_END, FAKE_CURSOR_START, OverlayOptions, SizeValue,
    render_fake_cursor,
};
use pixy_tui::tui::{Component, TuiEnv};
use pixy_tui::utils::slice_by_column;

use crate::components_support::{identity, key_context, shared};
use crate::virtual_terminal::{Harness, Shared, TestComponent, VirtualTerminal, comp};

const MAX_RENDER_WRITE_CHARS: usize = 1024 * 1024;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn numbered(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix} {index}"))
        .collect()
}

fn with_component(columns: f64, rows: f64) -> (Harness, Shared) {
    let mut h = Harness::new(columns, rows);
    let component = TestComponent::empty();
    h.tui.add_child(comp(&component));
    (h, component)
}

fn recorder(columns: f64, rows: f64) -> (Harness, Shared) {
    let mut h = Harness::with_terminal(VirtualTerminal::recorder(columns, rows), None, None);
    let component = TestComponent::empty();
    h.tui.add_child(comp(&component));
    (h, component)
}

fn set_lines(component: &Shared, lines: Vec<String>) {
    component.borrow_mut().set_lines(lines);
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn viewport_has(h: &Harness, row: usize, needle: &str) -> bool {
    h.viewport()[row].contains(needle)
}

#[test]
fn renders_keyboard_input_without_waiting_for_a_throttled_frame() {
    let mut h = Harness::new(40.0, 10.0);
    let component = TestComponent::input_recorder();
    {
        let mut inner = component.borrow_mut();
        inner.lines_follow_input = true;
        inner.set_lines(strings(&["initial"]));
    }
    h.tui.add_child(comp(&component));
    h.tui.set_focus(Some(comp(&component)));
    h.tui.start();
    h.render_now();
    let render_count_before_input = component.borrow().render_count;

    set_lines(&component, strings(&["pending"]));
    h.tui.request_render(false);
    h.send_input("first");
    h.send_input("second");
    h.send_input("typed");
    h.tui.poll(h.now).unwrap();

    assert_eq!(
        component.borrow().render_count,
        render_count_before_input + 1
    );
    assert_eq!(component.borrow().lines, strings(&["typed"]));
    h.tui.stop();
}

#[test]
fn writes_redraw_logs_to_the_provided_directory() {
    let log_dir = tempfile::tempdir().unwrap();
    let mut h = Harness::with_terminal(
        VirtualTerminal::new(40.0, 10.0),
        None,
        Some(log_dir.path().to_string_lossy().into_owned()),
    );
    h.host.set_env(ENV_TUI_DEBUG_REDRAW, Some("1"));
    let component = TestComponent::lines(&["test"]);
    h.tui.add_child(comp(&component));
    h.tui.start();
    h.wait_for_render();

    let log = std::fs::read_to_string(log_dir.path().join(TUI_DEBUG_LOG)).unwrap();
    assert!(log.contains("fullRender: first render"));
    h.tui.stop();
}

#[test]
fn does_not_write_duplicate_cursor_markers_to_the_terminal() {
    let (mut h, component) = recorder(80.0, 24.0);
    set_lines(
        &component,
        vec![format!(
            "\x1b[31m界🙂\x1b[0m{CURSOR_MARKER} world{CURSOR_MARKER}"
        )],
    );

    h.render_now();

    let output = h.output();
    assert!(output.contains("\x1b[31m界🙂\x1b[0m world"));
    assert!(!output.contains(CURSOR_MARKER));
    assert!(output.contains("\x1b[5G"));
}

#[test]
fn does_not_write_cursor_markers_from_other_visible_or_scrollback_lines() {
    let (mut h, component) = recorder(80.0, 2.0);
    set_lines(
        &component,
        vec![
            format!("offscreen{CURSOR_MARKER}"),
            format!("a{CURSOR_MARKER}"),
            format!("visible-b{CURSOR_MARKER}"),
        ],
    );

    h.render_now();

    let output = h.output();
    assert!(output.contains("offscreen"));
    assert!(output.contains('a'));
    assert!(!output.contains(CURSOR_MARKER));
    assert!(output.contains("\x1b[10G"));
}

fn kitty_line() -> String {
    format!("\x1b_Ga=T,f=100;{}\x1b\\", "A".repeat(1_200_000))
}

#[test]
fn splits_a_large_full_render_without_changing_its_output() {
    let (mut h, component) = recorder(80.0, 24.0);
    let line = kitty_line();
    set_lines(&component, vec![line.clone(), line.clone()]);

    h.render_now();

    let writes = h.terminal.borrow().data_writes.clone();
    assert!(writes.len() > 2);
    assert!(
        writes
            .iter()
            .all(|write| utf16_len(write) <= MAX_RENDER_WRITE_CHARS)
    );
    assert_eq!(
        writes.concat(),
        format!("\x1b[?2026h{line}\r\n{line}\x1b[?2026l")
    );
}

#[test]
fn splits_large_differential_updates_without_a_full_redraw() {
    let (mut h, component) = recorder(80.0, 24.0);
    set_lines(&component, strings(&["before"]));
    h.render_now();
    h.clear_writes();

    let line = kitty_line();
    set_lines(&component, vec!["before".to_string(), line.clone(), line]);
    h.render_now();

    let writes = h.terminal.borrow().data_writes.clone();
    assert!(writes.len() > 2);
    assert!(
        writes
            .iter()
            .all(|write| utf16_len(write) <= MAX_RENDER_WRITE_CHARS)
    );
    let output = writes.concat();
    assert!(output.starts_with("\x1b[?2026h"));
    assert!(output.ends_with("\x1b[?2026l"));
    assert!(!output.contains("\x1b[2J"));
}

#[test]
fn does_not_write_osc_133_prompt_markers_to_the_terminal() {
    let (mut h, component) = recorder(80.0, 24.0);
    let mut lines = strings(&["\x1b]133;A\x07prompt", "\x1b]133;B\x07\x1b]133;C\x07output"]);
    set_lines(&component, lines.clone());
    h.render_now();
    lines.extend(strings(&[
        "\x1b]133;A\x1b\\reply",
        "\x1b]133;B\x1b\\\x1b]133;C\x1b\\done",
    ]));
    set_lines(&component, lines);
    h.render_now();

    let output = h.output();
    assert!(!output.contains("\x1b]133;"));
    for text in ["prompt", "output", "reply", "done"] {
        assert!(output.contains(text));
    }
}

#[test]
fn writes_the_crash_dump_to_the_os_temp_directory_instead_of_a_home_directory_default() {
    let crash_dir = tempfile::tempdir().unwrap();
    let crash_log_path = crash_dir.path().join(TUI_CRASH_LOG);
    let (mut h, component) = with_component(40.0, 10.0);
    *h.host.tmp_dir.borrow_mut() = crash_dir.path().to_string_lossy().into_owned();
    set_lines(&component, strings(&["ok"]));
    h.tui.start();
    h.wait_for_render();

    set_lines(&component, vec!["ok".to_string(), "x".repeat(60)]);
    let error = h.tui.render_now(false, h.now).unwrap_err();
    assert!(error.message().contains(&*crash_log_path.to_string_lossy()));
    let log = std::fs::read_to_string(&crash_log_path).unwrap();
    assert!(log.contains("Terminal width: 40"));
}

#[test]
fn reports_the_width_error_when_the_crash_dump_cannot_be_written() {
    let crash_dir = tempfile::tempdir().unwrap();
    let log_directory = crash_dir.path().join("not-a-directory");
    std::fs::write(&log_directory, "").unwrap();
    let mut h = Harness::with_terminal(
        VirtualTerminal::new(40.0, 10.0),
        Some(false),
        Some(log_directory.to_string_lossy().into_owned()),
    );
    let component = TestComponent::lines(&["ok"]);
    h.tui.add_child(comp(&component));
    h.tui.start();
    h.wait_for_render();

    set_lines(&component, vec!["ok".to_string(), "x".repeat(60)]);
    let error = h.tui.render_now(false, h.now).unwrap_err();
    assert!(error.message().contains("exceeds terminal width"));
    assert!(error.message().contains("Could not write debug log to "));
    let stops = h
        .terminal
        .borrow()
        .writes
        .iter()
        .filter(|write| write.as_str() == "\x1b[?2004l")
        .count();
    assert_eq!(stops, 1);
}

#[test]
fn deletes_changed_image_ids_before_drawing_moved_placements() {
    let (mut h, component) = with_component(40.0, 10.0);
    let old_image = encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(2.0),
            image_id: Some(42),
            move_cursor: Some(false),
        },
    );
    set_lines(&component, vec!["top".to_string(), old_image]);
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    let new_image = encode_kitty(
        "BBBB",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(1.0),
            image_id: Some(42),
            move_cursor: Some(false),
        },
    );
    set_lines(&component, vec![new_image.clone(), String::new()]);
    h.tui.request_render(false);
    h.wait_for_render();

    let writes = h.output();
    let delete_index = writes.find(&delete_kitty_image(42));
    let draw_index = writes.find(&new_image);
    assert!(delete_index.is_some());
    assert!(draw_index.is_some());
    assert!(delete_index < draw_index);
    h.tui.stop();
}

#[test]
fn redraws_image_lines_when_an_earlier_reserved_image_row_changes() {
    let (mut h, component) = with_component(40.0, 10.0);
    let image = encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(2.0),
            image_id: Some(88),
            move_cursor: Some(false),
        },
    );
    set_lines(&component, vec![String::new(), image.clone()]);
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    set_lines(&component, vec!["covered".to_string(), image.clone()]);
    h.tui.request_render(false);
    h.wait_for_render();

    let writes = h.output();
    let delete_index = writes.find(&delete_kitty_image(88));
    let draw_index = writes.find(&image);
    assert!(delete_index.is_some());
    assert!(draw_index.is_some());
    assert!(delete_index < draw_index);
    assert!(!writes.contains("\x1b[2J"));
    h.tui.stop();
}

#[test]
fn deletes_previously_rendered_image_ids_during_full_redraws() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(
        &component,
        vec![encode_kitty(
            "AAAA",
            &KittyEncodeOptions {
                columns: Some(2.0),
                rows: Some(2.0),
                image_id: Some(77),
                move_cursor: Some(false),
            },
        )],
    );
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    set_lines(&component, strings(&["plain text"]));
    h.tui.request_render(true);
    h.wait_for_render();

    let writes = h.output();
    let delete_index = writes.find(&delete_kitty_image(77));
    let clear_index = writes.find("\x1b[2J");
    assert!(delete_index.is_some());
    assert!(clear_index.is_some());
    assert!(delete_index < clear_index);
    h.tui.stop();
}

#[test]
fn triggers_full_re_render_when_terminal_height_changes() {
    let (mut h, component) = with_component(40.0, 10.0);
    h.host.set_env("TERMUX_VERSION", None);
    set_lines(&component, strings(&["Line 0", "Line 1", "Line 2"]));
    h.tui.start();
    h.wait_for_render();

    let initial_redraws = h.tui.full_redraws();
    h.terminal.borrow_mut().resize(40.0, 15.0);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > initial_redraws);
    assert!(viewport_has(&h, 0, "Line 0"));
    h.tui.stop();
}

#[test]
fn skips_full_re_render_on_height_changes_in_termux() {
    let (mut h, component) = with_component(40.0, 10.0);
    h.host.set_env("TERMUX_VERSION", Some("1"));
    set_lines(&component, numbered("Line", 20));
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    let initial_redraws = h.tui.full_redraws();
    for height in [15.0, 8.0, 14.0, 11.0] {
        h.terminal.borrow_mut().resize(40.0, height);
        h.wait_for_render();
    }

    assert_eq!(h.tui.full_redraws(), initial_redraws);
    assert!(!h.output().contains("\x1b[2J"));
    assert!(!h.output().contains("\x1b[3J"));
    assert!(h.viewport().join("\n").contains("Line 19"));
    h.tui.stop();
}

#[test]
fn triggers_full_re_render_when_terminal_width_changes() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, strings(&["Line 0", "Line 1", "Line 2"]));
    h.tui.start();
    h.wait_for_render();

    let initial_redraws = h.tui.full_redraws();
    h.terminal.borrow_mut().resize(60.0, 10.0);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > initial_redraws);
    h.tui.stop();
}

#[test]
fn clears_empty_rows_when_content_shrinks_significantly() {
    let (mut h, component) = with_component(40.0, 10.0);
    h.tui.set_clear_on_shrink(true);
    set_lines(&component, numbered("Line", 6));
    h.tui.start();
    h.wait_for_render();

    let initial_redraws = h.tui.full_redraws();
    set_lines(&component, strings(&["Line 0", "Line 1"]));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > initial_redraws);
    let viewport = h.viewport();
    assert!(viewport[0].contains("Line 0"));
    assert!(viewport[1].contains("Line 1"));
    assert_eq!(viewport[2].trim(), "");
    assert_eq!(viewport[3].trim(), "");
    h.tui.stop();
}

#[test]
fn handles_shrink_to_single_line() {
    let (mut h, component) = with_component(40.0, 10.0);
    h.tui.set_clear_on_shrink(true);
    set_lines(&component, numbered("Line", 4));
    h.tui.start();
    h.wait_for_render();

    set_lines(&component, strings(&["Only line"]));
    h.tui.request_render(false);
    h.wait_for_render();

    let viewport = h.viewport();
    assert!(viewport[0].contains("Only line"));
    assert_eq!(viewport[1].trim(), "");
    h.tui.stop();
}

#[test]
fn handles_shrink_to_empty() {
    let (mut h, component) = with_component(40.0, 10.0);
    h.tui.set_clear_on_shrink(true);
    set_lines(&component, numbered("Line", 3));
    h.tui.start();
    h.wait_for_render();

    set_lines(&component, Vec::new());
    h.tui.request_render(false);
    h.wait_for_render();

    let viewport = h.viewport();
    assert_eq!(viewport[0].trim(), "");
    assert_eq!(viewport[1].trim(), "");
    h.tui.stop();
}

#[test]
fn tracks_cursor_correctly_when_content_shrinks_with_unchanged_remaining_lines() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, numbered("Line", 5));
    h.tui.start();
    h.wait_for_render();

    set_lines(&component, numbered("Line", 3));
    h.tui.request_render(false);
    h.wait_for_render();

    set_lines(&component, strings(&["Line 0", "CHANGED", "Line 2"]));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(viewport_has(&h, 1, "CHANGED"));
    h.tui.stop();
}

#[test]
fn renders_correctly_when_only_a_middle_line_changes_spinner_case() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, strings(&["Header", "Working...", "Footer"]));
    h.tui.start();
    h.wait_for_render();

    for frame in ["|", "/", "-", "\\"] {
        set_lines(
            &component,
            vec![
                "Header".to_string(),
                format!("Working {frame}"),
                "Footer".to_string(),
            ],
        );
        h.tui.request_render(false);
        h.wait_for_render();

        assert!(viewport_has(&h, 0, "Header"));
        assert!(viewport_has(&h, 1, &format!("Working {frame}")));
        assert!(viewport_has(&h, 2, "Footer"));
    }
    h.tui.stop();
}

#[test]
fn resets_styles_after_each_rendered_line() {
    let (mut h, component) = with_component(20.0, 6.0);
    set_lines(&component, strings(&["\x1b[3mItalic", "Plain"]));
    h.tui.start();
    h.wait_for_render();

    assert!(!h.terminal.borrow().is_italic(1, 0));
    h.tui.stop();
}

#[test]
fn renders_correctly_when_first_line_changes_but_rest_stays_same() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, numbered("Line", 4));
    h.tui.start();
    h.wait_for_render();

    set_lines(
        &component,
        strings(&["CHANGED", "Line 1", "Line 2", "Line 3"]),
    );
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(viewport_has(&h, 0, "CHANGED"));
    assert!(viewport_has(&h, 1, "Line 1"));
    assert!(viewport_has(&h, 2, "Line 2"));
    assert!(viewport_has(&h, 3, "Line 3"));
    h.tui.stop();
}

#[test]
fn renders_correctly_when_last_line_changes_but_rest_stays_same() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, numbered("Line", 4));
    h.tui.start();
    h.wait_for_render();

    set_lines(
        &component,
        strings(&["Line 0", "Line 1", "Line 2", "CHANGED"]),
    );
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(viewport_has(&h, 0, "Line 0"));
    assert!(viewport_has(&h, 1, "Line 1"));
    assert!(viewport_has(&h, 2, "Line 2"));
    assert!(viewport_has(&h, 3, "CHANGED"));
    h.tui.stop();
}

#[test]
fn renders_correctly_when_multiple_non_adjacent_lines_change() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, numbered("Line", 5));
    h.tui.start();
    h.wait_for_render();

    set_lines(
        &component,
        strings(&["Line 0", "CHANGED 1", "Line 2", "CHANGED 3", "Line 4"]),
    );
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(viewport_has(&h, 0, "Line 0"));
    assert!(viewport_has(&h, 1, "CHANGED 1"));
    assert!(viewport_has(&h, 2, "Line 2"));
    assert!(viewport_has(&h, 3, "CHANGED 3"));
    assert!(viewport_has(&h, 4, "Line 4"));
    h.tui.stop();
}

#[test]
fn handles_transition_from_content_to_empty_and_back_to_content() {
    let (mut h, component) = with_component(40.0, 10.0);
    set_lines(&component, numbered("Line", 3));
    h.tui.start();
    h.wait_for_render();

    assert!(viewport_has(&h, 0, "Line 0"));

    set_lines(&component, Vec::new());
    h.tui.request_render(false);
    h.wait_for_render();

    set_lines(&component, strings(&["New Line 0", "New Line 1"]));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(viewport_has(&h, 0, "New Line 0"));
    assert!(viewport_has(&h, 1, "New Line 1"));
    h.tui.stop();
}

#[test]
fn full_re_renders_when_deleted_lines_move_the_viewport_upward() {
    let (mut h, component) = with_component(20.0, 5.0);
    set_lines(&component, numbered("Line", 12));
    h.tui.start();
    h.wait_for_render();

    let initial_redraws = h.tui.full_redraws();
    set_lines(&component, numbered("Line", 7));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > initial_redraws);
    assert_eq!(
        h.viewport(),
        strings(&["Line 2", "Line 3", "Line 4", "Line 5", "Line 6"])
    );
    h.tui.stop();
}

#[test]
fn appends_after_a_shrink_without_another_full_redraw_once_the_viewport_is_reset() {
    let (mut h, component) = with_component(20.0, 5.0);
    set_lines(&component, numbered("Line", 8));
    h.tui.start();
    h.wait_for_render();

    let initial_redraws = h.tui.full_redraws();
    set_lines(&component, strings(&["Line 0", "Line 1"]));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > initial_redraws);
    let redraws_after_shrink = h.tui.full_redraws();

    set_lines(&component, strings(&["Line 0", "Line 1", "Line 2"]));
    h.tui.request_render(false);
    h.wait_for_render();

    assert_eq!(h.tui.full_redraws(), redraws_after_shrink);
    assert_eq!(
        h.viewport(),
        strings(&["Line 0", "Line 1", "Line 2", "", ""])
    );
    h.tui.stop();
}

#[test]
fn clears_stale_content_when_max_lines_rendered_was_inflated_by_a_transient_component() {
    let mut h = Harness::new(40.0, 10.0);
    let chat = TestComponent::empty();
    let editor = TestComponent::empty();
    h.tui.add_child(comp(&chat));
    h.tui.add_child(comp(&editor));

    let editor_lines = strings(&["Editor 0", "Editor 1", "Editor 2"]);
    set_lines(&chat, numbered("Chat", 15));
    set_lines(&editor, editor_lines.clone());
    h.tui.start();
    h.wait_for_render();

    set_lines(&editor, numbered("Selector", 8));
    h.tui.request_render(false);
    h.wait_for_render();

    set_lines(&editor, editor_lines);
    h.tui.request_render(false);
    h.wait_for_render();

    let redraws_before_switch = h.tui.full_redraws();
    set_lines(&chat, numbered("Chat", 12));
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > redraws_before_switch);

    let viewport = h.viewport();
    for line in &viewport {
        assert!(!line.contains("Chat 12"));
        assert!(!line.contains("Chat 13"));
        assert!(!line.contains("Chat 14"));
    }
    assert_eq!(
        viewport,
        strings(&[
            "Chat 5", "Chat 6", "Chat 7", "Chat 8", "Chat 9", "Chat 10", "Chat 11", "Editor 0",
            "Editor 1", "Editor 2",
        ])
    );
    h.tui.stop();
}

#[test]
fn omits_the_focused_fake_cursor_when_truncation_dropped_its_end_marker() {
    let mut h = Harness::with_terminal(VirtualTerminal::new(20.0, 5.0), Some(true), None);
    let base = TestComponent::empty();
    set_lines(
        &base,
        vec![slice_by_column(
            &format!("ab{CURSOR_MARKER}{}def", render_fake_cursor("c")),
            0.0,
            3.0,
            true,
        )],
    );
    h.tui.add_child(comp(&base));
    h.tui.start();
    h.wait_for_render();
    assert!(!h.output().contains("\x1b[7m"));
    assert!(h.output().ends_with("\x1b[3G"));
    h.tui.stop();
}

#[test]
fn keeps_the_cursor_when_an_overlay_ends_directly_left_of_it() {
    for show_hardware_cursor in [false, true] {
        let mut h = Harness::with_terminal(
            VirtualTerminal::new(20.0, 5.0),
            Some(show_hardware_cursor),
            None,
        );
        let base = TestComponent::empty();
        set_lines(
            &base,
            vec![format!("abc{CURSOR_MARKER}{}ef", render_fake_cursor("d"))],
        );
        h.tui.add_child(comp(&base));
        let overlay = TestComponent::lines(&["XXX"]);
        h.tui.show_overlay(
            comp(&overlay),
            Some(OverlayOptions {
                row: Some(SizeValue::Abs(0)),
                col: Some(SizeValue::Abs(0)),
                width: Some(SizeValue::Abs(3)),
                ..Default::default()
            }),
        );
        h.tui.start();
        h.wait_for_render();

        let writes = h.output();
        assert!(writes.contains("XXX"));
        assert_eq!(writes.contains("\x1b[7md"), !show_hardware_cursor);
        assert!(writes.ends_with("\x1b[4G"));
        h.tui.stop();
    }
}

fn kitty_harness(columns: f64, rows: f64) -> (Harness, Shared, Rc<ImageContext>) {
    let (h, component) = with_component(columns, rows);
    h.images
        .borrow_mut()
        .set_capabilities(TerminalCapabilities {
            images: Some(ImageProtocol::Kitty),
            true_color: true,
            hyperlinks: true,
        });
    h.images.borrow_mut().set_cell_dimensions(CellDimensions {
        width_px: 10.0,
        height_px: 10.0,
    });
    let context = Rc::new(ImageContext::new(
        TuiEnv {
            host: h.host.clone(),
            images: h.images.clone(),
        },
        Rc::new(|| 0.5),
    ));
    (h, component, context)
}

fn kitty_image(context: &Rc<ImageContext>, max_width_cells: f64, size_px: f64) -> Image {
    Image::new(
        Rc::clone(context),
        "AAAA",
        "image/png",
        ImageTheme {
            fallback_color: identity(),
        },
        ImageOptions {
            max_width_cells: Some(max_width_cells),
            ..ImageOptions::default()
        },
        Some(ImageDimensions {
            width_px: size_px,
            height_px: size_px,
        }),
    )
}

#[test]
fn clears_reserved_kitty_image_rows_before_drawing_appended_image_placements() {
    let (mut h, component, context) = kitty_harness(40.0, 10.0);
    set_lines(&component, strings(&["before"]));
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    let image_lines = kitty_image(&context, 2.0, 20.0).render(40);
    let image_sequence = image_lines[0].clone();
    let mut lines = strings(&["before"]);
    lines.extend(image_lines.iter().cloned());
    lines.push("after".to_string());
    set_lines(&component, lines);
    h.tui.request_render(false);
    h.wait_for_render();

    let writes = h.output();
    assert!(writes.contains(&format!("\x1b[2K\r\n\x1b[2K\x1b[1A{image_sequence}\x1b[1B")));
    assert!(!writes.contains(&format!("{image_sequence}\r\n\x1b[2K")));
    h.tui.stop();
}

#[test]
fn falls_back_to_full_redraw_when_a_kitty_image_is_taller_than_the_screen() {
    let (mut h, component, context) = kitty_harness(40.0, 2.0);
    set_lines(&component, strings(&["before"]));
    h.tui.start();
    h.wait_for_render();
    let redraws_before_image = h.tui.full_redraws();
    h.clear_writes();

    let mut lines = strings(&["before"]);
    lines.extend(kitty_image(&context, 3.0, 30.0).render(40).iter().cloned());
    lines.push("after".to_string());
    set_lines(&component, lines);
    h.tui.request_render(false);
    h.wait_for_render();

    assert!(h.tui.full_redraws() > redraws_before_image);
    assert!(h.output().contains("\x1b[2J"));
    h.tui.stop();
}

#[test]
fn appends_kitty_images_that_scroll_the_screen_without_a_full_redraw() {
    let (mut h, component, context) = kitty_harness(40.0, 5.0);
    set_lines(&component, strings(&["l0", "l1", "l2", "l3", "l4"]));
    h.tui.start();
    h.wait_for_render();
    let redraws_before_image = h.tui.full_redraws();
    h.clear_writes();

    let image_lines = kitty_image(&context, 3.0, 30.0).render(40);
    let image_sequence = image_lines[0].clone();
    let mut lines = strings(&["l0", "l1", "l2", "l3", "l4"]);
    lines.extend(image_lines.iter().cloned());
    lines.push("after".to_string());
    set_lines(&component, lines.clone());
    h.tui.request_render(false);
    h.wait_for_render();

    let writes = h.output();
    assert_eq!(h.tui.full_redraws(), redraws_before_image);
    assert!(!writes.contains("\x1b[2J"));
    assert!(!writes.contains("\x1b[3J"));
    assert!(writes.contains(&format!(
        "\x1b[2K\r\n\x1b[2K\r\n\x1b[2K\x1b[2A{image_sequence}\x1b[2B"
    )));

    let viewport = h.viewport();
    assert_eq!(viewport[0].trim(), "l4");
    assert_eq!(viewport[4].trim(), "after");

    lines.push("more".to_string());
    set_lines(&component, lines);
    h.tui.request_render(false);
    h.wait_for_render();
    assert_eq!(h.tui.full_redraws(), redraws_before_image);
    assert_eq!(h.viewport()[4].trim(), "more");
    h.tui.stop();
}

#[test]
fn reserves_kitty_image_rows_before_drawing_during_full_redraws() {
    let (mut h, component, context) = kitty_harness(40.0, 5.0);
    set_lines(&component, strings(&["l0", "l1", "l2", "l3", "l4"]));
    h.tui.start();
    h.wait_for_render();
    let redraws_before_image = h.tui.full_redraws();
    h.clear_writes();

    let image_lines = kitty_image(&context, 3.0, 30.0).render(40);
    let image_sequence = image_lines[0].clone();
    let mut lines = strings(&["l0", "l1", "l2", "l3", "l4"]);
    lines.extend(image_lines.iter().cloned());
    lines.push("after".to_string());
    set_lines(&component, lines);
    h.tui.request_render(true);
    h.wait_for_render();

    let writes = h.output();
    assert!(h.tui.full_redraws() > redraws_before_image);
    assert!(writes.contains(&format!("\r\n\r\n\x1b[2A{image_sequence}\x1b[2B")));
    assert!(!writes.contains(&format!("{image_sequence}\r\n\x1b[0m")));
    h.tui.stop();
}

#[test]
fn does_not_use_cursor_up_placement_for_kitty_images_taller_than_the_viewport() {
    let (mut h, component, context) = kitty_harness(40.0, 5.0);
    set_lines(&component, strings(&["before"]));
    h.tui.start();
    h.wait_for_render();
    h.clear_writes();

    let image_lines = kitty_image(&context, 6.0, 60.0).render(40);
    let image_sequence = image_lines[0].clone();
    assert!(image_lines.len() > 5);

    let mut lines = strings(&["before"]);
    lines.extend(image_lines.iter().cloned());
    lines.push("after".to_string());
    set_lines(&component, lines);
    h.tui.request_render(true);
    h.wait_for_render();

    let writes = h.output();
    assert!(writes.contains(&image_sequence));
    assert!(!writes.contains(&format!("\x1b[{}A{image_sequence}", image_lines.len() - 1)));
    h.tui.stop();
}

#[test]
fn draws_the_focused_fake_cursor_in_reverse_video_and_omits_it_when_the_hardware_cursor_is_shown() {
    let mut h = Harness::new(20.0, 5.0);
    let (input, input_ref) = shared(Input::new(key_context(), InputOptions::default()));
    input.borrow_mut().set_value("abc");
    input.borrow_mut().handle_input("\x01");
    h.tui.add_child(input_ref.clone());
    h.tui.set_focus(Some(input_ref));
    h.tui.start();
    h.wait_for_render();
    assert!(h.output().contains("> \x1b[7ma\x1b[27mbc"));

    h.clear_writes();
    h.tui.set_show_hardware_cursor(true);
    h.wait_for_render();
    assert!(!h.output().contains("\x1b[7m"));
    for marker in [CURSOR_MARKER, FAKE_CURSOR_START, FAKE_CURSOR_END] {
        assert!(!h.output().contains(marker));
    }

    h.tui.stop();
}

#[test]
fn keeps_the_fake_cursor_of_an_unfocused_input_when_the_hardware_cursor_is_shown() {
    let mut h = Harness::with_terminal(VirtualTerminal::new(20.0, 5.0), Some(true), None);
    let (input, input_ref) = shared(Input::new(key_context(), InputOptions::default()));
    input.borrow_mut().set_value("abc");
    input.borrow_mut().handle_input("\x01");
    h.tui.add_child(input_ref);
    h.tui.start();
    h.wait_for_render();
    assert!(h.output().contains("> \x1b[7ma\x1b[27mbc"));
    h.tui.stop();
}
