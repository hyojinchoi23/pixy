use pixy_tui::components::editor::Cursor;
use pixy_tui::tui::{MouseResponse, TuiMouseEventType};

use crate::editor_support::*;
use pixy_tui::tui::Component;

fn result(response: Option<MouseResponse>) -> Option<(bool, bool)> {
    match response? {
        MouseResponse::Result(result) => Some((result.handled, result.focus)),
        MouseResponse::Dispatched(_) => None,
    }
}

#[test]
fn click_on_a_content_row_positions_the_cursor() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.render(80);
    let response = editor.handle_mouse(&click(3, 1, 80));
    assert_eq!(result(response), Some((true, true)));
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
}

#[test]
fn click_past_the_last_content_row_is_handled_without_moving_the_cursor() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.render(80);
    let response = editor.handle_mouse(&click(3, 5, 80));
    assert_eq!(result(response), Some((true, true)));
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
}

#[test]
fn press_events_are_left_to_the_renderer() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.render(80);
    let mut press = click(3, 1, 80);
    press.kind = TuiMouseEventType::Press;
    assert!(editor.handle_mouse(&press).is_none());
}

#[test]
fn clicking_an_autocomplete_row_applies_the_completion() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|_, _, _, _| {
        suggestions("/", vec![item("/alpha", "alpha"), item("/beta", "beta")])
    }));
    editor.handle_input("/");
    assert!(editor.is_showing_autocomplete());
    editor.render(80);
    let response = editor.handle_mouse(&click(2, 4, 80));
    assert_eq!(result(response), Some((true, true)));
    assert_eq!(editor.get_text(), "/beta");
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn next_deadline_reports_the_pending_debounce_until_it_runs() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    editor.set_autocomplete_provider(MockProvider::new(|_, _, _, _| None));
    assert_eq!(editor.next_deadline(), None);
    type_chars(&mut editor, "@a");
    assert_eq!(editor.next_deadline(), Some(20.0));
    rig.advance(20.0);
    editor.poll();
    assert_eq!(editor.next_deadline(), None);
}

#[test]
fn focus_state_controls_the_hardware_cursor_marker() {
    let mut editor = editor();
    editor.set_text("a");
    assert!(!editor.render(20)[1].contains(pixy_tui::tui::CURSOR_MARKER));
    editor.set_focused(true);
    assert!(editor.render(20)[1].contains(pixy_tui::tui::CURSOR_MARKER));
}
