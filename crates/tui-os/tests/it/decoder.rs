use pixy_tui_os::Utf8Decoder;

#[test]
fn passes_complete_text_through() {
    let mut decoder = Utf8Decoder::new();
    assert_eq!(decoder.push("a\u{1b}[A".as_bytes()), "a\u{1b}[A");
}

#[test]
fn holds_a_split_sequence_until_it_completes() {
    let mut decoder = Utf8Decoder::new();
    assert_eq!(decoder.push(&[0xE3, 0x81]), "");
    assert_eq!(decoder.push(&[0x82, b'x']), "\u{3042}x");
}

#[test]
fn replaces_invalid_bytes() {
    let mut decoder = Utf8Decoder::new();
    assert_eq!(decoder.push(&[b'a', 0xFF, b'b']), "a\u{FFFD}b");
}

#[test]
fn replaces_a_sequence_cut_short_by_ascii() {
    let mut decoder = Utf8Decoder::new();
    assert_eq!(decoder.push(&[0xE3, 0x81, b'z']), "\u{FFFD}z");
}
