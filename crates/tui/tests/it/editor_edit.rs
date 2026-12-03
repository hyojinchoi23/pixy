use pixy_tui::components::editor::Cursor;
use std::cell::Cell;
use std::rc::Rc;

use pixy_tui::autocomplete::AutocompleteSuggestions;
use pixy_tui::components::editor::Editor;

fn position_cursor(editor: &mut Editor, line: usize, col: usize) {
    for _ in 0..20 {
        editor.handle_input("\x1b[A");
    }
    for _ in 0..line {
        editor.handle_input("\x1b[B");
    }
    editor.handle_input("\x01");
    for _ in 0..col {
        editor.handle_input("\x1b[C");
    }
}
use crate::editor_support::*;
use pixy_tui::tui::Component;

#[test]
fn ctrl_plus_w_saves_deleted_text_to_kill_ring_and_ctrl_plus_y_yanks_it() {
    let mut editor = editor();
    editor.set_text("foo bar baz");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo bar ");
    editor.handle_input("\x01");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "bazfoo bar ");
}

#[test]
fn ctrl_plus_u_saves_deleted_text_to_kill_ring() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "world");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn ctrl_plus_k_saves_deleted_text_to_kill_ring() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    editor.handle_input("\x0b");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn ctrl_plus_y_does_nothing_when_kill_ring_is_empty() {
    let mut editor = editor();
    editor.set_text("test");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "test");
}

#[test]
fn alt_plus_y_cycles_through_kill_ring_after_ctrl_plus_y() {
    let mut editor = editor();
    editor.set_text("first");
    editor.handle_input("\x17");
    editor.set_text("second");
    editor.handle_input("\x17");
    editor.set_text("third");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "third");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "first");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "third");
}

#[test]
fn alt_plus_y_does_nothing_if_not_preceded_by_yank() {
    let mut editor = editor();
    editor.set_text("test");
    editor.handle_input("\x17");
    editor.set_text("other");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "otherx");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "otherx");
}

#[test]
fn alt_plus_y_does_nothing_if_kill_ring_has_1_entry() {
    let mut editor = editor();
    editor.set_text("only");
    editor.handle_input("\x17");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "only");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "only");
}

#[test]
fn consecutive_ctrl_plus_w_accumulates_into_one_kill_ring_entry() {
    let mut editor = editor();
    editor.set_text("one two three");
    editor.handle_input("\x17");
    editor.handle_input("\x17");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "one two three");
}

#[test]
fn ctrl_plus_u_accumulates_multiline_deletes_including_newlines() {
    let mut editor = editor();
    editor.set_text("line1\nline2\nline3");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "line1\nline2\n");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "line1\nline2");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "line1\n");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "line1");
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
}

#[test]
fn backward_deletions_prepend_forward_deletions_append_during_accumulation() {
    let mut editor = editor();
    editor.set_text("prefix|suffix");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x0b");
    editor.handle_input("\x0b");
    assert_eq!(editor.get_text(), "prefix");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "prefix|suffix");
}

#[test]
fn non_delete_actions_break_kill_accumulation() {
    let mut editor = editor();
    editor.set_text("foo bar baz");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo bar ");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "foo bar x");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo bar ");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "foo bar x");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "foo bar baz");
}

#[test]
fn non_yank_actions_break_alt_plus_y_chain() {
    let mut editor = editor();
    editor.set_text("first");
    editor.handle_input("\x17");
    editor.set_text("second");
    editor.handle_input("\x17");
    editor.set_text("");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "secondx");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "secondx");
}

#[test]
fn kill_ring_rotation_persists_after_cycling() {
    let mut editor = editor();
    editor.set_text("first");
    editor.handle_input("\x17");
    editor.set_text("second");
    editor.handle_input("\x17");
    editor.set_text("third");
    editor.handle_input("\x17");
    editor.set_text("");
    editor.handle_input("\x19");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("x");
    editor.set_text("");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "second");
}

#[test]
fn consecutive_deletions_across_lines_coalesce_into_one_entry() {
    let mut editor = editor();
    editor.set_text("1\n2\n3");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "1\n2\n");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "1\n2");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "1\n");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "1");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "1\n2\n3");
}

#[test]
fn ctrl_plus_k_at_line_end_deletes_newline_and_coalesces() {
    let mut editor = editor();
    editor.set_text("");
    editor.handle_input("a");
    editor.handle_input("b");
    editor.handle_input("\n");
    editor.handle_input("c");
    editor.handle_input("d");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x05");
    editor.handle_input("\x0b");
    assert_eq!(editor.get_text(), "abcd");
    editor.handle_input("\x0b");
    assert_eq!(editor.get_text(), "ab");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "ab\ncd");
}

#[test]
fn handles_yank_in_middle_of_text() {
    let mut editor = editor();
    editor.set_text("word");
    editor.handle_input("\x17");
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello wordworld");
}

#[test]
fn handles_yank_pop_in_middle_of_text() {
    let mut editor = editor();
    editor.set_text("FIRST");
    editor.handle_input("\x17");
    editor.set_text("SECOND");
    editor.handle_input("\x17");
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello SECONDworld");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "hello FIRSTworld");
}

#[test]
fn multiline_yank_and_yank_pop_in_middle_of_text() {
    let mut editor = editor();
    editor.set_text("SINGLE");
    editor.handle_input("\x17");
    editor.set_text("A\nB");
    editor.handle_input("\x15");
    editor.handle_input("\x15");
    editor.handle_input("\x15");
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello A\nBworld");
    editor.handle_input("\x1by");
    assert_eq!(editor.get_text(), "hello SINGLEworld");
}

#[test]
fn alt_plus_d_deletes_word_forward_and_saves_to_kill_ring() {
    let mut editor = editor();
    editor.set_text("hello world test");
    editor.handle_input("\x01");
    editor.handle_input("\x1bd");
    assert_eq!(editor.get_text(), " world test");
    editor.handle_input("\x1bd");
    assert_eq!(editor.get_text(), " test");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello world test");
}

#[test]
fn alt_plus_d_at_end_of_line_deletes_newline() {
    let mut editor = editor();
    editor.set_text("line1\nline2");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x05");
    editor.handle_input("\x1bd");
    assert_eq!(editor.get_text(), "line1line2");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "line1\nline2");
}

#[test]
fn does_nothing_when_undo_stack_is_empty() {
    let mut editor = editor();
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn coalesces_consecutive_word_characters_into_one_undo_unit() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn undoes_spaces_one_at_a_time() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input(" ");
    assert_eq!(editor.get_text(), "hello  ");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello ");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn undoes_newlines_and_signals_next_word_to_capture_state() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input("\n");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "hello\nworld");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello\n");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn deletes_with_shift_plus_backspace_and_shift_plus_delete() {
    let mut editor = editor();
    editor.set_text("abcdef");
    editor.handle_input("\x1b[27;2;127~");
    editor.handle_input("\x1b[127;2u");
    assert_eq!(editor.get_text(), "abcd");
    editor.handle_input("\x1b[H");
    editor.handle_input("\x1b[3;2~");
    assert_eq!(editor.get_text(), "bcd");
}

#[test]
fn undoes_backspace() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input("\x7f");
    assert_eq!(editor.get_text(), "hell");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
}

#[test]
fn undoes_forward_delete() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[3~");
    assert_eq!(editor.get_text(), "hllo");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
}

#[test]
fn undoes_ctrl_plus_w_delete_word_backward() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "hello ");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn undoes_ctrl_plus_k_delete_to_line_end() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x0b");
    assert_eq!(editor.get_text(), "hello ");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("|");
    assert_eq!(editor.get_text(), "hello |world");
}

#[test]
fn undoes_ctrl_plus_u_delete_to_line_start() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x15");
    assert_eq!(editor.get_text(), "world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn undoes_yank() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("\x17");
    editor.handle_input("\x19");
    assert_eq!(editor.get_text(), "hello ");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn undoes_single_line_paste_atomically() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[200~beep boop\x1b[201~");
    assert_eq!(editor.get_text(), "hellobeep boop world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("|");
    assert_eq!(editor.get_text(), "hello| world");
}

#[test]
fn does_not_trigger_autocomplete_during_single_line_paste() {
    let mut editor = editor();
    let calls = Rc::new(Cell::new(0));
    let counter = Rc::clone(&calls);
    editor.set_autocomplete_provider(MockProvider::new(move |_, _, _, _| {
        counter.set(counter.get() + 1);
        None
    }));
    editor.handle_input("\x1b[200~look at @node_modules/react/index.js please\x1b[201~");
    assert_eq!(
        editor.get_text(),
        "look at @node_modules/react/index.js please"
    );
    assert_eq!(calls.get(), 0);
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn decodes_csi_u_ctrl_plus_letter_sequences_inside_bracketed_paste_tmux_popup() {
    let mut editor = editor();
    editor.handle_input("\x1b[200~line1\x1b[106;5uline2\x1b[106;5uline3\x1b[201~");
    assert_eq!(editor.get_text(), "line1\nline2\nline3");
}

#[test]
fn undoes_multi_line_paste_atomically() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[200~line1\nline2\nline3\x1b[201~");
    assert_eq!(editor.get_text(), "helloline1\nline2\nline3 world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("|");
    assert_eq!(editor.get_text(), "hello| world");
}

#[test]
fn undoes_inserttextatcursor_atomically() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    editor.insert_text_at_cursor("/tmp/image.png");
    assert_eq!(editor.get_text(), "hello/tmp/image.png world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("|");
    assert_eq!(editor.get_text(), "hello| world");
}

#[test]
fn inserttextatcursor_handles_multiline_text() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    editor.insert_text_at_cursor("line1\nline2\nline3");
    assert_eq!(editor.get_text(), "helloline1\nline2\nline3 world");
    let cursor = editor.get_cursor();
    assert_eq!(cursor.line, 2);
    assert_eq!(cursor.col, 5);
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn inserttextatcursor_normalizes_crlf_and_cr_line_endings() {
    let mut editor = editor();
    editor.set_text("");
    editor.insert_text_at_cursor("a\r\nb\r\nc");
    assert_eq!(editor.get_text(), "a\nb\nc");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
    editor.insert_text_at_cursor("x\ry\rz");
    assert_eq!(editor.get_text(), "x\ny\nz");
}

#[test]
fn undoes_settext_to_empty_string() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "hello world");
    editor.set_text("");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
}

#[test]
fn clears_undo_stack_on_submit() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), "hello");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
}

#[test]
fn exits_history_browsing_mode_on_undo() {
    let mut editor = editor();
    editor.add_to_history("hello");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "world");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "hello");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "world");
}

#[test]
fn undo_restores_to_pre_history_state_even_after_multiple_history_navigations() {
    let mut editor = editor();
    editor.add_to_history("first");
    editor.add_to_history("second");
    editor.add_to_history("third");
    editor.handle_input("c");
    editor.handle_input("u");
    editor.handle_input("r");
    editor.handle_input("r");
    editor.handle_input("e");
    editor.handle_input("n");
    editor.handle_input("t");
    assert_eq!(editor.get_text(), "current");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "third");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "second");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_text(), "first");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "current");
}

#[test]
fn cursor_movement_starts_new_undo_unit() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("w");
    editor.handle_input("o");
    editor.handle_input("r");
    editor.handle_input("l");
    editor.handle_input("d");
    assert_eq!(editor.get_text(), "hello world");
    for _ in 0..5 {
        editor.handle_input("\x1b[D");
    }
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input("l");
    assert_eq!(editor.get_text(), "hello lolworld");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello world");
    editor.handle_input("|");
    assert_eq!(editor.get_text(), "hello |world");
}

#[test]
fn no_op_delete_operations_do_not_push_undo_snapshots() {
    let mut editor = editor();
    editor.handle_input("h");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    assert_eq!(editor.get_text(), "hello");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "");
    editor.handle_input("\x17");
    editor.handle_input("\x17");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "hello");
}

#[test]
fn undoes_autocomplete() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|lines, _, cursor_col, _| {
        let prefix = slice16(lines.first().map_or("", String::as_str), 0, cursor_col);
        (prefix == "di").then(|| AutocompleteSuggestions {
            items: vec![item("dist/", "dist/")],
            prefix: "di".to_string(),
        })
    }));
    editor.handle_input("d");
    editor.handle_input("i");
    assert_eq!(editor.get_text(), "di");
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "dist/");
    assert!(!editor.is_showing_autocomplete());
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "di");
}

#[test]
fn jumps_forward_to_first_occurrence_of_character_on_same_line() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("o");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
}

#[test]
fn jumps_forward_to_next_occurrence_after_cursor() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    for _ in 0..4 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
    editor.handle_input("\x1d");
    editor.handle_input("o");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
}

#[test]
fn jumps_forward_across_multiple_lines() {
    let mut editor = editor();
    editor.set_text("abc\ndef\nghi");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("g");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 0 });
}

#[test]
fn jumps_backward_to_first_occurrence_before_cursor_on_same_line() {
    let mut editor = editor();
    editor.set_text("hello world");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
    editor.handle_input("\x1b\x1d");
    editor.handle_input("o");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
}

#[test]
fn jumps_backward_across_multiple_lines() {
    let mut editor = editor();
    editor.set_text("abc\ndef\nghi");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 3 });
    editor.handle_input("\x1b\x1d");
    editor.handle_input("a");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn does_nothing_when_character_is_not_found_forward() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("z");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn does_nothing_when_character_is_not_found_backward() {
    let mut editor = editor();
    editor.set_text("hello world");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
    editor.handle_input("\x1b\x1d");
    editor.handle_input("z");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
}

#[test]
fn is_case_sensitive() {
    let mut editor = editor();
    editor.set_text("Hello World");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("h");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("W");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
}

#[test]
fn cancels_jump_mode_when_ctrl_plus_is_pressed_again() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("\x1d");
    editor.handle_input("o");
    assert_eq!(editor.get_text(), "ohello world");
}

#[test]
fn cancels_jump_mode_on_escape_and_processes_the_escape() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("\x1b");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("o");
    assert_eq!(editor.get_text(), "ohello world");
}

#[test]
fn cancels_backward_jump_mode_when_ctrl_plus_alt_plus_is_pressed_again() {
    let mut editor = editor();
    editor.set_text("hello world");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
    editor.handle_input("\x1b\x1d");
    editor.handle_input("\x1b\x1d");
    editor.handle_input("o");
    assert_eq!(editor.get_text(), "hello worldo");
}

#[test]
fn searches_for_special_characters() {
    let mut editor = editor();
    editor.set_text("foo(bar) = baz;");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("(");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1d");
    editor.handle_input("=");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 9 });
}

#[test]
fn handles_empty_text_gracefully() {
    let mut editor = editor();
    editor.set_text("");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1d");
    editor.handle_input("x");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn resets_lastaction_when_jumping() {
    let mut editor = editor();
    editor.set_text("hello world");
    editor.handle_input("\x01");
    editor.handle_input("x");
    assert_eq!(editor.get_text(), "xhello world");
    editor.handle_input("\x1d");
    editor.handle_input("o");
    editor.handle_input("Y");
    assert_eq!(editor.get_text(), "xhellYo world");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "xhello world");
}

#[test]
fn preserves_target_column_when_moving_up_through_a_shorter_line() {
    let mut editor = editor();
    editor.set_text("2222222222x222\n\n1111111111_111111111111");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 23 });
    editor.handle_input("\x01");
    for _ in 0..10 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 10 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 0 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
}

#[test]
fn preserves_target_column_when_moving_down_through_a_shorter_line() {
    let mut editor = editor();
    editor.set_text("1111111111_111\n\n2222222222x222222222222");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    for _ in 0..10 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 0 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 10 });
}

#[test]
fn resets_sticky_column_on_horizontal_movement_left_arrow() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 5 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.handle_input("\x1b[D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 4 });
}

#[test]
fn resets_sticky_column_on_horizontal_movement_right_arrow() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    for _ in 0..5 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 5 });
    editor.handle_input("\x1b[C");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 6 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
}

#[test]
fn resets_sticky_column_on_typing() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..8 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("X");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 9 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 9 });
}

#[test]
fn resets_sticky_column_on_backspace() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..8 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x7f");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 7 });
}

#[test]
fn resets_sticky_column_on_ctrl_plus_a_move_to_line_start() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..8 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 0 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn resets_sticky_column_on_ctrl_plus_e_move_to_line_end() {
    let mut editor = editor();
    editor.set_text("12345\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..3 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x05");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 5 });
}

#[test]
fn resets_sticky_column_on_word_movement_ctrl_plus_left() {
    let mut editor = editor();
    editor.set_text("hello world\n\nhello world");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 11 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 6 });
}

#[test]
fn resets_sticky_column_on_word_movement_ctrl_plus_right() {
    let mut editor = editor();
    editor.set_text("hello world\n\nhello world");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 0 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 5 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
}

#[test]
fn resets_sticky_column_on_undo() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    for _ in 0..8 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 8 });
    editor.handle_input("X");
    assert_eq!(editor.get_text(), "1234567890\n\n12345678X90");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 9 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 9 });
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "1234567890\n\n1234567890");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 8 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
}

#[test]
fn handles_multiple_consecutive_up_down_movements() {
    let mut editor = editor();
    editor.set_text("1234567890\nab\ncd\nef\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..7 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 4, col: 7 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 4, col: 7 });
}

#[test]
fn moves_correctly_through_wrapped_visual_lines_without_getting_stuck() {
    let rig = Rig::new(15.0, 24.0);
    let mut editor = rig.editor();
    editor.set_text("short\n123456789012345678901234567890");
    editor.render(15);
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 30 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor().line, 1);
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor().line, 1);
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor().line, 0);
}

#[test]
fn handles_settext_resetting_sticky_column() {
    let mut editor = editor();
    editor.set_text("1234567890\n\n1234567890");
    editor.handle_input("\x01");
    for _ in 0..8 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.set_text("abcdefghij\n\nabcdefghij");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 10 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
}

#[test]
fn sets_preferredvisualcol_when_pressing_right_at_end_of_prompt_last_line() {
    let mut editor = editor();
    editor.set_text("111111111x1111111111\n\n333333333_");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    editor.handle_input("\x05");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 20 });
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 10 });
    editor.handle_input("\x1b[C");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 10 });
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
}

#[test]
fn handles_editor_resizes_when_preferredvisualcol_is_on_the_same_line() {
    let mut editor = editor_sized(80.0, 24.0);
    editor.set_text("12345678901234567890\n\n12345678901234567890");
    editor.handle_input("\x01");
    for _ in 0..15 {
        editor.handle_input("\x1b[C");
    }
    editor.handle_input("\x1b[A");
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 15 });
    editor.render(12);
    editor.handle_input("\x1b[B");
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor().col, 4);
}

#[test]
fn handles_editor_resizes_when_preferredvisualcol_is_on_a_different_line() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    editor.set_text("short\n12345678901234567890");
    editor.handle_input("\x01");
    for _ in 0..15 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 15 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.render(10);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 8 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.render(80);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 15 });
}

#[test]
fn rewrapped_lines_target_fits_current_visual_column() {
    let mut editor = editor_sized(80.0, 24.0);
    editor.set_text("abcdefghijklmnopqr\n123456789012345678");
    position_cursor(&mut editor, 0, 18);
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 18 });
    editor.render(10);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 8 });
    editor.render(80);
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 8 });
}

#[test]
fn rewrapped_lines_target_shorter_than_current_visual_column() {
    let mut editor = editor_sized(80.0, 24.0);
    editor.set_text("abcdefghijklmnopqr\n123456789012345678\nab");
    position_cursor(&mut editor, 0, 18);
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 18 });
    editor.render(10);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 8 });
    editor.render(80);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 2 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 8 });
}
