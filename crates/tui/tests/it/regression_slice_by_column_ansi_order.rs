use pixy_tui::utils::slice_by_column;

#[test]
fn keeps_a_reset_at_the_slice_start_after_earlier_style_codes() {
    let line = "\x1b[32mfoo\x1b[39m bar";
    assert_eq!(
        slice_by_column(line, 3.0, 4.0, true),
        "\x1b[32m\x1b[39m bar"
    );
}

#[test]
fn does_not_leak_color_into_text_after_a_highlighted_token() {
    let line = "Another \x1b[35malpha\x1b[39m line with \x1b[35mbeta\x1b[39m later.";
    let after = slice_by_column(line, 13.0, 100.0, true);
    assert_eq!(
        after,
        "\x1b[35m\x1b[39m line with \x1b[35mbeta\x1b[39m later."
    );
}
