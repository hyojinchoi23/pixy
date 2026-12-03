use pixy_ai::utils::json_parse::{parse_streaming_json, parse_tool_call_arguments};
use serde_json::json;

#[test]
fn keeps_invalid_u_escapes_as_literal_text_without_dropping_fields() {
    assert_eq!(
        parse_streaming_json(r#"{"text":"\url{x}"}"#),
        json!({"text": "\\url{x}"})
    );
    assert_eq!(
        parse_streaming_json(r#"{"path":"a.tex","content":"\usepackage{x}","mode":"w"}"#),
        json!({"path": "a.tex", "content": "\\usepackage{x}", "mode": "w"})
    );
}

#[test]
fn decodes_valid_u_escapes() {
    assert_eq!(
        parse_streaming_json(r#"{"text":"café \url"}"#),
        json!({"text": "café \\url"})
    );
}

#[test]
fn omits_a_u_escape_that_is_cut_off_mid_stream() {
    assert_eq!(
        parse_streaming_json(r#"{"text":"ab\u00"#),
        json!({"text": "ab"})
    );
}

#[test]
fn parses_complete_json_and_repairs_invalid_escapes() {
    assert_eq!(
        parse_tool_call_arguments(r#"{"kind":"seek","note":"\url"}"#),
        (json!({"kind": "seek", "note": "\\url"}), None)
    );
}

#[test]
fn uses_empty_arguments_for_empty_text() {
    assert_eq!(parse_tool_call_arguments(""), (json!({}), None));
}

#[test]
fn does_not_keep_the_valid_prefix_of_malformed_json() {
    let raw = r#"{"action":"apply","actions":[{"kind":"seek","time":.5}]}"#;
    let (arguments, error) = parse_tool_call_arguments(raw);
    assert_eq!(arguments, json!({}));
    let error = error.expect("arguments error");
    assert!(error.contains("\n\nReceived arguments:\n"));
    assert!(error.ends_with(raw));
}

#[test]
fn does_not_complete_cut_off_json() {
    let raw = r#"{"kind":"seek","clipId":"clip-fl"#;
    let (arguments, error) = parse_tool_call_arguments(raw);
    assert_eq!(arguments, json!({}));
    assert!(error.expect("arguments error").ends_with(raw));
}

#[test]
fn rejects_json_that_is_not_an_object() {
    assert_eq!(
        parse_tool_call_arguments("[1,2]"),
        (
            json!({}),
            Some("Tool arguments must be a JSON object\n\nReceived arguments:\n[1,2]".to_owned())
        )
    );
}
