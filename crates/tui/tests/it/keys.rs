use pixy_tui::keys::{
    Key, Keyboard, TerminalEnvironment, decode_kitty_printable, decode_printable_key,
    is_key_release, is_key_repeat,
};

#[test]
fn should_match_ctrl_c_when_pressing_ctrl_s_cyrillic_with_base_layout_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_c = "\x1b[1089::99;5u";
    assert!(keyboard.matches_key(cyrillic_ctrl_c, "ctrl+c", env));
}

#[test]
fn should_match_ctrl_d_when_pressing_ctrl_v_cyrillic_with_base_layout_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_d = "\x1b[1074::100;5u";
    assert!(keyboard.matches_key(cyrillic_ctrl_d, "ctrl+d", env));
}

#[test]
fn should_match_ctrl_z_when_pressing_ctrl_ya_cyrillic_with_base_layout_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_z = "\x1b[1103::122;5u";
    assert!(keyboard.matches_key(cyrillic_ctrl_z, "ctrl+z", env));
}

#[test]
fn should_match_ctrl_shift_p_with_base_layout_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_shift_p = "\x1b[1079::112;6u";
    assert!(keyboard.matches_key(cyrillic_ctrl_shift_p, "ctrl+shift+p", env));
}

#[test]
fn should_still_match_direct_codepoint_when_no_base_layout_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let latin_ctrl_c = "\x1b[99;5u";
    assert!(keyboard.matches_key(latin_ctrl_c, "ctrl+c", env));
}

#[test]
fn should_match_super_modified_kitty_bindings_including_combined_modifiers() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\x1b[107;9u", "super+k", env));
    assert!(keyboard.matches_key("\x1b[13;9u", "super+enter", env));
    assert!(keyboard.matches_key(
        "\x1b[107;13u",
        &Key::with_modifiers("k", &["ctrl", "super"]),
        env
    ));
    assert!(keyboard.matches_key("\x1b[107;13u", "ctrl+super+k", env));
    assert!(keyboard.matches_key("\x1b[107;14u", "ctrl+shift+super+k", env));
    assert!(!keyboard.matches_key("\x1b[107;13u", "super+k", env));
    assert_eq!(
        keyboard.parse_key("\x1b[107;9u", env).as_deref(),
        Some("super+k")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[13;9u", env).as_deref(),
        Some("super+enter")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[107;13u", env).as_deref(),
        Some("ctrl+super+k")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[107;14u", env).as_deref(),
        Some("shift+ctrl+super+k")
    );
}

#[test]
fn should_match_digit_bindings_via_kitty_csi_u() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\x1b[49u", "1", env));
    assert!(keyboard.matches_key("\x1b[49;5u", "ctrl+1", env));
    assert!(!keyboard.matches_key("\x1b[49;5u", "ctrl+2", env));
    assert_eq!(keyboard.parse_key("\x1b[49u", env).as_deref(), Some("1"));
    assert_eq!(
        keyboard.parse_key("\x1b[49;5u", env).as_deref(),
        Some("ctrl+1")
    );
}

#[test]
fn should_normalize_kitty_keypad_functional_keys_to_logical_digits_symbols_and_navigation() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\x1b[57400u", "1", env));
    assert!(keyboard.matches_key("\x1b[57410u", "/", env));
    assert!(keyboard.matches_key("\x1b[57417u", "left", env));
    assert!(keyboard.matches_key("\x1b[57426u", "delete", env));
    assert_eq!(keyboard.parse_key("\x1b[57399u", env).as_deref(), Some("0"));
    assert_eq!(keyboard.parse_key("\x1b[57409u", env).as_deref(), Some("."));
    assert_eq!(keyboard.parse_key("\x1b[57413u", env).as_deref(), Some("+"));
    assert_eq!(keyboard.parse_key("\x1b[57416u", env).as_deref(), Some(","));
    assert_eq!(
        keyboard.parse_key("\x1b[57417u", env).as_deref(),
        Some("left")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57418u", env).as_deref(),
        Some("right")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57419u", env).as_deref(),
        Some("up")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57420u", env).as_deref(),
        Some("down")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57421u", env).as_deref(),
        Some("pageUp")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57422u", env).as_deref(),
        Some("pageDown")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57423u", env).as_deref(),
        Some("home")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57424u", env).as_deref(),
        Some("end")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57425u", env).as_deref(),
        Some("insert")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[57426u", env).as_deref(),
        Some("delete")
    );
}

#[test]
fn should_match_shifted_symbols_by_their_produced_character() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\x1b[61:43;2u", "+", env));
    assert!(keyboard.matches_key("\x1b[61:43;2u", "shift+=", env));
    assert_eq!(
        keyboard.parse_key("\x1b[61:43;2u", env).as_deref(),
        Some("+")
    );
    assert!(keyboard.matches_key("\x1b[61:43;6u", "ctrl++", env));
    assert_eq!(
        keyboard.parse_key("\x1b[61:43;6u", env).as_deref(),
        Some("ctrl++")
    );
}

#[test]
fn should_handle_shifted_key_in_format() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let shifted_key = "\x1b[99:67:99;2u";
    assert!(keyboard.matches_key(shifted_key, "shift+c", env));
}

#[test]
fn should_handle_event_type_in_format() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let release_event = "\x1b[1089::99;5:3u";
    assert!(keyboard.matches_key(release_event, "ctrl+c", env));
}

#[test]
fn should_handle_full_format_with_shifted_key_base_key_and_event_type() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let full_format = "\x1b[1089:1057:99;6:2u";
    assert!(keyboard.matches_key(full_format, "ctrl+shift+c", env));
}

#[test]
fn should_prefer_codepoint_for_latin_letters_even_when_base_layout_differs() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let dvorak_ctrl_k = "\x1b[107::118;5u";
    assert!(keyboard.matches_key(dvorak_ctrl_k, "ctrl+k", env));
    assert!(!keyboard.matches_key(dvorak_ctrl_k, "ctrl+v", env));
}

#[test]
fn should_prefer_codepoint_for_symbol_keys_even_when_base_layout_differs() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let dvorak_ctrl_slash = "\x1b[47::91;5u";
    assert!(keyboard.matches_key(dvorak_ctrl_slash, "ctrl+/", env));
    assert!(!keyboard.matches_key(dvorak_ctrl_slash, "ctrl+[", env));
}

#[test]
fn should_not_match_wrong_key_even_with_base_layout() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_c = "\x1b[1089::99;5u";
    assert!(!keyboard.matches_key(cyrillic_ctrl_c, "ctrl+d", env));
}

#[test]
fn should_not_match_wrong_modifiers_even_with_base_layout() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_c = "\x1b[1089::99;5u";
    assert!(!keyboard.matches_key(cyrillic_ctrl_c, "ctrl+shift+c", env));
}

#[test]
fn should_match_xterm_modify_other_keys_ctrl_c() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;99~", "ctrl+c", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;99~", env).as_deref(),
        Some("ctrl+c")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_ctrl_d() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;100~", "ctrl+d", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;100~", env).as_deref(),
        Some("ctrl+d")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_ctrl_z() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;122~", "ctrl+z", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;122~", env).as_deref(),
        Some("ctrl+z")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_enter_variants() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;13~", "ctrl+enter", env));
    assert!(keyboard.matches_key("\x1b[27;2;13~", "shift+enter", env));
    assert!(keyboard.matches_key("\x1b[27;3;13~", "alt+enter", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;13~", env).as_deref(),
        Some("ctrl+enter")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;2;13~", env).as_deref(),
        Some("shift+enter")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;3;13~", env).as_deref(),
        Some("alt+enter")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_tab_variants() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;2;9~", "shift+tab", env));
    assert!(keyboard.matches_key("\x1b[27;5;9~", "ctrl+tab", env));
    assert!(keyboard.matches_key("\x1b[27;3;9~", "alt+tab", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;2;9~", env).as_deref(),
        Some("shift+tab")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;9~", env).as_deref(),
        Some("ctrl+tab")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;3;9~", env).as_deref(),
        Some("alt+tab")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_backspace_variants() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;1;127~", "backspace", env));
    assert!(keyboard.matches_key("\x1b[27;5;127~", "ctrl+backspace", env));
    assert!(keyboard.matches_key("\x1b[27;3;127~", "alt+backspace", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;1;127~", env).as_deref(),
        Some("backspace")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;127~", env).as_deref(),
        Some("ctrl+backspace")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;3;127~", env).as_deref(),
        Some("alt+backspace")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_escape() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;1;27~", "escape", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;1;27~", env).as_deref(),
        Some("escape")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_space_variants() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;1;32~", "space", env));
    assert!(keyboard.matches_key("\x1b[27;5;32~", "ctrl+space", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;1;32~", env).as_deref(),
        Some("space")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;32~", env).as_deref(),
        Some("ctrl+space")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_symbol_combos() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;47~", "ctrl+/", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;47~", env).as_deref(),
        Some("ctrl+/")
    );
    assert!(keyboard.matches_key("\x1b[27;6;43~", "ctrl++", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;6;43~", env).as_deref(),
        Some("ctrl++")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_digit_combos() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;5;49~", "ctrl+1", env));
    assert!(keyboard.matches_key("\x1b[27;2;49~", "shift+1", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;5;49~", env).as_deref(),
        Some("ctrl+1")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;2;49~", env).as_deref(),
        Some("shift+1")
    );
}

#[test]
fn should_match_xterm_modify_other_keys_shifted_uppercase_letters() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;2;69~", "shift+e", env));
    assert!(keyboard.matches_key("\x1b[27;6;69~", "ctrl+shift+e", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;2;69~", env).as_deref(),
        Some("shift+e")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[27;6;69~", env).as_deref(),
        Some("shift+ctrl+e")
    );
}

#[test]
fn should_match_ctrl_alt_letter_via_csi_u_when_kitty_inactive() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[104;7u", "ctrl+alt+h", env));
    assert_eq!(
        keyboard.parse_key("\x1b[104;7u", env).as_deref(),
        Some("ctrl+alt+h")
    );
}

#[test]
fn should_match_ctrl_alt_letter_via_xterm_modify_other_keys() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[27;7;104~", "ctrl+alt+h", env));
    assert_eq!(
        keyboard.parse_key("\x1b[27;7;104~", env).as_deref(),
        Some("ctrl+alt+h")
    );
}

#[test]
fn should_match_legacy_ctrl_c() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x03", "ctrl+c", env));
}

#[test]
fn should_match_legacy_ctrl_d() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x04", "ctrl+d", env));
}

#[test]
fn should_match_escape_key() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b", "escape", env));
}

#[test]
fn should_match_legacy_linefeed_as_enter() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\n", "enter", env));
    assert_eq!(keyboard.parse_key("\n", env).as_deref(), Some("enter"));
}

#[test]
fn should_treat_linefeed_as_shift_enter_when_kitty_active() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\n", "shift+enter", env));
    assert!(!keyboard.matches_key("\n", "enter", env));
    assert_eq!(
        keyboard.parse_key("\n", env).as_deref(),
        Some("shift+enter")
    );
}

#[test]
fn should_parse_ctrl_space() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x00", "ctrl+space", env));
    assert_eq!(
        keyboard.parse_key("\x00", env).as_deref(),
        Some("ctrl+space")
    );
}

#[test]
fn should_match_legacy_ctrl_symbol() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1c", "ctrl+\\", env));
    assert_eq!(keyboard.parse_key("\x1c", env).as_deref(), Some("ctrl+\\"));
    assert!(keyboard.matches_key("\x1d", "ctrl+]", env));
    assert_eq!(keyboard.parse_key("\x1d", env).as_deref(), Some("ctrl+]"));
    assert!(keyboard.matches_key("\x1f", "ctrl+_", env));
    assert!(keyboard.matches_key("\x1f", "ctrl+-", env));
    assert_eq!(keyboard.parse_key("\x1f", env).as_deref(), Some("ctrl+-"));
}

#[test]
fn should_match_legacy_ctrl_alt_symbol() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b\x1b", "ctrl+alt+[", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x1b", env).as_deref(),
        Some("ctrl+alt+[")
    );
    assert!(keyboard.matches_key("\x1b\x1c", "ctrl+alt+\\", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x1c", env).as_deref(),
        Some("ctrl+alt+\\")
    );
    assert!(keyboard.matches_key("\x1b\x1d", "ctrl+alt+]", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x1d", env).as_deref(),
        Some("ctrl+alt+]")
    );
    assert!(keyboard.matches_key("\x1b\x1f", "ctrl+alt+_", env));
    assert!(keyboard.matches_key("\x1b\x1f", "ctrl+alt+-", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x1f", env).as_deref(),
        Some("ctrl+alt+-")
    );
}

#[test]
fn should_treat_raw_0x08_as_plain_backspace_outside_windows_terminal() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x7f", "backspace", env));
    assert!(!keyboard.matches_key("\x7f", "ctrl+backspace", env));
    assert_eq!(
        keyboard.parse_key("\x7f", env).as_deref(),
        Some("backspace")
    );
    assert!(keyboard.matches_key("\x08", "backspace", env));
    assert!(!keyboard.matches_key("\x08", "ctrl+backspace", env));
    assert_eq!(
        keyboard.parse_key("\x08", env).as_deref(),
        Some("backspace")
    );
    assert!(keyboard.matches_key("\x08", "ctrl+h", env));
}

#[test]
fn should_treat_raw_0x08_as_ctrl_backspace_in_local_windows_terminal() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment {
        wt_session: Some("test-session"),
        ssh_connection: None,
        ssh_client: None,
        ssh_tty: None,
    };
    assert!(keyboard.matches_key("\x08", "ctrl+backspace", env));
    assert!(!keyboard.matches_key("\x08", "backspace", env));
    assert_eq!(
        keyboard.parse_key("\x08", env).as_deref(),
        Some("ctrl+backspace")
    );
    assert!(keyboard.matches_key("\x08", "ctrl+h", env));
}

#[test]
fn should_treat_raw_0x08_as_plain_backspace_in_windows_terminal_over_ssh() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment {
        wt_session: Some("test-session"),
        ssh_connection: Some("1 2 3 4"),
        ssh_client: Some("1 2 3"),
        ssh_tty: Some("/dev/pts/1"),
    };
    assert!(!keyboard.matches_key("\x08", "ctrl+backspace", env));
    assert!(keyboard.matches_key("\x08", "backspace", env));
    assert_eq!(
        keyboard.parse_key("\x08", env).as_deref(),
        Some("backspace")
    );
    assert!(keyboard.matches_key("\x08", "ctrl+h", env));
}

#[test]
fn should_parse_legacy_alt_prefixed_sequences_when_kitty_inactive() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b ", "alt+space", env));
    assert_eq!(
        keyboard.parse_key("\x1b ", env).as_deref(),
        Some("alt+space")
    );
    assert!(keyboard.matches_key("\x1b\x08", "alt+backspace", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x08", env).as_deref(),
        Some("alt+backspace")
    );
    assert!(keyboard.matches_key("\x1b\x03", "ctrl+alt+c", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x03", env).as_deref(),
        Some("ctrl+alt+c")
    );
    assert!(keyboard.matches_key("\x1bB", "alt+left", env));
    assert_eq!(
        keyboard.parse_key("\x1bB", env).as_deref(),
        Some("alt+left")
    );
    assert!(keyboard.matches_key("\x1bF", "alt+right", env));
    assert_eq!(
        keyboard.parse_key("\x1bF", env).as_deref(),
        Some("alt+right")
    );
    assert!(keyboard.matches_key("\x1ba", "alt+a", env));
    assert_eq!(keyboard.parse_key("\x1ba", env).as_deref(), Some("alt+a"));
    assert!(keyboard.matches_key("\x1b1", "alt+1", env));
    assert_eq!(keyboard.parse_key("\x1b1", env).as_deref(), Some("alt+1"));
    assert!(keyboard.matches_key("\x1b,", "alt+,", env));
    assert_eq!(keyboard.parse_key("\x1b,", env).as_deref(), Some("alt+,"));
    assert!(keyboard.matches_key("\x1b.", "alt+.", env));
    assert_eq!(keyboard.parse_key("\x1b.", env).as_deref(), Some("alt+."));
    assert!(keyboard.matches_key("\x1by", "alt+y", env));
    assert_eq!(keyboard.parse_key("\x1by", env).as_deref(), Some("alt+y"));
    assert!(keyboard.matches_key("\x1bz", "alt+z", env));
    assert_eq!(keyboard.parse_key("\x1bz", env).as_deref(), Some("alt+z"));
    keyboard.set_kitty_protocol_active(true);
    assert!(!keyboard.matches_key("\x1b ", "alt+space", env));
    assert_eq!(keyboard.parse_key("\x1b ", env).as_deref(), None);
    assert!(keyboard.matches_key("\x1b\x08", "alt+backspace", env));
    assert_eq!(
        keyboard.parse_key("\x1b\x08", env).as_deref(),
        Some("alt+backspace")
    );
    assert!(!keyboard.matches_key("\x1b\x03", "ctrl+alt+c", env));
    assert_eq!(keyboard.parse_key("\x1b\x03", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1bB", "alt+left", env));
    assert_eq!(keyboard.parse_key("\x1bB", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1bF", "alt+right", env));
    assert_eq!(keyboard.parse_key("\x1bF", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1ba", "alt+a", env));
    assert_eq!(keyboard.parse_key("\x1ba", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1b1", "alt+1", env));
    assert_eq!(keyboard.parse_key("\x1b1", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1b,", "alt+,", env));
    assert_eq!(keyboard.parse_key("\x1b,", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1b.", "alt+.", env));
    assert_eq!(keyboard.parse_key("\x1b.", env).as_deref(), None);
    assert!(!keyboard.matches_key("\x1by", "alt+y", env));
    assert_eq!(keyboard.parse_key("\x1by", env).as_deref(), None);
}

#[test]
fn should_match_arrow_keys() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[A", "up", env));
    assert!(keyboard.matches_key("\x1b[B", "down", env));
    assert!(keyboard.matches_key("\x1b[C", "right", env));
    assert!(keyboard.matches_key("\x1b[D", "left", env));
}

#[test]
fn should_match_ss3_arrows_and_home_end() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1bOA", "up", env));
    assert!(keyboard.matches_key("\x1bOB", "down", env));
    assert!(keyboard.matches_key("\x1bOC", "right", env));
    assert!(keyboard.matches_key("\x1bOD", "left", env));
    assert!(keyboard.matches_key("\x1bOH", "home", env));
    assert!(keyboard.matches_key("\x1bOF", "end", env));
}

#[test]
fn should_match_xterm_ctrl_modified_viewport_navigation() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[1;5H", "ctrl+home", env));
    assert!(keyboard.matches_key("\x1b[1;5F", "ctrl+end", env));
    assert!(keyboard.matches_key("\x1b[5;5~", "ctrl+pageUp", env));
    assert!(keyboard.matches_key("\x1b[6;5~", "ctrl+pageDown", env));
    assert_eq!(
        keyboard.parse_key("\x1b[1;5H", env).as_deref(),
        Some("ctrl+home")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[1;5F", env).as_deref(),
        Some("ctrl+end")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[5;5~", env).as_deref(),
        Some("ctrl+pageUp")
    );
    assert_eq!(
        keyboard.parse_key("\x1b[6;5~", env).as_deref(),
        Some("ctrl+pageDown")
    );
}

#[test]
fn should_match_legacy_function_keys_and_clear() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1bOP", "f1", env));
    assert!(keyboard.matches_key("\x1b[24~", "f12", env));
    assert!(keyboard.matches_key("\x1b[E", "clear", env));
}

#[test]
fn should_match_kitty_function_keys_f1_f12_with_and_without_modifiers() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[P", "f1", env));
    assert!(keyboard.matches_key("\x1b[Q", "f2", env));
    assert!(keyboard.matches_key("\x1b[13~", "f3", env));
    assert!(keyboard.matches_key("\x1b[S", "f4", env));
    assert!(keyboard.matches_key("\x1b[1;5P", "ctrl+f1", env));
    assert!(!keyboard.matches_key("\x1b[1;5P", "f1", env));
    assert!(keyboard.matches_key("\x1b[1;2S", "shift+f4", env));
    assert!(keyboard.matches_key("\x1b[15;5~", "ctrl+f5", env));
    assert!(keyboard.matches_key("\x1b[24;3~", "alt+f12", env));
    assert!(keyboard.matches_key("\x1b[15;1:2~", "f5", env));
    assert_eq!(keyboard.parse_key("\x1b[P", env).as_deref(), Some("f1"));
    assert_eq!(
        keyboard.parse_key("\x1b[1;5P", env).as_deref(),
        Some("ctrl+f1")
    );
    assert_eq!(keyboard.parse_key("\x1b[13~", env).as_deref(), Some("f3"));
    assert_eq!(
        keyboard.parse_key("\x1b[21;2~", env).as_deref(),
        Some("shift+f10")
    );
    assert_eq!(keyboard.parse_key("\x1b[1;5R", env).as_deref(), None);
    assert!(is_key_release("\x1b[1;1:3P"));
    assert!(is_key_repeat("\x1b[1;1:2S"));
}

#[test]
fn should_match_alt_arrows() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1bp", "alt+up", env));
    assert!(!keyboard.matches_key("\x1bp", "up", env));
}

#[test]
fn should_match_rxvt_modifier_sequences() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert!(keyboard.matches_key("\x1b[a", "shift+up", env));
    assert!(keyboard.matches_key("\x1bOa", "ctrl+up", env));
    assert!(keyboard.matches_key("\x1b[2$", "shift+insert", env));
    assert!(keyboard.matches_key("\x1b[2^", "ctrl+insert", env));
    assert!(keyboard.matches_key("\x1b[7$", "shift+home", env));
}

#[test]
fn ignores_unmapped_kitty_functional_keys_such_as_f13_f35() {
    assert_eq!(decode_kitty_printable("\x1b[57376u"), None);
    assert_eq!(decode_kitty_printable("\x1b[57398;2u"), None);
    assert_eq!(decode_printable_key("\x1b[57382u"), None);
}

#[test]
fn should_decode_kitty_keypad_functional_keys_to_printable_characters() {
    assert_eq!(decode_kitty_printable("\x1b[57399u"), Some('0'));
    assert_eq!(decode_kitty_printable("\x1b[57400u"), Some('1'));
    assert_eq!(decode_kitty_printable("\x1b[57409u"), Some('.'));
    assert_eq!(decode_kitty_printable("\x1b[57410u"), Some('/'));
    assert_eq!(decode_kitty_printable("\x1b[57411u"), Some('*'));
    assert_eq!(decode_kitty_printable("\x1b[57412u"), Some('-'));
    assert_eq!(decode_kitty_printable("\x1b[57413u"), Some('+'));
    assert_eq!(decode_kitty_printable("\x1b[57415u"), Some('='));
    assert_eq!(decode_kitty_printable("\x1b[57416u"), Some(','));
    assert_eq!(decode_kitty_printable("\x1b[57417u"), None);
}

#[test]
fn should_decode_printable_xterm_modify_other_keys_sequences() {
    assert_eq!(decode_printable_key("\x1b[27;2;69~"), Some('E'));
    assert_eq!(decode_printable_key("\x1b[27;2;196~"), Some('Ä'));
    assert_eq!(decode_printable_key("\x1b[27;2;32~"), Some(' '));
    assert_eq!(decode_printable_key("\x1b[27;2;13~"), None);
    assert_eq!(decode_printable_key("\x1b[27;6;69~"), None);
}

#[test]
fn should_reject_del_shift_backspace_and_c1_control_codepoints() {
    assert_eq!(decode_printable_key("\x1b[27;2;127~"), None);
    assert_eq!(decode_printable_key("\x1b[127;2u"), None);
    assert_eq!(decode_kitty_printable("\x1b[127;2u"), None);
    assert_eq!(decode_kitty_printable("\x1b[127u"), None);
    assert_eq!(decode_printable_key("\x1b[27;2;128~"), None);
    assert_eq!(decode_printable_key("\x1b[159u"), None);
    assert_eq!(decode_printable_key("\x1b[126u"), Some('~'));
    assert_eq!(decode_printable_key("\x1b[160u"), Some('\u{a0}'));
}

#[test]
fn should_return_latin_key_name_when_base_layout_key_is_present() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let cyrillic_ctrl_c = "\x1b[1089::99;5u";
    assert_eq!(
        keyboard.parse_key(cyrillic_ctrl_c, env).as_deref(),
        Some("ctrl+c")
    );
}

#[test]
fn should_prefer_codepoint_for_latin_letters_when_base_layout_differs() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let dvorak_ctrl_k = "\x1b[107::118;5u";
    assert_eq!(
        keyboard.parse_key(dvorak_ctrl_k, env).as_deref(),
        Some("ctrl+k")
    );
}

#[test]
fn should_prefer_codepoint_for_symbol_keys_when_base_layout_differs() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let dvorak_ctrl_slash = "\x1b[47::91;5u";
    assert_eq!(
        keyboard.parse_key(dvorak_ctrl_slash, env).as_deref(),
        Some("ctrl+/")
    );
}

#[test]
fn should_return_key_name_from_codepoint_when_no_base_layout() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    let latin_ctrl_c = "\x1b[99;5u";
    assert_eq!(
        keyboard.parse_key(latin_ctrl_c, env).as_deref(),
        Some("ctrl+c")
    );
}

#[test]
fn should_parse_shifted_uppercase_csi_u_letters_as_shift_letter() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert!(keyboard.matches_key("\x1b[69;2u", "shift+e", env));
    assert_eq!(
        keyboard.parse_key("\x1b[69;2u", env).as_deref(),
        Some("shift+e")
    );
}

#[test]
fn should_ignore_kitty_csi_u_with_unsupported_modifiers() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    keyboard.set_kitty_protocol_active(true);
    assert_eq!(keyboard.parse_key("\x1b[99;17u", env).as_deref(), None);
}

#[test]
fn should_parse_legacy_ctrl_letter() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(keyboard.parse_key("\x03", env).as_deref(), Some("ctrl+c"));
    assert_eq!(keyboard.parse_key("\x04", env).as_deref(), Some("ctrl+d"));
}

#[test]
fn should_parse_special_keys() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(keyboard.parse_key("\x1b", env).as_deref(), Some("escape"));
    assert_eq!(keyboard.parse_key("\t", env).as_deref(), Some("tab"));
    assert_eq!(keyboard.parse_key("\r", env).as_deref(), Some("enter"));
    assert_eq!(keyboard.parse_key("\n", env).as_deref(), Some("enter"));
    assert_eq!(
        keyboard.parse_key("\x00", env).as_deref(),
        Some("ctrl+space")
    );
    assert_eq!(keyboard.parse_key(" ", env).as_deref(), Some("space"));
    assert_eq!(keyboard.parse_key("1", env).as_deref(), Some("1"));
    assert!(keyboard.matches_key("1", "1", env));
    assert_eq!(keyboard.parse_key("+", env).as_deref(), Some("+"));
    assert!(keyboard.matches_key("+", "+", env));
}

#[test]
fn should_parse_arrow_keys() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(keyboard.parse_key("\x1b[A", env).as_deref(), Some("up"));
    assert_eq!(keyboard.parse_key("\x1b[B", env).as_deref(), Some("down"));
    assert_eq!(keyboard.parse_key("\x1b[C", env).as_deref(), Some("right"));
    assert_eq!(keyboard.parse_key("\x1b[D", env).as_deref(), Some("left"));
}

#[test]
fn should_parse_ss3_arrows_and_home_end() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(keyboard.parse_key("\x1bOA", env).as_deref(), Some("up"));
    assert_eq!(keyboard.parse_key("\x1bOB", env).as_deref(), Some("down"));
    assert_eq!(keyboard.parse_key("\x1bOC", env).as_deref(), Some("right"));
    assert_eq!(keyboard.parse_key("\x1bOD", env).as_deref(), Some("left"));
    assert_eq!(keyboard.parse_key("\x1bOH", env).as_deref(), Some("home"));
    assert_eq!(keyboard.parse_key("\x1bOF", env).as_deref(), Some("end"));
}

#[test]
fn should_parse_legacy_function_and_modifier_sequences() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(keyboard.parse_key("\x1bOP", env).as_deref(), Some("f1"));
    assert_eq!(keyboard.parse_key("\x1b[24~", env).as_deref(), Some("f12"));
    assert_eq!(keyboard.parse_key("\x1b[E", env).as_deref(), Some("clear"));
    assert_eq!(
        keyboard.parse_key("\x1b[2^", env).as_deref(),
        Some("ctrl+insert")
    );
    assert_eq!(keyboard.parse_key("\x1bp", env).as_deref(), Some("alt+up"));
}

#[test]
fn should_parse_double_bracket_page_up() {
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    assert_eq!(
        keyboard.parse_key("\x1b[[5~", env).as_deref(),
        Some("pageUp")
    );
}
