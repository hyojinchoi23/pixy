use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::tui::Component;
use pixy_tui::utils::{strip_terminal_sequences, visible_width};

use crate::components_support::key_context;

const UNDO: &str = "\x1b[45;5u";
const CTRL_A: &str = "\x01";
const CTRL_E: &str = "\x05";
const CTRL_K: &str = "\x0b";
const CTRL_U: &str = "\x15";
const CTRL_W: &str = "\x17";
const CTRL_Y: &str = "\x19";
const ALT_Y: &str = "\x1by";
const ALT_D: &str = "\x1bd";
const RIGHT: &str = "\x1b[C";

fn input() -> Input {
    Input::new(key_context(), InputOptions::default())
}

fn type_text(input: &mut Input, text: &str) {
    for ch in text.chars() {
        input.handle_input(&ch.to_string());
    }
}

fn repeat(input: &mut Input, data: &str, count: usize) {
    for _ in 0..count {
        input.handle_input(data);
    }
}

fn kill_entry(input: &mut Input, value: &str) {
    input.set_value(value);
    input.handle_input(CTRL_E);
    input.handle_input(CTRL_W);
}

#[test]
fn submits_value_including_backslash_on_enter() {
    let mut input = input();
    let submitted = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&submitted);
    input.on_submit = Some(Box::new(move |value| {
        *sink.borrow_mut() = Some(value.to_string());
    }));

    type_text(&mut input, "hello\\");
    input.handle_input("\r");

    assert_eq!(submitted.borrow().as_deref(), Some("hello\\"));
}

#[test]
fn inserts_backslash_as_regular_character() {
    let mut input = input();
    input.handle_input("\\");
    input.handle_input("x");
    assert_eq!(input.get_value(), "\\x");
}

#[test]
fn set_value_puts_the_cursor_after_the_value_so_typing_and_backspace_continue_it() {
    let mut input = input();
    input.set_value("son");

    type_text(&mut input, "net");
    assert_eq!(input.get_value(), "sonnet");

    input.handle_input("\x7f");
    assert_eq!(input.get_value(), "sonne");
}

#[test]
fn set_value_is_one_undo_step_and_typing_after_it_starts_a_new_one() {
    let mut input = input();
    type_text(&mut input, "foo bar");

    input.set_value("");
    input.handle_input("x");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "foo bar");
}

#[test]
fn set_value_ends_a_kill_so_the_next_kill_is_a_new_kill_ring_entry() {
    let mut input = input();
    input.set_value("one two");
    input.handle_input(CTRL_W);

    input.set_value("first");
    input.handle_input(CTRL_W);
    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "first");
}

#[test]
fn set_value_ends_a_yank_so_yank_pop_after_it_does_nothing() {
    let mut input = input();
    input.set_value("one two");
    input.handle_input(CTRL_W);
    input.handle_input(CTRL_A);
    input.handle_input(CTRL_K);
    input.handle_input(CTRL_Y);

    input.set_value("abcdef");
    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "abcdef");
}

#[test]
fn set_value_puts_the_cursor_after_a_shorter_value_that_replaces_a_longer_one() {
    let mut input = input();
    input.set_value("hello world");
    input.handle_input(CTRL_A);
    input.handle_input(RIGHT);

    input.set_value("abc");
    input.handle_input("d");
    assert_eq!(input.get_value(), "abcd");
}

#[test]
fn render_supports_a_custom_prompt_and_styled_placeholder() {
    let mut input = Input::new(
        key_context(),
        InputOptions {
            prompt: Some(String::new()),
            placeholder: Some("Find transcript".to_string()),
            placeholder_style: Some(Rc::new(|text| format!("\x1b[2m{text}\x1b[22m"))),
        },
    );
    input.focused = true;

    let empty = input.render(20)[0].clone();
    assert!(empty.contains("\x1b[2m"));
    assert_eq!(
        strip_terminal_sequences(&empty).trim_end(),
        "Find transcript"
    );

    input.handle_input("n");
    let populated = input.render(20)[0].clone();
    assert_eq!(strip_terminal_sequences(&populated).trim_end(), "n");
}

#[test]
fn render_does_not_overflow_with_wide_cjk_and_fullwidth_text() {
    let width = 93;
    let cases = [
        "가나다라마바사아자차카타파하 한글 텍스트가 터미널 너비를 초과하면 크래시가 발생합니다 이것은 재현용 테스트입니다",
        "これはテスト文章です。日本語のテキストが正しく表示されるかどうかを確認するためのサンプルテキストです。あいうえお",
        "这是一段测试文本，用于验证中文字符在终端中的显示宽度是否被正确计算，如果不正确就会导致用户界面崩溃的问题",
        "ＡＢＣＤＥＦＧＨＩＪＫＬＭＮＯＰＱＲＳＴＵＶＷＸＹＺ０１２３４５６７８９ａｂｃｄｅｆｇｈｉｊｋｌｍ",
    ];
    for text in cases {
        for label in ["start", "middle", "end"] {
            let mut input = input();
            input.set_value(text);
            input.focused = true;
            match label {
                "start" => input.handle_input(CTRL_A),
                "middle" => {
                    input.handle_input(CTRL_A);
                    repeat(&mut input, RIGHT, 10);
                }
                _ => input.handle_input(CTRL_E),
            }

            let lines = input.render(width);
            assert!(
                visible_width(&lines[0]) <= width as f64,
                "rendered line overflowed for {text} at {label}"
            );
        }
    }
}

#[test]
fn render_keeps_the_cursor_visible_when_horizontally_scrolling_wide_text() {
    let mut input = input();
    let width = 20;
    input.set_value("가나다라마바사아자차카타파하");
    input.focused = true;
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 5);

    let lines = input.render(width);
    assert!(visible_width(&lines[0]) <= width as f64);
}

#[test]
fn kill_ring_ctrl_w_saves_deleted_text_to_kill_ring_and_ctrl_y_yanks_it() {
    let mut input = input();
    input.set_value("foo bar baz");
    input.handle_input(CTRL_E);

    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "foo bar ");

    input.handle_input(CTRL_A);
    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "bazfoo bar ");
}

#[test]
fn kill_ring_ctrl_w_preserves_ascii_punctuation_boundaries() {
    let mut input = input();

    input.set_value("foo.bar");
    input.handle_input(CTRL_E);
    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "foo.");

    input.set_value("foo:bar");
    input.handle_input(CTRL_E);
    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "foo:");
}

#[test]
fn kill_ring_ctrl_w_handles_unicode_word_boundaries() {
    let mut input = input();
    input.set_value("你好世界。你好，世界");
    input.handle_input(CTRL_E);
    for expected in [
        "你好世界。你好，",
        "你好世界。你好",
        "你好世界。",
        "你好世界",
        "你好",
        "",
    ] {
        input.handle_input(CTRL_W);
        assert_eq!(input.get_value(), expected);
    }
}

#[test]
fn kill_ring_ctrl_u_saves_deleted_text_to_kill_ring() {
    let mut input = input();
    input.set_value("hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_U);
    assert_eq!(input.get_value(), "world");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn kill_ring_ctrl_k_saves_deleted_text_to_kill_ring() {
    let mut input = input();
    input.set_value("hello world");
    input.handle_input(CTRL_A);
    input.handle_input(CTRL_K);
    assert_eq!(input.get_value(), "");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn kill_ring_ctrl_y_does_nothing_when_kill_ring_is_empty() {
    let mut input = input();
    input.set_value("test");
    input.handle_input(CTRL_E);
    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "test");
}

#[test]
fn kill_ring_alt_y_cycles_through_kill_ring_after_ctrl_y() {
    let mut input = input();
    kill_entry(&mut input, "first");
    kill_entry(&mut input, "second");
    kill_entry(&mut input, "third");
    assert_eq!(input.get_value(), "");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "third");
    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "second");
    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "first");
    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "third");
}

#[test]
fn kill_ring_alt_y_does_nothing_if_not_preceded_by_yank() {
    let mut input = input();
    kill_entry(&mut input, "test");
    input.set_value("other");
    input.handle_input(CTRL_E);

    input.handle_input("x");
    assert_eq!(input.get_value(), "otherx");

    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "otherx");
}

#[test]
fn kill_ring_alt_y_does_nothing_if_kill_ring_has_one_entry() {
    let mut input = input();
    kill_entry(&mut input, "only");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "only");

    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "only");
}

#[test]
fn kill_ring_consecutive_ctrl_w_accumulates_into_one_kill_ring_entry() {
    let mut input = input();
    input.set_value("one two three");
    input.handle_input(CTRL_E);
    repeat(&mut input, CTRL_W, 3);
    assert_eq!(input.get_value(), "");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "one two three");
}

#[test]
fn kill_ring_non_delete_actions_break_kill_accumulation() {
    let mut input = input();
    input.set_value("foo bar baz");
    input.handle_input(CTRL_E);
    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "foo bar ");

    input.handle_input("x");
    assert_eq!(input.get_value(), "foo bar x");

    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "foo bar ");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "foo bar x");

    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "foo bar baz");
}

#[test]
fn kill_ring_non_yank_actions_break_alt_y_chain() {
    let mut input = input();
    kill_entry(&mut input, "first");
    kill_entry(&mut input, "second");
    input.set_value("");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "second");

    input.handle_input("x");
    assert_eq!(input.get_value(), "secondx");

    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "secondx");
}

#[test]
fn kill_ring_rotation_persists_after_cycling() {
    let mut input = input();
    kill_entry(&mut input, "first");
    kill_entry(&mut input, "second");
    kill_entry(&mut input, "third");
    input.set_value("");

    input.handle_input(CTRL_Y);
    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "second");

    input.handle_input("x");
    input.set_value("");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "second");
}

#[test]
fn kill_ring_backward_deletions_prepend_forward_deletions_append_during_accumulation() {
    let mut input = input();
    input.set_value("prefix|suffix");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_K);
    assert_eq!(input.get_value(), "prefix");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "prefix|suffix");
}

#[test]
fn kill_ring_alt_d_deletes_word_forward_and_saves_to_kill_ring() {
    let mut input = input();
    input.set_value("hello world test");
    input.handle_input(CTRL_A);

    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), " world test");

    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), " test");

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello world test");
}

#[test]
fn kill_ring_alt_d_preserves_ascii_punctuation_boundaries() {
    let mut input = input();
    input.set_value("foo.bar baz");
    input.handle_input(CTRL_A);
    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), ".bar baz");
    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), "bar baz");
    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), " baz");
}

#[test]
fn kill_ring_alt_d_handles_unicode_word_boundaries() {
    let mut input = input();
    input.set_value("你好世界。你好，世界");
    input.handle_input(CTRL_A);
    for expected in [
        "世界。你好，世界",
        "。你好，世界",
        "你好，世界",
        "，世界",
        "世界",
        "",
    ] {
        input.handle_input(ALT_D);
        assert_eq!(input.get_value(), expected);
    }
}

#[test]
fn kill_ring_handles_yank_in_middle_of_text() {
    let mut input = input();
    kill_entry(&mut input, "word");
    input.set_value("hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello wordworld");
}

#[test]
fn kill_ring_handles_yank_pop_in_middle_of_text() {
    let mut input = input();
    kill_entry(&mut input, "FIRST");
    kill_entry(&mut input, "SECOND");

    input.set_value("hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello SECONDworld");

    input.handle_input(ALT_Y);
    assert_eq!(input.get_value(), "hello FIRSTworld");
}

#[test]
fn undo_does_nothing_when_undo_stack_is_empty() {
    let mut input = input();
    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
}

#[test]
fn undo_coalesces_consecutive_word_characters_into_one_undo_unit() {
    let mut input = input();
    type_text(&mut input, "hello world");
    assert_eq!(input.get_value(), "hello world");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
}

#[test]
fn undo_undoes_spaces_one_at_a_time() {
    let mut input = input();
    type_text(&mut input, "hello  ");
    assert_eq!(input.get_value(), "hello  ");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello ");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
}

#[test]
fn undo_undoes_backspace() {
    let mut input = input();
    type_text(&mut input, "hello");
    input.handle_input("\x7f");
    assert_eq!(input.get_value(), "hell");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello");
}

#[test]
fn undo_undoes_forward_delete() {
    let mut input = input();
    type_text(&mut input, "hello");
    input.handle_input(CTRL_A);
    input.handle_input(RIGHT);
    input.handle_input("\x1b[3~");
    assert_eq!(input.get_value(), "hllo");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello");
}

#[test]
fn undo_undoes_ctrl_w_delete_word_backward() {
    let mut input = input();
    type_text(&mut input, "hello world");
    assert_eq!(input.get_value(), "hello world");

    input.handle_input(CTRL_W);
    assert_eq!(input.get_value(), "hello ");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn undo_undoes_ctrl_k_delete_to_line_end() {
    let mut input = input();
    type_text(&mut input, "hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_K);
    assert_eq!(input.get_value(), "hello ");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn undo_undoes_ctrl_u_delete_to_line_start() {
    let mut input = input();
    type_text(&mut input, "hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 6);

    input.handle_input(CTRL_U);
    assert_eq!(input.get_value(), "world");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn undo_undoes_yank() {
    let mut input = input();
    type_text(&mut input, "hello ");
    input.handle_input(CTRL_W);
    input.handle_input(CTRL_Y);
    assert_eq!(input.get_value(), "hello ");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
}

#[test]
fn undo_undoes_paste_atomically() {
    let mut input = input();
    input.set_value("hello world");
    input.handle_input(CTRL_A);
    repeat(&mut input, RIGHT, 5);

    input.handle_input("\x1b[200~beep boop\x1b[201~");
    assert_eq!(input.get_value(), "hellobeep boop world");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn undo_undoes_alt_d_delete_word_forward() {
    let mut input = input();
    input.set_value("hello world");
    input.handle_input(CTRL_A);

    input.handle_input(ALT_D);
    assert_eq!(input.get_value(), " world");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "hello world");
}

#[test]
fn undo_cursor_movement_starts_new_undo_unit() {
    let mut input = input();
    type_text(&mut input, "abc");
    input.handle_input(CTRL_A);
    input.handle_input(CTRL_E);
    type_text(&mut input, "de");
    assert_eq!(input.get_value(), "abcde");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "abc");

    input.handle_input(UNDO);
    assert_eq!(input.get_value(), "");
}

#[test]
fn accepts_shifted_xterm_modify_other_keys_and_kitty_csi_u_printable_input() {
    let mut input = input();
    input.handle_input("\x1b[27;2;69~");
    input.handle_input("\x1b[27;2;34~");
    input.handle_input("\x1b[27;2;58~");
    input.handle_input("\x1b[97:65;2u");
    input.handle_input("\x1b[98u");
    input.handle_input("\x1b[27;5;69~");

    assert_eq!(input.get_value(), "E\":Ab");
}

#[test]
fn deletes_with_shift_backspace_and_shift_delete_like_the_editor() {
    let mut input = input();
    input.set_value("abcdef");

    input.handle_input("\x1b[27;2;127~");
    input.handle_input("\x1b[127;2u");
    assert_eq!(input.get_value(), "abcd");

    input.handle_input("\x1b[H");
    input.handle_input("\x1b[3;2~");
    assert_eq!(input.get_value(), "bcd");
}
