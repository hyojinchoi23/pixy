use pixy_tui::utils::{visible_width, wrap_text_with_ansi};

fn wrap(text: &str, width: f64) -> Vec<String> {
    wrap_text_with_ansi(text, width)
}

const UNDERLINE_ON: &str = "\x1b[4m";
const UNDERLINE_OFF: &str = "\x1b[24m";
const RESET: &str = "\x1b[0m";

#[test]
fn should_not_apply_underline_style_before_the_styled_text() {
    let url = "https://example.com/very/long/path/that/will/wrap";
    let text = format!("read this thread {UNDERLINE_ON}{url}{UNDERLINE_OFF}");
    let wrapped = wrap(&text, 40.0);
    assert_eq!(wrapped[0], "read this thread");
    assert!(wrapped[1].starts_with(UNDERLINE_ON));
    assert!(wrapped[1].contains("https://"));
}

#[test]
fn should_not_have_whitespace_before_underline_reset_code() {
    let text = format!("{UNDERLINE_ON}underlined text here {UNDERLINE_OFF}more");
    let wrapped = wrap(&text, 18.0);
    assert!(!wrapped[0].contains(&format!(" {UNDERLINE_OFF}")));
}

#[test]
fn should_not_bleed_underline_to_padding_each_line_should_end_with_reset_for_underline_only() {
    let url = "https://example.com/very/long/path/that/will/definitely/wrap";
    let text = format!("prefix {UNDERLINE_ON}{url}{UNDERLINE_OFF} suffix");
    let wrapped = wrap(&text, 30.0);
    for line in &wrapped[1..wrapped.len() - 1] {
        if line.contains(UNDERLINE_ON) {
            assert!(line.ends_with(UNDERLINE_OFF));
            assert!(!line.ends_with(RESET));
        }
    }
}

#[test]
fn keeps_the_closing_code_on_the_wrapped_line_and_drops_the_following_space() {
    assert_eq!(
        wrap("aaaa \x1b[1mbold\x1b[22m next word", 9.0),
        vec!["aaaa \x1b[1mbold\x1b[22m", "next word"]
    );
}

#[test]
fn does_not_re_open_a_style_closed_by_the_dropped_space() {
    assert_eq!(
        wrap("aaaa \x1b[31mred\x1b[39m  next", 8.0),
        vec!["aaaa \x1b[31mred\x1b[39m", "next"]
    );
}

#[test]
fn does_not_exceed_width_for_styled_whitespace_wider_than_the_line() {
    let spaces = " ".repeat(20);
    for text in [
        format!("\x1b[41m{spaces}\x1b[0m"),
        format!("ab\x1b[41m{spaces}\x1b[49mcd"),
        format!("\x1b[33m{spaces}x\x1b[39m"),
    ] {
        for line in wrap(&text, 10.0) {
            assert!(visible_width(&line) <= 10.0, "{line:?}");
        }
    }
}

#[test]
fn trims_trailing_spaces_before_the_line_end_reset_when_a_long_word_follows() {
    assert_eq!(
        wrap("aaa\x1b[9m    abcdefghij\x1b[29m", 9.0),
        vec![
            "aaa\x1b[9m\x1b[29m",
            "\x1b[9mabcdefghi\x1b[29m",
            "\x1b[9mj\x1b[29m"
        ]
    );
}

#[test]
fn resets_strikethrough_at_line_end_and_restores_it_on_the_next_line() {
    assert_eq!(
        wrap("aaaa \x1b[9mstrike me\x1b[29m next", 12.0),
        vec!["aaaa \x1b[9mstrike\x1b[29m", "\x1b[9mme\x1b[29m next"]
    );
}

#[test]
fn preserves_background_when_resetting_strikethrough_at_line_end() {
    assert_eq!(
        wrap("\x1b[41;9mstrike me\x1b[0m", 6.0),
        vec!["\x1b[41;9mstrike\x1b[29m", "\x1b[9;41mme\x1b[0m"]
    );
}

#[test]
fn should_preserve_background_color_across_wrapped_lines_without_full_reset() {
    let bg_blue = "\x1b[44m";
    let text = format!("{bg_blue}hello world this is blue background text{RESET}");
    let wrapped = wrap(&text, 15.0);
    for line in &wrapped {
        assert!(line.contains(bg_blue));
    }
    for line in &wrapped[..wrapped.len() - 1] {
        assert!(!line.ends_with(RESET));
    }
}

#[test]
fn should_reset_underline_but_preserve_background_when_wrapping_underlined_text_inside_background()
{
    let text = format!(
        "\x1b[41mprefix {UNDERLINE_ON}UNDERLINED_CONTENT_THAT_WRAPS{UNDERLINE_OFF} suffix{RESET}"
    );
    let wrapped = wrap(&text, 20.0);
    for line in &wrapped {
        assert!(line.contains("[41m") || line.contains(";41m") || line.contains("[41;"));
    }
    for line in &wrapped[..wrapped.len() - 1] {
        if (line.contains("[4m") || line.contains("[4;") || line.contains(";4m"))
            && !line.contains(UNDERLINE_OFF)
        {
            assert!(line.ends_with(UNDERLINE_OFF));
            assert!(!line.ends_with(RESET));
        }
    }
}

#[test]
fn should_handle_lf_crlf_and_cr_line_endings() {
    assert_eq!(
        wrap("first\nsecond\r\nthird\rfourth", 80.0),
        vec!["first", "second", "third", "fourth"]
    );
}

#[test]
fn should_preserve_ansi_state_across_crlf_and_cr_line_endings() {
    let red = "\x1b[31m";
    assert_eq!(
        wrap(&format!("{red}first\r\nsecond\rthird{RESET}"), 80.0),
        vec![
            format!("{red}first"),
            format!("{red}second"),
            format!("{red}third{RESET}")
        ]
    );
}

#[test]
fn should_wrap_plain_text_correctly() {
    let wrapped = wrap("hello world this is a test", 10.0);
    assert!(wrapped.len() > 1);
    for line in &wrapped {
        assert!(visible_width(line) <= 10.0);
    }
}

#[test]
fn should_break_cjk_runs_at_grapheme_boundaries_after_latin_text() {
    let text = "This is an example 中文汉字测试段落内容中文汉字测试段落内容.";
    let wrapped = wrap(text, 40.0);
    assert_eq!(
        wrapped,
        vec![
            "This is an example 中文汉字测试段落内容",
            "中文汉字测试段落内容."
        ]
    );
    for line in &wrapped {
        assert!(visible_width(line) <= 40.0);
    }
}

#[test]
fn should_preserve_color_codes_when_wrapping_cjk_runs() {
    let red = "\x1b[31m";
    let text = format!("{red}This is an example 中文汉字测试段落内容中文汉字测试段落内容.{RESET}");
    let wrapped = wrap(&text, 40.0);
    assert_eq!(wrapped.len(), 2);
    assert_eq!(
        wrapped[0],
        format!("{red}This is an example 中文汉字测试段落内容")
    );
    assert_eq!(wrapped[1], format!("{red}中文汉字测试段落内容.{RESET}"));
    for line in &wrapped {
        assert!(visible_width(line) <= 40.0);
    }
}

#[test]
fn should_ignore_osc_133_semantic_markers_in_visible_width() {
    assert_eq!(visible_width("\x1b]133;A\x07hello\x1b]133;B\x07"), 5.0);
}

#[test]
fn should_ignore_osc_sequences_terminated_with_st_in_visible_width() {
    assert_eq!(visible_width("\x1b]133;A\x1b\\hello\x1b]133;B\x1b\\"), 5.0);
}

#[test]
fn should_treat_isolated_regional_indicators_as_width_2() {
    assert_eq!(visible_width("🇨"), 2.0);
    assert_eq!(visible_width("🇨🇳"), 2.0);
}

#[test]
fn should_truncate_trailing_whitespace_that_exceeds_width() {
    let wrapped = wrap("  ", 1.0);
    assert!(visible_width(&wrapped[0]) <= 1.0);
}

#[test]
fn should_preserve_color_codes_across_wraps() {
    let red = "\x1b[31m";
    let wrapped = wrap(&format!("{red}hello world this is red{RESET}"), 10.0);
    for line in &wrapped[1..] {
        assert!(line.starts_with(red));
    }
    for line in &wrapped[..wrapped.len() - 1] {
        assert!(!line.ends_with(RESET));
    }
}

fn strip_osc8_and_sgr(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(index) = rest.find('\x1b') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        if let Some(body) = tail.strip_prefix("\x1b]8;;") {
            let end = body.find("\x1b\\").map_or(body.len(), |end| end + 2);
            rest = &body[end..];
        } else if let Some(body) = tail.strip_prefix("\x1b[") {
            let end = body.find('m').map_or(body.len(), |end| end + 1);
            rest = &body[end..];
        } else {
            out.push('\x1b');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn re_emits_osc_8_open_at_the_start_of_continuation_lines() {
    let url = "https://example.com";
    let input = format!("\x1b]8;;{url}\x1b\\0123456789\x1b]8;;\x1b\\");
    let open = format!("\x1b]8;;{url}\x1b\\");
    for line in wrap(&input, 6.0) {
        if !strip_osc8_and_sgr(&line).trim().is_empty() {
            assert!(line.starts_with(&open) || line.contains(&open), "{line:?}");
        }
    }
}

#[test]
fn closes_osc_8_before_each_line_break() {
    let url = "https://example.com";
    let input = format!("\x1b]8;;{url}\x1b\\0123456789\x1b]8;;\x1b\\");
    let open = format!("\x1b]8;;{url}\x1b\\");
    let lines = wrap(&input, 6.0);
    for line in &lines[..lines.len() - 1] {
        if line.contains(&open) {
            assert!(line.ends_with("\x1b]8;;\x1b\\"), "{line:?}");
        }
    }
}

#[test]
fn preserves_bel_terminators_when_wrapping_oauth_style_hyperlinks() {
    let url = format!("https://example.com/oauth/{}", "a".repeat(32));
    let input = format!("\x1b]8;;{url}\x07{url}\x1b]8;;\x07");
    let lines = wrap(&input, 20.0);
    assert!(lines.len() > 1);
    for line in &lines {
        assert!(line.contains(&format!("\x1b]8;;{url}\x07")), "{line:?}");
        assert!(!line.contains(&format!("\x1b]8;;{url}\x1b\\")), "{line:?}");
    }
    for line in &lines[..lines.len() - 1] {
        assert!(line.ends_with("\x1b]8;;\x07"), "{line:?}");
    }
}

#[test]
fn does_not_emit_osc_8_sequences_on_lines_that_are_outside_the_hyperlink() {
    let url = "https://example.com";
    let input = format!("before \x1b]8;;{url}\x1b\\link\x1b]8;;\x1b\\ after");
    let lines = wrap(&input, 80.0);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].matches(&format!("\x1b]8;;{url}\x1b\\")).count(), 1);
    assert_eq!(lines[0].matches("\x1b]8;;\x1b\\").count(), 1);
}
