use pixy_core::utils::ansi::{split_incomplete_ansi_suffix, strip_ansi};
use regress::Regex;

fn reference_regex() -> Regex {
    let st = r"(?:\u0007|\u001B\|\u009C)";
    let osc = format!(r"(?:\u001B\][\s\S]*?{st})");
    let csi = r"[\u001B\u009B][\[\]()#;?]*(?:\d{1,4}(?:[;:]\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]";
    Regex::with_flags(&format!("{osc}|{csi}"), "g").unwrap()
}

fn reference_strip_ansi(regex: &Regex, value: &str) -> String {
    if !value.contains('\u{1b}') && !value.contains('\u{9b}') {
        return value.to_owned();
    }
    regex.replace_all(value, "")
}

fn compatibility_inputs() -> Vec<String> {
    let mut inputs: Vec<String> = [
        "plain",
        "a\x1b[31mred\x1b[0mz",
        "a\x1b]8;;https://example.com\x07link\x1b]8;;\x07z",
        "a\x1b]unterminated",
        "a\x1b]funterminated",
        "a\x1bPabc\x1b\\z",
        "a\x1b^abc\x07z",
        "a\x1b_abc\u{9c}z",
        "a\u{90}abc\u{9c}z",
        "a\u{9d}abc\u{9c}z",
        "a\u{9b}31mred",
        "a\x1b(0x",
        "a\x1b*0x",
        "a\x1b+c",
        "a\x1b/0x",
        "a\x1bcok",
        "a\x1b\\ok",
    ]
    .iter()
    .map(|input| (*input).to_owned())
    .collect();
    let chars = [
        "a", "f", "0", "1", ";", ":", "[", "]", "(", ")", "#", "?", "m", "P", "_", "\\", "\x07",
        "\x1b", "\u{9b}", "\u{9c}", "\u{90}", "\u{9d}",
    ];
    for ch in chars {
        inputs.push(format!("x\x1b{ch}y"));
        inputs.push(format!("x\u{9b}{ch}y"));
        for index in (0..chars.len()).step_by(3) {
            inputs.push(format!("x\x1b{ch}{}y", chars[index]));
        }
    }
    inputs
}

#[test]
fn matches_chalk_strip_ansi_for_generated_compatibility_inputs() {
    let regex = reference_regex();
    for input in compatibility_inputs() {
        assert_eq!(
            strip_ansi(&input),
            reference_strip_ansi(&regex, &input),
            "{input:?}"
        );
    }
}

#[test]
fn strips_ris_without_leaking_the_final_byte() {
    assert_eq!(strip_ansi("\x1bcdone"), "done");
}

#[test]
fn strips_single_byte_esc_sequences_without_leaking_final_bytes() {
    for code in 'g'..='m' {
        assert_eq!(strip_ansi(&format!("\x1b{code}ok")), "ok");
    }
    for code in 'r'..='t' {
        assert_eq!(strip_ansi(&format!("\x1b{code}ok")), "ok");
    }
}

#[test]
fn strips_common_ansi_sequences_used_in_tool_output() {
    let input = "a\x1b[31mred\x1b[0m\x1b]8;;https://example.com\x07link\x1b]8;;\x07z";
    assert_eq!(strip_ansi(input), "aredlinkz");
}

#[test]
fn strips_private_parameter_csi_sequences_with_their_parameters() {
    assert_eq!(strip_ansi("\x1b[<35;59;1Mstep 1"), "step 1");
    assert_eq!(strip_ansi("a\x1b[<0;10;20mb"), "ab");
    assert_eq!(strip_ansi("a\x1b[>0;276;0cb"), "ab");
    assert_eq!(strip_ansi("a\x1b[>cb"), "ab");
    assert_eq!(strip_ansi("a\x1b[=5hb"), "ab");
    assert_eq!(strip_ansi("a\u{9b}<35;59;1Mb"), "ab");
}

#[test]
fn keeps_digits_after_bare_esc_keypad_mode_sequences() {
    assert_eq!(
        strip_ansi("\x1b[?1h\x1b=123 tests passed"),
        "123 tests passed"
    );
    assert_eq!(strip_ansi("\x1b[?1l\x1b>42 files"), "42 files");
    assert_eq!(strip_ansi("\x1b<10 items"), "10 items");
}

#[test]
fn holds_back_unfinished_private_parameter_csi_sequences() {
    let split = split_incomplete_ansi_suffix("x\x1b[<35;59");
    assert_eq!(split.complete, "x");
    assert_eq!(split.pending, "\x1b[<35;59");
    let split = split_incomplete_ansi_suffix("x\x1b=");
    assert_eq!(split.complete, "x\x1b=");
    assert_eq!(split.pending, "");
}
