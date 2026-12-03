use pixy_tui::components::editor::EditorOptions;
use pixy_tui::components::editor::{Cursor, word_wrap_line};
use pixy_tui::tui::{FAKE_CURSOR_START, render_fake_cursor};
use pixy_tui::utils::visible_width;
use pixy_tui::word_navigation::Segment;

fn segment(text: &str, index: usize) -> Segment {
    Segment {
        segment: text.to_string(),
        index,
        is_word_like: false,
    }
}
use crate::editor_support::*;
use pixy_tui::tui::Component;

#[test]
fn inserts_mixed_ascii_umlauts_and_emojis_as_literal_text() {
    let mut editor = editor();
    editor.handle_input("H");
    editor.handle_input("e");
    editor.handle_input("l");
    editor.handle_input("l");
    editor.handle_input("o");
    editor.handle_input(" ");
    editor.handle_input("ä");
    editor.handle_input("ö");
    editor.handle_input("ü");
    editor.handle_input(" ");
    editor.handle_input("😀");
    let text = editor.get_text();
    assert_eq!(text, "Hello äöü 😀");
}

#[test]
fn deletes_single_code_unit_unicode_characters_umlauts_with_backspace() {
    let mut editor = editor();
    editor.handle_input("ä");
    editor.handle_input("ö");
    editor.handle_input("ü");
    editor.handle_input("\x7f");
    let text = editor.get_text();
    assert_eq!(text, "äö");
}

#[test]
fn deletes_multi_code_unit_emojis_with_single_backspace() {
    let mut editor = editor();
    editor.handle_input("😀");
    editor.handle_input("👍");
    editor.handle_input("\x7f");
    let text = editor.get_text();
    assert_eq!(text, "😀");
}

#[test]
fn inserts_characters_at_the_correct_position_after_cursor_movement_over_umlauts() {
    let mut editor = editor();
    editor.handle_input("ä");
    editor.handle_input("ö");
    editor.handle_input("ü");
    editor.handle_input("\x1b[D");
    editor.handle_input("\x1b[D");
    editor.handle_input("x");
    let text = editor.get_text();
    assert_eq!(text, "äxöü");
}

#[test]
fn moves_cursor_across_multi_code_unit_emojis_with_single_arrow_key() {
    let mut editor = editor();
    editor.handle_input("😀");
    editor.handle_input("👍");
    editor.handle_input("🎉");
    editor.handle_input("\x1b[D");
    editor.handle_input("\x1b[D");
    editor.handle_input("x");
    let text = editor.get_text();
    assert_eq!(text, "😀x👍🎉");
}

#[test]
fn preserves_umlauts_across_line_breaks() {
    let mut editor = editor();
    editor.handle_input("ä");
    editor.handle_input("ö");
    editor.handle_input("ü");
    editor.handle_input("\n");
    editor.handle_input("Ä");
    editor.handle_input("Ö");
    editor.handle_input("Ü");
    let text = editor.get_text();
    assert_eq!(text, "äöü\nÄÖÜ");
}

#[test]
fn replaces_the_entire_document_with_unicode_text_via_settext_paste_simulation() {
    let mut editor = editor();
    editor.set_text("Hällö Wörld! 😀 äöüÄÖÜß");
    let text = editor.get_text();
    assert_eq!(text, "Hällö Wörld! 😀 äöüÄÖÜß");
}

#[test]
fn moves_cursor_to_document_start_on_ctrl_plus_a_and_inserts_at_the_beginning() {
    let mut editor = editor();
    editor.handle_input("a");
    editor.handle_input("b");
    editor.handle_input("\x01");
    editor.handle_input("x");
    let text = editor.get_text();
    assert_eq!(text, "xab");
}

#[test]
fn deletes_words_correctly_with_ctrl_plus_w_and_alt_plus_backspace() {
    let mut editor = editor();
    editor.set_text("foo bar baz");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo bar ");
    editor.set_text("foo bar   ");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo ");
    editor.set_text("foo bar...");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo bar");
    editor.set_text("foo.bar");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo.");
    editor.set_text("foo:bar");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo:");
    editor.set_text("line one\nline two");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "line one\nline ");
    editor.set_text("line one\n");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "line one");
    editor.set_text("foo 😀😀 bar");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo 😀😀 ");
    editor.handle_input("\x17");
    assert_eq!(editor.get_text(), "foo ");
    editor.set_text("foo bar");
    editor.handle_input("\x1b\x7f");
    assert_eq!(editor.get_text(), "foo ");
}

#[test]
fn navigates_words_correctly_with_ctrl_plus_left_right() {
    let mut editor = editor();
    editor.set_text("foo bar... baz");
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 11 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 10 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 14 });
    editor.set_text("   foo bar");
    editor.handle_input("\x01");
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 6 });
    editor.set_text("foo.bar baz");
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x01");
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 4 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
}

#[test]
fn stops_at_fullwidth_chinese_punctuation_issue_hash_4972() {
    let mut editor = editor();
    editor.set_text("你好，世界");
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 2 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 2 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
}

#[test]
fn handles_mixed_cjk_and_ascii_word_movement() {
    let mut editor = editor();
    editor.set_text("hello你好，world世界");
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 13 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.handle_input("\x1b[1;5D");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 5 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 7 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 8 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 13 });
    editor.handle_input("\x1b[1;5C");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 15 });
}

#[test]
fn centers_scroll_indicators_on_wide_borders() {
    let width: i64 = 40;
    let mut editor = Rig::new(40.0, 24.0).editor();
    editor.set_text(
        &(0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    editor.render(width);
    for _ in 0..10 {
        editor.handle_input("\x1b[A");
    }
    let lines = editor.render(width);
    assert_eq!(
        plain(&lines[0]),
        format!("{} ↑ 9 more {}", "─".repeat(15), "─".repeat(15))
    );
    assert_eq!(
        plain(lines.last().unwrap()),
        format!("{} ↓ 4 more {}", "─".repeat(15), "─".repeat(15))
    );
}

#[test]
fn keeps_truncated_scroll_indicators_within_width_and_preserves_their_color_issue_hash_6962() {
    let width: i64 = 10;
    let rig = Rig::new(10.0, 24.0);
    let border_color = |text: &str| format!("\x1b[35m{text}\x1b[39m");
    let mut theme = rig.theme();
    theme.border_color = std::rc::Rc::new(border_color);
    let mut editor = rig.editor_with(theme, Default::default());
    editor.set_text(
        &(0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    editor.render(width);
    for _ in 0..10 {
        editor.handle_input("\x1b[A");
    }
    let lines = editor.render(width);
    let top_border = lines[0].clone();
    let bottom_border = lines.last().unwrap().clone();
    assert!(plain(&top_border).starts_with("─── ↑"));
    assert!(plain(&bottom_border).starts_with("─── ↓"));
    assert_eq!(top_border, border_color(&plain(&top_border)));
    assert_eq!(bottom_border, border_color(&plain(&bottom_border)));
    for line in lines.iter() {
        assert_eq!(
            visible_width(line),
            width as f64,
            "line exceeds width {width}: {line:?}"
        );
    }
}

#[test]
fn wraps_lines_correctly_when_text_contains_wide_emojis() {
    let mut editor = editor();
    let width = 20;
    editor.set_text("Hello ✅ World");
    let lines = editor.render(width);
    for i in 1..lines.len() - 1 {
        assert_eq!(visible_width(&lines[i]), width as f64, "Line {i}");
    }
}

#[test]
fn wraps_long_text_with_emojis_at_correct_positions() {
    let mut editor = editor();
    let width = 10;
    editor.set_text("✅✅✅✅✅✅");
    let lines = editor.render(width);
    for i in 1..lines.len() - 1 {
        assert_eq!(visible_width(&lines[i]), width as f64, "Line {i}");
    }
}

#[test]
fn renders_isolated_thai_and_lao_am_clusters_without_width_drift() {
    for text in ["ำabc", "ຳabc"] {
        let mut editor = editor();
        let width = 8;
        editor.set_text(text);
        for line in editor.render(width).iter() {
            assert_eq!(
                visible_width(line),
                width as f64,
                "line width drift for {text:?}: {line}"
            );
        }
    }
}

#[test]
fn wraps_cjk_characters_correctly_each_is_2_columns_wide() {
    let mut editor = editor();
    let width = 10 + 1;
    editor.set_text("日本語テスト");
    let lines = editor.render(width);
    for i in 1..lines.len() - 1 {
        assert_eq!(visible_width(&lines[i]), width as f64, "Line {i}");
    }
    let content_lines: Vec<String> = lines[1..lines.len() - 1]
        .iter()
        .map(|line| plain(line).trim().to_string())
        .collect();
    assert_eq!(content_lines.len(), 2);
    assert_eq!(content_lines[0], "日本語テス");
    assert_eq!(content_lines[1], "ト");
}

#[test]
fn handles_mixed_ascii_and_wide_characters_in_wrapping() {
    let mut editor = editor();
    let width = 15 + 1;
    editor.set_text("Test ✅ OK 日本");
    let lines = editor.render(width);
    let content_lines = &lines[1..lines.len() - 1];
    assert_eq!(content_lines.len(), 1);
    assert_eq!(visible_width(&content_lines[0]), width as f64);
}

#[test]
fn renders_cursor_correctly_on_wide_characters() {
    let mut editor = editor();
    let width = 20;
    editor.set_text("A✅B");
    let lines = editor.render(width);
    let content_line = &lines[1];
    assert!(
        content_line.contains(FAKE_CURSOR_START),
        "Should have fake cursor"
    );
    assert_eq!(visible_width(content_line), width as f64);
}

#[test]
fn does_not_exceed_terminal_width_with_emoji_at_wrap_boundary() {
    let mut editor = editor();
    let width = 11;
    editor.set_text("0123456789✅");
    let lines = editor.render(width);
    for i in 1..lines.len() - 1 {
        assert!(visible_width(&lines[i]) <= width as f64, "Line {i}");
    }
}

#[test]
fn shows_cursor_at_end_of_line_before_wrap_wraps_on_next_char() {
    let width = 10;
    for padding_x in [0.0, 1.0] {
        let rig = Rig::new(width as f64 + padding_x, 24.0);
        let mut editor = rig.editor_with(
            rig.theme(),
            EditorOptions {
                padding_x: Some(padding_x),
                ..EditorOptions::default()
            },
        );
        for ch in "aaaaaaaaa".chars() {
            editor.handle_input(&ch.to_string());
        }
        let total = width + padding_x as i64;
        let lines = editor.render(total);
        let content_lines = &lines[1..lines.len() - 1];
        assert_eq!(
            content_lines.len(),
            1,
            "Should be 1 content line before wrap"
        );
        assert!(
            content_lines[0].ends_with(&render_fake_cursor(" ")),
            "Cursor should be at end of line"
        );
        editor.handle_input("a");
        let lines = editor.render(total);
        let content_lines = &lines[1..lines.len() - 1];
        assert_eq!(content_lines.len(), 2, "Should wrap to 2 content lines");
    }
}

#[test]
fn wraps_at_word_boundaries_instead_of_mid_word() {
    let mut editor = editor();
    let width = 40;
    editor.set_text("Hello world this is a test of word wrapping functionality");
    let lines = editor.render(width);
    let content_lines: Vec<String> = lines[1..lines.len() - 1]
        .iter()
        .map(|line| plain(line).trim().to_string())
        .collect();
    assert!(!content_lines[0].ends_with('-'));
    for line in &content_lines {
        let last_char = line.trim_end().chars().last();
        assert!(
            last_char.is_none_or(|c| c.is_ascii_alphanumeric() || "_.,!?;:".contains(c)),
            "Line ends unexpectedly with: {last_char:?}"
        );
    }
}

#[test]
fn does_not_start_lines_with_leading_whitespace_after_word_wrap() {
    let mut editor = editor();
    let width = 20;
    editor.set_text("Word1 Word2 Word3 Word4 Word5 Word6");
    let lines = editor.render(width);
    for (i, content) in lines[1..lines.len() - 1].iter().enumerate() {
        let line = plain(content);
        if !line.trim_start().is_empty() {
            let trimmed = line.trim_end();
            let starts_with_space = trimmed.starts_with(char::is_whitespace)
                && trimmed.chars().any(|c| !c.is_whitespace());
            assert!(
                !starts_with_space,
                "Line {i} starts with unexpected whitespace before content"
            );
        }
    }
}

#[test]
fn breaks_long_words_urls_at_character_level() {
    let mut editor = editor();
    let width = 30;
    editor.set_text("Check https://example.com/very/long/path/that/exceeds/width here");
    let lines = editor.render(width);
    for i in 1..lines.len() - 1 {
        assert_eq!(visible_width(&lines[i]), width as f64, "Line {i}");
    }
}

#[test]
fn preserves_multiple_spaces_within_words_on_same_line() {
    let mut editor = editor();
    let width = 50;
    editor.set_text("Word1   Word2    Word3");
    let lines = editor.render(width);
    let content_line = plain(&lines[1]).trim().to_string();
    assert!(
        content_line.contains("Word1   Word2"),
        "Multiple spaces should be preserved"
    );
}

#[test]
fn handles_empty_string() {
    let mut editor = editor();
    let width = 40;
    editor.set_text("");
    let lines = editor.render(width);
    assert_eq!(lines.len(), 3);
}

#[test]
fn handles_single_word_that_fits_exactly() {
    let mut editor = editor();
    let width = 10 + 1;
    editor.set_text("1234567890");
    let lines = editor.render(width);
    assert_eq!(lines.len(), 3);
    let content_line = plain(&lines[1]);
    assert!(
        content_line.contains("1234567890"),
        "Content should contain the word"
    );
}

#[test]
fn wraps_word_to_next_line_when_it_ends_exactly_at_terminal_width() {
    let chunks = word_wrap_line("hello world test", 11, None);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "hello ");
    assert_eq!(chunks[1].text, "world test");
}

#[test]
fn keeps_whitespace_at_terminal_width_boundary_on_same_line() {
    let chunks = word_wrap_line("hello world test", 12, None);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "hello world ");
    assert_eq!(chunks[1].text, "test");
}

#[test]
fn handles_unbreakable_word_filling_width_exactly_followed_by_space() {
    let chunks = word_wrap_line("aaaaaaaaaaaa aaaa", 12, None);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "aaaaaaaaaaaa");
    assert_eq!(chunks[1].text, " aaaa");
}

#[test]
fn wraps_word_to_next_line_when_it_fits_width_but_not_remaining_space() {
    let chunks = word_wrap_line("      aaaaaaaaaaaa", 12, None);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "      ");
    assert_eq!(chunks[1].text, "aaaaaaaaaaaa");
}

#[test]
fn keeps_word_with_multi_space_and_following_word_together_when_they_fit() {
    let chunks = word_wrap_line("Lorem ipsum dolor sit amet,    consectetur", 30, None);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,    consectetur");
}

#[test]
fn keeps_word_with_multi_space_and_following_word_when_they_fill_width_exactly() {
    let chunks = word_wrap_line(
        "Lorem ipsum dolor sit amet,              consectetur",
        30,
        None,
    );
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,              consectetur");
}

#[test]
fn splits_when_word_plus_multi_space_plus_word_exceeds_width() {
    let chunks = word_wrap_line(
        "Lorem ipsum dolor sit amet,               consectetur",
        30,
        None,
    );
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,               ");
    assert_eq!(chunks[2].text, "consectetur");
}

#[test]
fn breaks_long_whitespace_at_line_boundary() {
    let chunks = word_wrap_line(
        "Lorem ipsum dolor sit amet,                         consectetur",
        30,
        None,
    );
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,                         ");
    assert_eq!(chunks[2].text, "consectetur");
}

#[test]
fn breaks_long_whitespace_at_line_boundary_2() {
    let chunks = word_wrap_line(
        "Lorem ipsum dolor sit amet,                          consectetur",
        30,
        None,
    );
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,                         ");
    assert_eq!(chunks[2].text, " consectetur");
}

#[test]
fn breaks_whitespace_spanning_full_lines() {
    let chunks = word_wrap_line(
        "Lorem ipsum dolor sit amet,                                     consectetur",
        30,
        None,
    );
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].text, "Lorem ipsum dolor sit ");
    assert_eq!(chunks[1].text, "amet,                         ");
    assert_eq!(chunks[2].text, "            consectetur");
}

#[test]
fn force_breaks_when_wide_char_after_word_boundary_wrap_still_overflows() {
    let line = format!(" {}你", "a".repeat(186));
    let chunks = word_wrap_line(&line, 187, None);
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 187.0);
    }
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}

#[test]
fn splits_oversized_atomic_segment_across_multiple_chunks() {
    let marker = "[paste #1 +20 lines]";
    let line = format!("A{marker}B");
    let segments = [
        segment("A", 0),
        segment(marker, 1),
        segment("B", 1 + units(marker)),
    ];
    let chunks = word_wrap_line(&line, 10, Some(&segments));
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 10.0, "chunk {:?}", chunk.text);
    }
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}

#[test]
fn splits_oversized_atomic_segment_at_start_of_line() {
    let marker = "[paste #1 +20 lines]";
    let line = format!("{marker}B");
    let segments = [segment(marker, 0), segment("B", units(marker))];
    let chunks = word_wrap_line(&line, 10, Some(&segments));
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 10.0);
    }
    assert!(chunks.last().unwrap().text.contains('B'));
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}

#[test]
fn splits_oversized_atomic_segment_at_end_of_line() {
    let marker = "[paste #1 +20 lines]";
    let line = format!("A{marker}");
    let segments = [segment("A", 0), segment(marker, 1)];
    let chunks = word_wrap_line(&line, 10, Some(&segments));
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 10.0);
    }
    assert_eq!(chunks[0].text, "A");
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}

#[test]
fn splits_consecutive_oversized_atomic_segments() {
    let m1 = "[paste #1 +20 lines]";
    let m2 = "[paste #2 +30 lines]";
    let line = format!("{m1}{m2}");
    let segments = [segment(m1, 0), segment(m2, units(m1))];
    let chunks = word_wrap_line(&line, 10, Some(&segments));
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 10.0, "chunk {:?}", chunk.text);
    }
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}

#[test]
fn wraps_normally_after_oversized_atomic_segment() {
    let marker = "[paste #1 +20 lines]";
    let line = format!("{marker} hello world");
    let mut segments = vec![segment(marker, 0)];
    for (offset, ch) in " hello world".chars().enumerate() {
        segments.push(segment(&ch.to_string(), units(marker) + offset));
    }
    let chunks = word_wrap_line(&line, 10, Some(&segments));
    for chunk in &chunks {
        assert!(visible_width(&chunk.text) <= 10.0, "chunk {:?}", chunk.text);
    }
    assert_eq!(chunks.last().unwrap().text, "world");
    let reconstructed: String = chunks
        .iter()
        .map(|c| slice16(&line, c.start_index, c.end_index))
        .collect();
    assert_eq!(reconstructed, line);
}
