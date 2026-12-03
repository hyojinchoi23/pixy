use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use pixy_tui::program_status::{
    ProgramState, ProgramStatus, ProgramStatusKind, format_program_status, is_program_status_reply,
};

fn decode_message(sequence: &str) -> Option<String> {
    let start = sequence.find(":msg=")? + ":msg=".len();
    let encoded: String = sequence[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '='))
        .collect();
    String::from_utf8(STANDARD.decode(encoded).ok()?).ok()
}

fn status(state: ProgramState) -> ProgramStatus {
    ProgramStatus::new(state)
}

#[test]
fn encodes_state_app_kind_and_a_base64_message() {
    assert_eq!(
        format_program_status(&ProgramStatus {
            state: ProgramState::Blocked,
            app: Some("pi".into()),
            kind: Some(ProgramStatusKind::Permission),
            message: Some("Allow bash?".into()),
        }),
        format!(
            "\x1b]7501;state=blocked:app=pi:kind=permission:msg={}\x1b\\",
            STANDARD.encode("Allow bash?")
        )
    );
    assert_eq!(
        format_program_status(&status(ProgramState::Clear)),
        "\x1b]7501;state=clear\x1b\\"
    );
}

#[test]
fn omits_kind_outside_blocked_invalid_app_names_and_empty_messages() {
    assert_eq!(
        format_program_status(&ProgramStatus {
            state: ProgramState::Working,
            app: Some("my app".into()),
            kind: Some(ProgramStatusKind::Auth),
            message: Some(" \n ".into()),
        }),
        "\x1b]7501;state=working\x1b\\"
    );
    let long_app = format_program_status(&ProgramStatus {
        app: Some("a".repeat(32)),
        ..status(ProgramState::Idle)
    });
    assert!(long_app.contains(&format!(":app={}\x1b", "a".repeat(32))));
    let too_long_app = format_program_status(&ProgramStatus {
        app: Some("a".repeat(33)),
        ..status(ProgramState::Idle)
    });
    assert!(!too_long_app.contains("app="));
}

#[test]
fn replaces_control_characters_which_make_terminals_discard_the_report() {
    let sequence = format_program_status(&ProgramStatus {
        message: Some("first\nsecond\x1b[31m\u{9b}third\t".into()),
        ..status(ProgramState::Error)
    });
    assert_eq!(
        decode_message(&sequence).as_deref(),
        Some("first second [31m third")
    );
}

#[test]
fn cuts_long_messages_at_a_utf8_boundary_within_the_spec_limits() {
    let sequence = format_program_status(&ProgramStatus {
        app: Some("pi".into()),
        message: Some("é".repeat(2000)),
        ..status(ProgramState::Working)
    });
    let message = decode_message(&sequence).unwrap();
    assert_eq!(message, "é".repeat(1024));
    assert!(message.len() <= 2048);
    assert!(sequence.encode_utf16().count() <= 4096);
}

#[test]
fn accepts_the_query_echo_with_either_terminator_and_future_pairs() {
    assert!(is_program_status_reply("\x1b]7501;?\x1b\\"));
    assert!(is_program_status_reply("\x1b]7501;?\x07"));
    assert!(is_program_status_reply("\x1b]7501;?version=2\x1b\\"));
    assert!(!is_program_status_reply("\x1b]7501;state=idle\x1b\\"));
    assert!(!is_program_status_reply("\x1b]11;rgb:0000/0000/0000\x07"));
}
