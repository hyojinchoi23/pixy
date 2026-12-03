use pixy_tui::components::editor::Cursor;
use pixy_tui::utils::visible_width;

fn is_lines_marker(text: &str) -> bool {
    let Some(start) = text.find("[paste #") else {
        return false;
    };
    let rest = &text[start + "[paste #".len()..];
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0
        && rest[digits..].starts_with(" +")
        && rest[digits + 2..]
            .chars()
            .take_while(char::is_ascii_digit)
            .count()
            > 0
        && rest.contains(" lines]")
}
use crate::editor_support::*;
use pixy_tui::tui::Component;

#[test]
fn creates_a_paste_marker_for_large_pastes() {
    let mut editor = editor();
    let text = paste_with_marker(&mut editor);
    assert!(is_lines_marker(&text));
}

#[test]
fn treats_paste_marker_as_single_unit_for_right_arrow() {
    let mut editor = editor();
    editor.handle_input("A");
    paste_with_marker(&mut editor);
    editor.handle_input("B");
    editor.handle_input("\x01");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
    editor.handle_input("\x1b[C");
    let marker = marker_in(&editor.get_text());
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: 1 + units(&marker)
        }
    );
    editor.handle_input("\x1b[C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: 1 + units(&marker) + 1
        }
    );
}

#[test]
fn treats_paste_marker_as_single_unit_for_left_arrow() {
    let mut editor = editor();
    editor.handle_input("A");
    paste_with_marker(&mut editor);
    editor.handle_input("B");
    editor.handle_input("\x1b[D");
    let marker = marker_in(&editor.get_text());
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: 1 + units(&marker)
        }
    );
    editor.handle_input("\x1b[D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
    editor.handle_input("\x1b[D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
}

#[test]
fn treats_paste_marker_as_single_unit_for_backspace() {
    let mut editor = editor();
    editor.handle_input("A");
    paste_with_marker(&mut editor);
    editor.handle_input("B");
    let marker = marker_in(&editor.get_text());
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: 1 + units(&marker)
        }
    );
    editor.handle_input("\x7f");
    assert_eq!(editor.get_text(), "AB");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
}

#[test]
fn treats_paste_marker_as_single_unit_for_forward_delete() {
    let mut editor = editor();
    editor.handle_input("A");
    paste_with_marker(&mut editor);
    editor.handle_input("B");
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[3~");
    assert_eq!(editor.get_text(), "AB");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
}

#[test]
fn treats_paste_marker_as_single_unit_for_word_movement() {
    let mut editor = editor();
    editor.handle_input("X");
    editor.handle_input(" ");
    paste_with_marker(&mut editor);
    editor.handle_input(" ");
    editor.handle_input("Y");
    let marker = marker_in(&editor.get_text());
    editor.handle_input("\x01");
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: 2 + units(&marker)
        }
    );
}

#[test]
fn undo_restores_marker_after_backspace_deletion() {
    let mut editor = editor();
    editor.handle_input("A");
    paste_with_marker(&mut editor);
    editor.handle_input("B");
    let text_before = editor.get_text();
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x7f");
    assert_eq!(editor.get_text(), "AB");
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), text_before);
}

#[test]
fn undo_after_paste_marker_deletion_restores_the_paste_registry() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    let paste = big_paste("alpha");
    editor.handle_input(&format!("\x1b[200~{paste}\x1b[201~"));
    editor.handle_input("\x7f");
    editor.handle_input("\x1b[45;5u");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), paste);
}

#[test]
fn undo_after_deleting_the_first_of_two_paste_markers_restores_both_registry_entries() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    let paste_a = big_paste("alpha");
    let paste_b = big_paste("beta");
    editor.handle_input(&format!("\x1b[200~{paste_a}\x1b[201~"));
    editor.handle_input(&format!("\x1b[200~{paste_b}\x1b[201~"));
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    editor.handle_input("\x7f");
    editor.handle_input("\x1b[45;5u");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), format!("{paste_a}{paste_b}"));
}

#[test]
fn renumbers_the_paste_registry_in_ascending_id_order_when_markers_are_out_of_order_in_text() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    let paste_a = big_paste("alpha");
    let paste_b = big_paste("beta");
    let paste_c = big_paste("gamma");
    editor.handle_input(&format!("\x1b[200~{paste_a}\x1b[201~"));
    editor.handle_input("\x01");
    editor.handle_input(&format!("\x1b[200~{paste_b}\x1b[201~"));
    editor.handle_input("\x01");
    editor.handle_input(&format!("\x1b[200~{paste_c}\x1b[201~"));
    editor.handle_input("\x05");
    editor.handle_input("\x7f");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), format!("{paste_c}{paste_b}"));
}

#[test]
fn renumbers_short_paste_markers_without_a_size_suffix() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    let paste_a = big_paste("alpha");
    let paste_b = big_paste("beta");
    editor.handle_input(&format!("\x1b[200~{paste_a}\x1b[201~"));
    editor.handle_input(&format!("\x1b[200~{paste_b}\x1b[201~"));
    editor.handle_input("\x15");
    for ch in "[paste #1][paste #2]".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.handle_input("\x1b[D");
    editor.handle_input("\x7f");
    assert_eq!(editor.get_text(), "[paste #1]");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), paste_b);
}

#[test]
fn undo_after_settext_restores_paste_markers_and_registry() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    let paste = big_paste("alpha");
    editor.handle_input(&format!("\x1b[200~{paste}\x1b[201~"));
    editor.set_text("replacement");
    editor.handle_input("\x1b[45;5u");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), paste);
}

#[test]
fn handles_multiple_paste_markers_in_same_line() {
    let mut editor = editor();
    paste_with_marker(&mut editor);
    editor.handle_input(" ");
    paste_with_marker(&mut editor);
    let text = editor.get_text();
    let first = marker_in(&text);
    let second = marker_in(&text[text.find(' ').unwrap()..]);
    assert_eq!(text, format!("{first} {second}"));
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: units(&first)
        }
    );
    editor.handle_input("\x1b[C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: units(&first) + 1
        }
    );
    editor.handle_input("\x1b[C");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: units(&first) + 1 + units(&second)
        }
    );
}

#[test]
fn does_not_treat_manually_typed_marker_like_text_as_atomic_no_valid_paste_id() {
    let mut editor = editor();
    let fake_marker = "[paste #99 +5 lines]";
    for ch in fake_marker.chars() {
        editor.handle_input(&ch.to_string());
    }
    assert_eq!(editor.get_text(), fake_marker);
    editor.handle_input("\x01");
    editor.handle_input("\x1b[C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 1 });
}

#[test]
fn does_not_crash_when_paste_marker_is_wider_than_terminal_width() {
    let mut editor = editor();
    let big_content = "line\n".repeat(47);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    let text = editor.get_text();
    assert!(is_lines_marker(&text), "paste marker should be created");
    assert!(visible_width(&marker_in(&text)) > 8.0);
    let lines = editor.render(8);
    for line in lines.iter() {
        assert!(visible_width(line) <= 8.0, "line exceeds width 8: {line:?}");
    }
}

#[test]
fn does_not_crash_when_text_plus_paste_marker_exceeds_terminal_width_with_cursor_on_marker() {
    let mut editor = editor();
    for _ in 0..35 {
        editor.handle_input("b");
    }
    let big_content = "line\n".repeat(27);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    for _ in 0..4 {
        editor.handle_input("b");
    }
    for _ in 0..5 {
        editor.handle_input("\x1b[D");
    }
    let render_width = 54;
    let lines = editor.render(render_width);
    for line in lines.iter() {
        assert!(
            visible_width(line) <= render_width as f64,
            "line exceeds width {render_width}: {line:?}"
        );
    }
}

#[test]
fn wordwrapline_re_checks_overflow_after_backtracking_to_wrap_opportunity() {
    let mut editor = editor();
    editor.handle_input(" ");
    for _ in 0..35 {
        editor.handle_input("b");
    }
    let big_content = "line\n".repeat(27);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    for _ in 0..4 {
        editor.handle_input("b");
    }
    let render_width = 54;
    let lines = editor.render(render_width);
    for line in lines.iter() {
        assert!(
            visible_width(line) <= render_width as f64,
            "line exceeds width {render_width}: {line:?}"
        );
    }
}

#[test]
fn expands_large_pasted_content_literally_in_getexpandedtext() {
    let mut editor = editor();
    let mut lines: Vec<String> = (1..=10).map(|i| format!("line {i}")).collect();
    lines.push("tokens $1 $2 $& $$ $` $' end".to_string());
    let pasted_text = lines.join("\n");
    editor.handle_input(&format!("\x1b[200~{pasted_text}\x1b[201~"));
    assert!(is_lines_marker(&editor.get_text()));
    assert_eq!(editor.get_expanded_text(), pasted_text);
}

#[test]
fn snaps_to_the_paste_marker_start_when_navigating_down_into_it() {
    let mut editor = editor();
    editor.set_text("12345678901234567890\n\nhello ");
    let big_content = "x".repeat(2000);
    editor.handle_input(&format!("\x1b[200~{big_content}\x1b[201~"));
    editor.render(80);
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
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 6 });
}

#[test]
fn preserves_sticky_column_when_navigating_through_paste_marker_line() {
    let mut editor = editor_sized(30.0, 24.0);
    for ch in "1234567890123456".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.handle_input("\n");
    editor.handle_input("\n");
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", "x".repeat(2000)));
    editor.handle_input("\n");
    editor.handle_input("\n");
    for ch in "abcdefghijklmnop".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.render(30);
    for _ in 0..4 {
        editor.handle_input("\x1b[A");
    }
    editor.handle_input("\x01");
    for _ in 0..10 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 0 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 2, col: 0 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 3, col: 0 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 4, col: 10 });
}

#[test]
fn does_not_get_stuck_moving_down_from_a_multi_visual_line_paste_marker() {
    let mut editor = editor_sized(20.0, 24.0);
    for ch in "abcdefgh".chars() {
        editor.handle_input(&ch.to_string());
    }
    let big_content = "line\n".repeat(100);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    for ch in "ijklmnopqr".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.handle_input("\n");
    for ch in "123456789012345678".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.render(20);
    let text = editor.get_text();
    assert!(is_lines_marker(&text), "paste marker should be created");
    let marker_len = units(&marker_in(&text));
    assert!(marker_len > 20, "marker should be wider than terminal");
    let marker_start = 8;
    let marker_end = marker_start + marker_len;
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    for _ in 0..6 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
    editor.handle_input("\x1b[B");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: marker_start
        }
    );
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor().line, 0);
    assert_eq!(editor.get_cursor().col, marker_end);
    editor.handle_input("\x1b[A");
    assert_eq!(
        editor.get_cursor(),
        Cursor {
            line: 0,
            col: marker_start
        }
    );
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
}

#[test]
fn skips_marker_continuation_vls_when_preferred_col_falls_in_marker_tail() {
    let mut editor = editor_sized(20.0, 24.0);
    for ch in "abcdefgh".chars() {
        editor.handle_input(&ch.to_string());
    }
    let big_content = "line\n".repeat(100);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    for ch in "ijklmnopqr".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.handle_input("\n");
    for ch in "123456789012345678".chars() {
        editor.handle_input(&ch.to_string());
    }
    editor.render(20);
    editor.handle_input("\x1b[A");
    editor.handle_input("\x01");
    for _ in 0..3 {
        editor.handle_input("\x1b[C");
    }
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor().col, 8);
    editor.handle_input("\x1b[B");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 3 });
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor().col, 8);
    editor.handle_input("\x1b[A");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
}

#[test]
fn submits_large_pasted_content_literally() {
    let mut editor = editor();
    let mut lines: Vec<String> = (1..=10).map(|i| format!("line {i}")).collect();
    lines.push("tokens $1 $2 $& $$ $` $' end".to_string());
    let pasted_text = lines.join("\n");
    let submitted = capture_submit(&mut editor);
    editor.handle_input(&format!("\x1b[200~{pasted_text}\x1b[201~"));
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), pasted_text);
}
