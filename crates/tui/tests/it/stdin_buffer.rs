use pixy_tui::keys::{Keyboard, TerminalEnvironment};
use pixy_tui::stdin_buffer::{StdinBuffer, StdinBufferOptions, StdinEvent};

struct Harness {
    buffer: StdinBuffer,
    now: f64,
    data: Vec<String>,
    paste: Vec<String>,
}

impl Harness {
    fn new() -> Self {
        Self::with(StdinBufferOptions {
            timeout: Some(10.0),
            escape_timeout: None,
        })
    }

    fn with(options: StdinBufferOptions) -> Self {
        Self {
            buffer: StdinBuffer::new(options),
            now: 0.0,
            data: Vec::new(),
            paste: Vec::new(),
        }
    }

    fn record(&mut self, events: Vec<StdinEvent>) {
        for event in events {
            match event {
                StdinEvent::Data(sequence) => self.data.push(sequence),
                StdinEvent::Paste(content) => self.paste.push(content),
            }
        }
    }

    fn process(&mut self, input: &str) {
        let events = self.buffer.process(input, self.now);
        self.record(events);
    }

    fn process_bytes(&mut self, input: &[u8]) {
        let events = self.buffer.process_bytes(input, self.now);
        self.record(events);
    }

    fn tick(&mut self, ms: f64) {
        self.now += ms;
        let events = self.buffer.poll(self.now);
        self.record(events);
    }

    fn data(&self) -> Vec<&str> {
        self.data.iter().map(String::as_str).collect()
    }

    fn matches_key(sequence: &str, key: &str) -> bool {
        Keyboard::default().matches_key(sequence, key, TerminalEnvironment::default())
    }
}

fn chars(text: &str) -> Vec<String> {
    text.chars().map(String::from).collect()
}

#[test]
fn should_pass_through_regular_characters_immediately() {
    let mut harness = Harness::new();
    harness.process("a");
    assert_eq!(harness.data(), ["a"]);
}

#[test]
fn should_pass_through_multiple_regular_characters() {
    let mut harness = Harness::new();
    harness.process("abc");
    assert_eq!(harness.data(), ["a", "b", "c"]);
}

#[test]
fn should_handle_unicode_characters() {
    let mut harness = Harness::new();
    harness.process("hello 世界");
    assert_eq!(harness.data, chars("hello 世界"));
}

#[test]
fn should_pass_through_complete_mouse_sgr_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35;20;5m");
    assert_eq!(harness.data(), ["\x1b[<35;20;5m"]);
}

#[test]
fn should_pass_through_complete_arrow_key_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1b[A");
    assert_eq!(harness.data(), ["\x1b[A"]);
}

#[test]
fn should_pass_through_complete_function_key_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1b[11~");
    assert_eq!(harness.data(), ["\x1b[11~"]);
}

#[test]
fn should_pass_through_meta_key_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1ba");
    assert_eq!(harness.data(), ["\x1ba"]);
}

#[test]
fn should_pass_through_ss3_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1bOA");
    assert_eq!(harness.data(), ["\x1bOA"]);
}

#[test]
fn should_buffer_incomplete_mouse_sgr_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b");
    assert!(harness.data.is_empty());
    assert_eq!(harness.buffer.buffer(), "\x1b");

    harness.process("[<35");
    assert!(harness.data.is_empty());
    assert_eq!(harness.buffer.buffer(), "\x1b[<35");

    harness.process(";20;5m");
    assert_eq!(harness.data(), ["\x1b[<35;20;5m"]);
    assert_eq!(harness.buffer.buffer(), "");
}

#[test]
fn should_buffer_incomplete_csi_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[");
    assert!(harness.data.is_empty());
    harness.process("1;");
    assert!(harness.data.is_empty());
    harness.process("5H");
    assert_eq!(harness.data(), ["\x1b[1;5H"]);
}

#[test]
fn should_buffer_split_across_many_chunks() {
    let mut harness = Harness::new();
    for chunk in ["\x1b", "[", "<", "3", "5", ";", "2", "0", ";", "5", "m"] {
        harness.process(chunk);
    }
    assert_eq!(harness.data(), ["\x1b[<35;20;5m"]);
}

#[test]
fn should_flush_incomplete_sequence_after_timeout() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    assert!(harness.data.is_empty());
    harness.tick(15.0);
    assert_eq!(harness.data(), ["\x1b[<35"]);
}

#[test]
fn should_flush_a_lone_esc_as_escape_when_cr_arrives_after_the_timeout() {
    let mut harness = Harness::new();
    harness.process("\x1b");
    harness.tick(20.0);
    harness.process("\r");
    assert_eq!(harness.data(), ["\x1b", "\r"]);
    assert!(Harness::matches_key(&harness.data[0], "escape"));
}

#[test]
fn should_merge_esc_cr_split_across_chunks_within_a_larger_timeout() {
    let mut harness = Harness::with(StdinBufferOptions {
        timeout: None,
        escape_timeout: Some(100.0),
    });
    harness.process("\x1b");
    harness.tick(20.0);
    harness.process("\r");
    assert_eq!(harness.data(), ["\x1b\r"]);
    assert!(Harness::matches_key(&harness.data[0], "alt+enter"));
}

#[test]
fn does_not_apply_the_sequence_timeout_to_a_lone_esc() {
    let mut harness = Harness::with(StdinBufferOptions {
        timeout: Some(100.0),
        escape_timeout: None,
    });
    harness.process("\x1b");
    harness.tick(20.0);
    harness.process("\r");
    assert_eq!(harness.data(), ["\x1b", "\r"]);
    assert!(Harness::matches_key(&harness.data[0], "escape"));
}

#[test]
fn keeps_fragmented_mouse_sequences_buffered_across_delayed_chunks_by_default() {
    let mut harness = Harness::with(StdinBufferOptions::default());
    harness.process("\x1b[");
    harness.tick(20.0);
    assert!(harness.data.is_empty());
    harness.process("<65;48;39M");
    assert_eq!(harness.data(), ["\x1b[<65;48;39M"]);
}

fn check_delayed_reply(header: &str, reply: &str) {
    for split in header.len()..reply.len() {
        let mut harness = Harness::with(StdinBufferOptions::default());
        harness.process(&reply[..split]);
        harness.tick(5000.0);
        harness.process(&format!("{}x", &reply[split..]));
        assert!(
            !harness
                .data
                .iter()
                .any(|sequence| Harness::matches_key(sequence, "ctrl+g")),
            "split {split}"
        );
        assert_eq!(harness.data(), [reply, "x"], "split {split}");
    }
}

#[test]
fn keeps_delayed_osc_4_1_eaea_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b]4;1;", "\x1b]4;1;rgb:eaea/6c6c/6d6d\x07");
}

#[test]
fn keeps_delayed_osc_10_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b]10;", "\x1b]10;rgb:ffff/ffff/ffff\x1b\\");
}

#[test]
fn keeps_delayed_osc_11_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b]11;", "\x1b]11;rgb:0000/0000/0000\x07");
}

#[test]
fn keeps_delayed_osc_4_1_6464_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b]4;1;", "\x1b]4;1;rgb:6464/6464/4d4d\x07");
}

#[test]
fn keeps_delayed_xtversion_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1bP>|", "\x1bP>|Ghostty 1.3.1\x1b\\");
}

#[test]
fn keeps_delayed_kitty_graphics_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b_Gi=1;", "\x1b_Gi=1;OK\x1b\\");
}

#[test]
fn keeps_delayed_program_status_intact_at_every_split_after_its_reply_header() {
    check_delayed_reply("\x1b]7501;?", "\x1b]7501;?\x1b\\");
}

#[test]
fn keeps_an_osc_reply_buffered_across_multiple_expired_sequence_timeouts() {
    let mut harness = Harness::new();
    harness.process("\x1b]4;1;rgb:eaea/6c");
    harness.tick(100.0);
    assert!(harness.data.is_empty());
    harness.process("6c/6d6d");
    harness.tick(100.0);
    assert!(harness.data.is_empty());
    harness.process("\x07");
    assert_eq!(harness.data(), ["\x1b]4;1;rgb:eaea/6c6c/6d6d\x07"]);
}

#[test]
fn still_times_out_bare_string_introducers_as_alt_keys() {
    let mut harness = Harness::new();
    for prefix in ["\x1b]", "\x1bP", "\x1b_"] {
        harness.process(prefix);
        harness.tick(10.0);
    }
    assert_eq!(harness.data(), ["\x1b]", "\x1bP", "\x1b_"]);
}

fn check_legacy_alt(ambiguous: &str) {
    let mut harness = Harness::with(StdinBufferOptions::default());
    harness.process(ambiguous);
    harness.tick(20.0);
    harness.process("x\r\x03\x04");
    harness.tick(49.0);
    assert!(harness.data.is_empty(), "{ambiguous:?}");
    harness.tick(1.0);
    let mut expected = vec![ambiguous.chars().take(2).collect::<String>()];
    expected.extend(ambiguous.chars().skip(2).map(String::from));
    expected.extend(["x", "\r", "\x03", "\x04"].map(String::from));
    assert_eq!(harness.data, expected, "{ambiguous:?}");
    assert_eq!(harness.buffer.buffer(), "");

    harness.process("y\r\x03\x04");
    assert_eq!(
        harness.data[harness.data.len() - 4..],
        ["y", "\r", "\x03", "\x04"]
    );
}

#[test]
fn recovers_batched_legacy_alt_input_osc_a() {
    check_legacy_alt("\x1b]a");
}

#[test]
fn recovers_batched_legacy_alt_input_osc_1() {
    check_legacy_alt("\x1b]1");
}

#[test]
fn recovers_batched_legacy_alt_input_osc_10() {
    check_legacy_alt("\x1b]10");
}

#[test]
fn recovers_batched_legacy_alt_input_osc_title() {
    check_legacy_alt("\x1b]0;title");
}

#[test]
fn recovers_batched_legacy_alt_input_osc_4() {
    check_legacy_alt("\x1b]4;");
}

#[test]
fn recovers_batched_legacy_alt_input_osc_4_a() {
    check_legacy_alt("\x1b]4;a;");
}

#[test]
fn recovers_batched_legacy_alt_input_dcs_a() {
    check_legacy_alt("\x1bPa");
}

#[test]
fn recovers_batched_legacy_alt_input_dcs_gt() {
    check_legacy_alt("\x1bP>");
}

#[test]
fn recovers_batched_legacy_alt_input_apc_a() {
    check_legacy_alt("\x1b_a");
}

#[test]
fn recovers_batched_legacy_alt_input_apc_g() {
    check_legacy_alt("\x1b_G");
}

#[test]
fn recovers_batched_legacy_alt_input_apc_gi() {
    check_legacy_alt("\x1b_Gi=1");
}

#[test]
fn recognizes_a_reply_header_assembled_within_the_ambiguous_input_timeout() {
    let mut harness = Harness::new();
    harness.process("\x1b]1");
    harness.tick(5.0);
    harness.process("0;");
    harness.tick(5000.0);
    assert!(harness.data.is_empty());
    harness.process("rgb:ffff/ffff/ffff\x1b\\");
    assert_eq!(harness.data(), ["\x1b]10;rgb:ffff/ffff/ffff\x1b\\"]);
}

#[test]
fn recovers_from_an_unterminated_reply_when_a_new_escape_sequence_arrives() {
    let mut harness = Harness::new();
    harness.process("\x1b]4;1;rgb:eaea/6c");
    harness.tick(100.0);
    harness.process("\x1b");
    harness.tick(100.0);
    harness.process("[Ahello");
    assert_eq!(harness.data(), ["\x1b[A", "h", "e", "l", "l", "o"]);
}

#[test]
fn discards_a_canceled_reply_without_swallowing_subsequent_input() {
    let mut harness = Harness::new();
    for cancel in ["\x18", "\x1a"] {
        harness.process(&format!("\x1b]11;rgb:0000{cancel}x"));
    }
    assert_eq!(harness.data(), ["x", "x"]);
}

#[test]
fn should_handle_characters_followed_by_escape_sequence() {
    let mut harness = Harness::new();
    harness.process("abc\x1b[A");
    assert_eq!(harness.data(), ["a", "b", "c", "\x1b[A"]);
}

#[test]
fn should_handle_escape_sequence_followed_by_characters() {
    let mut harness = Harness::new();
    harness.process("\x1b[Aabc");
    assert_eq!(harness.data(), ["\x1b[A", "a", "b", "c"]);
}

#[test]
fn should_handle_multiple_complete_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1b[A\x1b[B\x1b[C");
    assert_eq!(harness.data(), ["\x1b[A", "\x1b[B", "\x1b[C"]);
}

#[test]
fn should_handle_partial_sequence_with_preceding_characters() {
    let mut harness = Harness::new();
    harness.process("abc\x1b[<35");
    assert_eq!(harness.data(), ["a", "b", "c"]);
    assert_eq!(harness.buffer.buffer(), "\x1b[<35");

    harness.process(";20;5m");
    assert_eq!(harness.data(), ["a", "b", "c", "\x1b[<35;20;5m"]);
}

#[test]
fn should_handle_kitty_csi_u_press_events() {
    let mut harness = Harness::new();
    harness.process("\x1b[97u");
    assert_eq!(harness.data(), ["\x1b[97u"]);
}

#[test]
fn should_handle_kitty_csi_u_release_events() {
    let mut harness = Harness::new();
    harness.process("\x1b[97;1:3u");
    assert_eq!(harness.data(), ["\x1b[97;1:3u"]);
}

#[test]
fn should_handle_batched_kitty_press_and_release() {
    let mut harness = Harness::new();
    harness.process("\x1b[97u\x1b[97;1:3u");
    assert_eq!(harness.data(), ["\x1b[97u", "\x1b[97;1:3u"]);
}

#[test]
fn should_handle_multiple_batched_kitty_events() {
    let mut harness = Harness::new();
    harness.process("\x1b[97u\x1b[97;1:3u\x1b[98u\x1b[98;1:3u");
    assert_eq!(
        harness.data(),
        ["\x1b[97u", "\x1b[97;1:3u", "\x1b[98u", "\x1b[98;1:3u"]
    );
}

#[test]
fn should_handle_kitty_arrow_keys_with_event_type() {
    let mut harness = Harness::new();
    harness.process("\x1b[1;1:1A");
    assert_eq!(harness.data(), ["\x1b[1;1:1A"]);
}

#[test]
fn should_handle_kitty_functional_keys_with_event_type() {
    let mut harness = Harness::new();
    harness.process("\x1b[3;1:3~");
    assert_eq!(harness.data(), ["\x1b[3;1:3~"]);
}

#[test]
fn should_split_esc_esc_csi_into_standalone_esc_and_the_csi_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b\x1b[27;129:3u");
    assert_eq!(harness.data(), ["\x1b", "\x1b[27;129:3u"]);
}

#[test]
fn should_split_esc_esc_csi_with_no_modifier() {
    let mut harness = Harness::new();
    harness.process("\x1b\x1b[27;1:3u");
    assert_eq!(harness.data(), ["\x1b", "\x1b[27;1:3u"]);
}

#[test]
fn should_still_emit_esc_esc_as_a_single_sequence_when_not_followed_by_a_new_escape() {
    let mut harness = Harness::new();
    harness.process("\x1b\x1b");
    assert_eq!(harness.data(), ["\x1b\x1b"]);
}

#[test]
fn should_handle_plain_characters_mixed_with_kitty_sequences() {
    let mut harness = Harness::new();
    harness.process("a\x1b[97;1:3u");
    assert_eq!(harness.data(), ["a", "\x1b[97;1:3u"]);
}

#[test]
fn should_drop_raw_duplicate_character_after_matching_kitty_printable_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[224uà");
    assert_eq!(harness.data(), ["\x1b[224u"]);
}

#[test]
fn should_drop_raw_duplicate_character_after_matching_kitty_printable_sequence_across_chunks() {
    let mut harness = Harness::new();
    harness.process("\x1b[64u");
    harness.process("@");
    assert_eq!(harness.data(), ["\x1b[64u"]);
}

#[test]
fn should_keep_non_matching_plain_character_after_kitty_printable_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[97ub");
    assert_eq!(harness.data(), ["\x1b[97u", "b"]);
}

#[test]
fn should_keep_raw_character_after_modified_kitty_printable_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[64;3u@");
    assert_eq!(harness.data(), ["\x1b[64;3u", "@"]);
}

#[test]
fn should_handle_rapid_typing_simulation_with_kitty_protocol() {
    let mut harness = Harness::new();
    harness.process("\x1b[104u\x1b[104;1:3u\x1b[105u\x1b[105;1:3u");
    assert_eq!(
        harness.data(),
        ["\x1b[104u", "\x1b[104;1:3u", "\x1b[105u", "\x1b[105;1:3u"]
    );
}

#[test]
fn should_handle_mouse_press_event() {
    let mut harness = Harness::new();
    harness.process("\x1b[<0;10;5M");
    assert_eq!(harness.data(), ["\x1b[<0;10;5M"]);
}

#[test]
fn should_handle_mouse_release_event() {
    let mut harness = Harness::new();
    harness.process("\x1b[<0;10;5m");
    assert_eq!(harness.data(), ["\x1b[<0;10;5m"]);
}

#[test]
fn should_handle_mouse_move_event() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35;20;5m");
    assert_eq!(harness.data(), ["\x1b[<35;20;5m"]);
}

#[test]
fn should_handle_split_mouse_events() {
    let mut harness = Harness::new();
    for chunk in ["\x1b[<3", "5;1", "5;", "10m"] {
        harness.process(chunk);
    }
    assert_eq!(harness.data(), ["\x1b[<35;15;10m"]);
}

#[test]
fn should_handle_multiple_mouse_events() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35;1;1m\x1b[<35;2;2m\x1b[<35;3;3m");
    assert_eq!(
        harness.data(),
        ["\x1b[<35;1;1m", "\x1b[<35;2;2m", "\x1b[<35;3;3m"]
    );
}

#[test]
fn should_handle_old_style_mouse_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[M abc");
    assert_eq!(harness.data(), ["\x1b[M ab", "c"]);
}

#[test]
fn should_buffer_incomplete_old_style_mouse_sequence() {
    let mut harness = Harness::new();
    harness.process("\x1b[M");
    assert_eq!(harness.buffer.buffer(), "\x1b[M");
    harness.process(" a");
    assert_eq!(harness.buffer.buffer(), "\x1b[M a");
    harness.process("b");
    assert_eq!(harness.data(), ["\x1b[M ab"]);
}

#[test]
fn should_handle_empty_input() {
    let mut harness = Harness::new();
    harness.process("");
    assert_eq!(harness.data(), [""]);
}

#[test]
fn should_handle_lone_escape_character_with_timeout() {
    let mut harness = Harness::new();
    harness.process("\x1b");
    assert!(harness.data.is_empty());
    harness.tick(15.0);
    assert_eq!(harness.data(), ["\x1b"]);
}

#[test]
fn flushes_a_lone_escape_promptly_with_the_longer_default_sequence_timeout() {
    let mut harness = Harness::with(StdinBufferOptions::default());
    harness.process("\x1b");
    harness.tick(20.0);
    assert_eq!(harness.data(), ["\x1b"]);
}

#[test]
fn should_handle_lone_escape_character_with_explicit_flush() {
    let mut harness = Harness::new();
    harness.process("\x1b");
    assert!(harness.data.is_empty());
    assert_eq!(harness.buffer.flush(), ["\x1b"]);
}

#[test]
fn should_handle_buffer_input() {
    let mut harness = Harness::new();
    harness.process_bytes(b"\x1b[A");
    assert_eq!(harness.data(), ["\x1b[A"]);
}

#[test]
fn converts_a_single_high_byte_to_an_escape_prefixed_key() {
    let mut harness = Harness::new();
    harness.process_bytes(&[0xe1]);
    assert_eq!(harness.data(), ["\x1ba"]);
}

#[test]
fn should_handle_very_long_sequences() {
    let mut harness = Harness::new();
    let long_sequence = format!("\x1b[{}H", "1;".repeat(50));
    harness.process(&long_sequence);
    assert_eq!(harness.data, [long_sequence]);
}

#[test]
fn should_flush_incomplete_sequences() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    assert_eq!(harness.buffer.flush(), ["\x1b[<35"]);
    assert_eq!(harness.buffer.buffer(), "");
}

#[test]
fn should_return_empty_array_if_nothing_to_flush() {
    let mut harness = Harness::new();
    assert!(harness.buffer.flush().is_empty());
}

#[test]
fn should_emit_flushed_data_via_timeout() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    assert!(harness.data.is_empty());
    harness.tick(15.0);
    assert_eq!(harness.data(), ["\x1b[<35"]);
}

#[test]
fn should_clear_buffered_content_without_emitting() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    assert_eq!(harness.buffer.buffer(), "\x1b[<35");
    harness.buffer.clear();
    assert_eq!(harness.buffer.buffer(), "");
    assert!(harness.data.is_empty());
}

#[test]
fn should_emit_paste_event_for_complete_bracketed_paste() {
    let mut harness = Harness::new();
    harness.process("\x1b[200~hello world\x1b[201~");
    assert_eq!(harness.paste, ["hello world"]);
    assert!(harness.data.is_empty());
}

#[test]
fn should_handle_paste_arriving_in_chunks() {
    let mut harness = Harness::new();
    harness.process("\x1b[200~");
    assert!(harness.paste.is_empty());
    harness.process("hello ");
    assert!(harness.paste.is_empty());
    harness.process("world\x1b[201~");
    assert_eq!(harness.paste, ["hello world"]);
    assert!(harness.data.is_empty());
}

#[test]
fn should_find_an_end_marker_split_across_chunks_at_any_position() {
    let input: Vec<char> = "\x1b[200~ab\x1b[201~c".chars().collect();
    for chunk_size in 1..=input.len() {
        let mut harness = Harness::new();
        for chunk in input.chunks(chunk_size) {
            harness.process(&chunk.iter().collect::<String>());
        }
        assert_eq!(harness.paste, ["ab"], "chunk size {chunk_size}");
        assert_eq!(harness.data(), ["c"], "chunk size {chunk_size}");
    }
}

#[test]
fn should_handle_paste_with_input_before_and_after() {
    let mut harness = Harness::new();
    harness.process("a");
    harness.process("\x1b[200~pasted\x1b[201~");
    harness.process("b");
    assert_eq!(harness.data(), ["a", "b"]);
    assert_eq!(harness.paste, ["pasted"]);
}

#[test]
fn should_handle_paste_with_newlines() {
    let mut harness = Harness::new();
    harness.process("\x1b[200~line1\nline2\nline3\x1b[201~");
    assert_eq!(harness.paste, ["line1\nline2\nline3"]);
    assert!(harness.data.is_empty());
}

#[test]
fn should_handle_paste_with_unicode() {
    let mut harness = Harness::new();
    harness.process("\x1b[200~Hello 世界 🎉\x1b[201~");
    assert_eq!(harness.paste, ["Hello 世界 🎉"]);
    assert!(harness.data.is_empty());
}

#[test]
fn should_clear_buffer_on_destroy() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    assert_eq!(harness.buffer.buffer(), "\x1b[<35");
    harness.buffer.destroy();
    assert_eq!(harness.buffer.buffer(), "");
}

#[test]
fn should_clear_pending_timeouts_on_destroy() {
    let mut harness = Harness::new();
    harness.process("\x1b[<35");
    harness.buffer.destroy();
    assert_eq!(harness.buffer.deadline(), None);
    harness.tick(15.0);
    assert!(harness.data.is_empty());
}
