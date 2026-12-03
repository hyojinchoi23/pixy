use pixy_tui::{
    fuzzy::fuzzy_filter,
    keys::{KeyEventType, Keyboard, TerminalEnvironment},
    utils,
};

#[test]
fn filters_all_query_tokens_by_match_quality() {
    let paths = vec!["src/abc-plain-p", "src/app", "test/app", "src/other"];
    assert_eq!(
        fuzzy_filter(paths, "app/src", |path| path),
        ["src/app", "src/abc-plain-p"]
    );
}

#[test]
fn keyboard_protocol_and_last_event_are_local_to_the_caller() {
    let mut kitty = Keyboard::default();
    let mut legacy = Keyboard::default();
    let env = TerminalEnvironment::default();

    kitty.set_kitty_protocol_active(true);
    assert_eq!(kitty.parse_key("\x1b[97;1:2u", env).as_deref(), Some("a"));
    assert_eq!(kitty.last_event_type(), KeyEventType::Repeat);
    assert_eq!(legacy.last_event_type(), KeyEventType::Press);
    assert_eq!(
        kitty.parse_key("\x1b\r", env).as_deref(),
        Some("shift+enter")
    );
    assert_eq!(
        legacy.parse_key("\x1b\r", env).as_deref(),
        Some("alt+enter")
    );
}

#[test]
fn raw_backspace_uses_the_callers_windows_terminal_context() {
    let mut keyboard = Keyboard::default();
    let windows = TerminalEnvironment {
        wt_session: Some("session"),
        ..TerminalEnvironment::default()
    };
    let remote = TerminalEnvironment {
        ssh_tty: Some("/dev/pts/1"),
        ..windows
    };
    assert!(keyboard.matches_key("\x08", "ctrl+backspace", windows));
    assert!(!keyboard.matches_key("\x08", "backspace", windows));
    assert!(keyboard.matches_key("\x08", "backspace", remote));
}

#[test]
fn kitty_symbol_can_match_its_logical_and_physical_keys() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    let data = "\x1b[61:43;6u";
    assert!(keyboard.matches_key(data, "ctrl++", env));
    assert!(keyboard.matches_key(data, "shift+ctrl+=", env));
    assert_eq!(keyboard.parse_key(data, env).as_deref(), Some("ctrl++"));
}

#[test]
fn background_formatter_receives_a_line_padded_in_terminal_cells() -> Result<(), String> {
    let line = utils::apply_background_to_line("日本語", 8.0, |text| format!("<{text}>"))?;
    assert_eq!(line, "<日本語  >");
    Ok(())
}

#[test]
fn word_boundaries_are_reported_in_utf16_units() {
    let segments: Vec<_> = utils::word_segments("😀 alpha 3.5")
        .map(|word| (word.index, word.segment, word.is_word_like))
        .collect();
    assert_eq!(
        segments,
        [
            (0, "😀", false),
            (2, " ", false),
            (3, "alpha", true),
            (8, " ", false),
            (9, "3.5", true)
        ]
    );
}

#[test]
fn autocomplete_boundary_pattern_can_be_composed() -> Result<(), regress::Error> {
    let boundary =
        regress::Regex::with_flags(&format!("{}$", utils::AUTOCOMPLETE_BOUNDARY_PATTERN), "u")?;
    assert!(boundary.find("dir，").is_some());
    assert!(boundary.find("dir東").is_none());
    Ok(())
}
