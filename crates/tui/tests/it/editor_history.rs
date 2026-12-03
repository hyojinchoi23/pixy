use crate::editor_support::*;
use pixy_tui::components::editor::Cursor;
use pixy_tui::tui::Component;

#[test]
fn does_nothing_on_up_arrow_when_history_is_empty() {
    let mut editor = editor();
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn shows_most_recent_history_entry_on_up_arrow_when_editor_is_empty() {
    let mut editor = editor();
    editor.add_to_history("first prompt");
    editor.add_to_history("second prompt");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second prompt");
}

#[test]
fn cycles_through_history_entries_on_repeated_up_arrow() {
    let mut editor = editor();
    editor.add_to_history("first");
    editor.add_to_history("second");
    editor.add_to_history("third");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "third");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "first");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "first");
}

#[test]
fn jumps_to_start_before_entering_history_from_a_non_empty_draft() {
    let mut editor = editor();
    editor.add_to_history("prompt");
    editor.set_text("draft");
    editor.handle_input("\x1b[D");
    editor.handle_input("\x1b[D");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "draft");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "prompt");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "draft");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn navigates_forward_through_history_with_down_arrow() {
    let mut editor = editor();
    editor.add_to_history("first");
    editor.add_to_history("second");
    editor.add_to_history("third");
    editor.set_text("draft");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "third");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "draft");
}

#[test]
fn exits_history_mode_when_typing_a_character() {
    let mut editor = editor();
    editor.add_to_history("old prompt");
    editor.handle_input("\x1b[A");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "xold prompt");
}

#[test]
fn exits_history_mode_on_settext() {
    let mut editor = editor();
    editor.add_to_history("first");
    editor.add_to_history("second");
    editor.handle_input("\x1b[A");
    editor.set_text("");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second");
}

#[test]
fn does_not_add_empty_strings_to_history() {
    let mut editor = editor();
    editor.add_to_history("");
    editor.add_to_history("   ");
    editor.add_to_history("valid");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "valid");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "valid");
}

#[test]
fn does_not_add_consecutive_duplicates_to_history() {
    let mut editor = editor();
    editor.add_to_history("same");
    editor.add_to_history("same");
    editor.add_to_history("same");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "same");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "same");
}

#[test]
fn moves_a_non_consecutive_duplicate_to_the_most_recent_position() {
    let mut editor = editor();
    editor.add_to_history("first");
    editor.add_to_history("second");
    editor.add_to_history("first");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "first");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second");
}

#[test]
fn does_not_grow_when_the_same_prompts_are_re_added() {
    let mut editor = editor();
    for prompt in ["p1", "p2", "p3", "p4", "p5"] {
        editor.add_to_history(prompt);
    }
    for prompt in ["p1", "p2", "p3"] {
        editor.add_to_history(prompt);
    }
    let seen: Vec<String> = (0..6)
        .map(|_| {
            editor.handle_input("\x1b[A");
            editor.get_text()
        })
        .collect();
    assert_eq!(seen, ["p3", "p2", "p1", "p5", "p4", "p4"]);
}

#[test]
fn uses_cursor_movement_instead_of_history_when_editor_has_content() {
    let mut editor = editor();
    editor.add_to_history("history item");
    editor.set_text("line1\nline2");
    editor.handle_input("\x1b[A");
    editor.handle_input("X");
    assert_eq!(editor.get_text(), "line1X\nline2");
}

#[test]
fn limits_history_to_100_entries() {
    let mut editor = editor();
    for i in 0..105 {
        editor.add_to_history(&format!("prompt {i}"));
    }
    for _ in 0..100 {
        editor.handle_input("\x1b[A");
    }
    assert_eq!(editor.get_text(), "prompt 5");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "prompt 5");
}

#[test]
fn places_cursor_at_start_after_browsing_history_upward() {
    let mut editor = editor();
    editor.add_to_history("older entry");
    editor.add_to_history("line1\nline2\nline3");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "older entry");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn places_cursor_at_end_after_browsing_history_downward() {
    let mut editor = editor();
    editor.add_to_history("older entry");
    editor.add_to_history("line1\nline2\nline3");
    editor.add_to_history("newer entry");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 5 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "newer entry");
}

#[test]
fn allows_opposite_direction_cursor_movement_within_multi_line_history_entry() {
    let mut editor = editor();
    editor.add_to_history("line1\nline2\nline3");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 0 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn returns_cursor_position() {
    let mut editor = editor();
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("a");
    editor.handle_input("b");
    editor.handle_input("c");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1b[D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 2 });
}

#[test]
fn returns_lines_as_a_defensive_copy() {
    let mut editor = editor();
    editor.set_text("a\nb");
    let mut lines = editor.get_lines();
    assert_eq!(lines, ["a", "b"]);
    lines[0] = "mutated".to_string();
    assert_eq!(editor.get_lines(), ["a", "b"]);
}

#[test]
fn inserts_backslash_immediately_no_buffering() {
    let mut editor = editor();
    editor.handle_input("\\");
    assert_eq!(editor.get_text(), "\\");
}

#[test]
fn converts_standalone_backslash_to_newline_on_enter() {
    let mut editor = editor();
    editor.handle_input("\\");
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "\n");
}

#[test]
fn inserts_backslash_normally_when_followed_by_other_characters() {
    let mut editor = editor();
    editor.handle_input("\\");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "\\x");
}

#[test]
fn does_not_trigger_newline_when_backslash_is_not_immediately_before_cursor() {
    let mut editor = editor();
    let submitted = capture_submits(&mut editor);
    editor.handle_input("\\");
    editor.handle_input("x");
    editor.handle_input("\r");
    assert_eq!(submitted.borrow().len(), 1);
}

#[test]
fn only_removes_one_backslash_when_multiple_are_present() {
    let mut editor = editor();
    editor.handle_input("\\");
    editor.handle_input("\\");
    editor.handle_input("\\");
    assert_eq!(editor.get_text(), "\\\\\\");
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "\\\\\n");
}

#[test]
fn ignores_printable_csi_u_sequences_with_unsupported_modifiers() {
    let mut editor = editor();
    editor.handle_input("\x1b[99;9u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn inserts_shifted_csi_u_letters_as_text() {
    let mut editor = editor();
    editor.handle_input("\x1b[69;2u");
    assert_eq!(editor.get_text(), "E");
}

#[test]
fn inserts_shifted_xterm_modifyotherkeys_letters_as_text() {
    let mut editor = editor();
    editor.handle_input("\x1b[27;2;69~");
    assert_eq!(editor.get_text(), "E");
}
