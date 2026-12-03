use serde_json::{Value, json};

use crate::api::openai_completions_reasoning::{ReasoningDetails, ThinkingSignature, decode};

fn encrypted() -> Value {
    json!({"type": "reasoning.encrypted", "id": "call_1", "data": "encrypted"})
}

fn describe(signature: &Option<ThinkingSignature>) -> Value {
    match signature {
        None => Value::Null,
        Some(ThinkingSignature::Field(field)) => json!({"kind": "field", "field": field}),
        Some(ThinkingSignature::Details(details)) => json!({"kind": "details", "details": details}),
        Some(ThinkingSignature::Opaque { field, opaque }) => {
            json!({"kind": "opaque", "field": field, "opaque": opaque})
        }
    }
}

fn round_trip(signature: ThinkingSignature) -> Value {
    describe(&decode(&signature.encode()))
}

#[test]
fn round_trips_field() {
    assert_eq!(
        round_trip(ThinkingSignature::Field("reasoning_content".into())),
        json!({"kind": "field", "field": "reasoning_content"})
    );
}

#[test]
fn round_trips_details() {
    assert_eq!(
        round_trip(ThinkingSignature::Details(vec![encrypted()])),
        json!({"kind": "details", "details": [encrypted()]})
    );
}

#[test]
fn round_trips_opaque_with_field() {
    assert_eq!(
        round_trip(ThinkingSignature::Opaque {
            field: Some("reasoning_text".into()),
            opaque: "opaque-1".into()
        }),
        json!({"kind": "opaque", "field": "reasoning_text", "opaque": "opaque-1"})
    );
}

#[test]
fn round_trips_opaque_without_field() {
    assert_eq!(
        round_trip(ThinkingSignature::Opaque {
            field: None,
            opaque: "opaque-1".into()
        }),
        json!({"kind": "opaque", "field": null, "opaque": "opaque-1"})
    );
}

#[test]
fn reads_the_stored_formats() {
    assert_eq!(
        describe(&decode("reasoning")),
        json!({"kind": "field", "field": "reasoning"})
    );
    assert_eq!(
        describe(&decode(&json!([encrypted()]).to_string())),
        json!({"kind": "details", "details": [encrypted()]})
    );
    assert_eq!(
        describe(&decode(
            r#"{"field":"reasoning_text","reasoning_opaque":"o"}"#
        )),
        json!({"kind": "opaque", "field": "reasoning_text", "opaque": "o"})
    );
}

#[test]
fn decodes_as_no_replay_data() {
    for signature in [
        "",
        "anthropic-signature",
        "[]",
        "[not json",
        r#"[{"type":"unknown"}]"#,
        r#"{"reasoning_opaque":""}"#,
        r#"{"field":"content","reasoning_opaque":"o"}"#,
        "{not json",
    ] {
        assert!(decode(signature).is_none(), "{signature:?}");
    }
}

#[test]
fn reads_encrypted_details_stored_on_tool_calls_by_older_sessions() {
    use crate::api::openai_completions_reasoning::resolve_reasoning_replay;
    use crate::types::ToolCall;

    let call = |detail: Value| -> ToolCall {
        serde_json::from_value(json!({
            "type": "toolCall", "id": "call_1", "name": "read", "arguments": {},
            "thoughtSignature": detail.to_string(),
        }))
        .expect("tool call")
    };
    let valid = call(encrypted());
    let replay = resolve_reasoning_replay(&[], &[&valid]);
    assert_eq!(
        describe(&replay),
        json!({"kind": "details", "details": [encrypted()]})
    );
    let mut invalid_detail = encrypted();
    invalid_detail["id"] = json!("");
    let invalid = call(invalid_detail);
    assert!(resolve_reasoning_replay(&[], &[&invalid]).is_none());
}

fn merged(deltas: Vec<Value>) -> String {
    let mut details = ReasoningDetails::default();
    for delta in deltas {
        details.append(delta);
    }
    details.finish().encode()
}

fn text(text: &str, extra: Value) -> Value {
    let mut detail = json!({"type": "reasoning.text", "text": text});
    for (key, value) in extra.as_object().expect("extra") {
        detail[key] = value.clone();
    }
    detail
}

#[test]
fn keeps_a_real_value_that_spells_the_internal_undefined_marker() {
    assert_eq!(
        merged(vec![
            text("a", json!({"id": "\u{0}undefined"})),
            text("b", json!({"id": "other"})),
        ]),
        r#"[{"type":"reasoning.text","text":"ab","id":"\u0000undefined"}]"#
    );
    assert_eq!(
        merged(vec![
            text("a", json!({"signature": "\u{0}undefined"})),
            text("b", json!({"signature": "s"})),
        ]),
        r#"[{"type":"reasoning.text","text":"ab","signature":"\u0000undefined"}]"#
    );
}

#[test]
fn merges_late_filled_fields_in_the_order_the_original_inserts_them() {
    assert_eq!(
        merged(vec![
            text("a", json!({})),
            text("b", json!({})),
            text("c", json!({"id": "i1", "signature": "s1"}))
        ]),
        r#"[{"type":"reasoning.text","text":"abc","id":"i1","signature":"s1"}]"#
    );
    assert_eq!(
        merged(vec![
            text("a", json!({})),
            text("b", json!({"signature": "s1"})),
            text("c", json!({"id": "i1", "format": "f", "index": 0})),
        ]),
        r#"[{"type":"reasoning.text","text":"abc","signature":"s1","id":"i1","format":"f","index":0}]"#
    );
    assert_eq!(
        merged(vec![
            text("a", json!({"index": 0})),
            text("b", json!({"format": "f1"})),
            text("c", json!({"signature": "s", "id": "x"})),
        ]),
        r#"[{"type":"reasoning.text","text":"abc","index":0,"id":"x","format":"f1","signature":"s"}]"#
    );
    assert_eq!(
        merged(vec![
            json!({"type": "reasoning.summary", "summary": "a", "index": 0}),
            json!({"type": "reasoning.summary", "summary": "b"}),
            json!({"type": "reasoning.summary", "summary": "c", "format": "f", "id": "k"}),
        ]),
        r#"[{"type":"reasoning.summary","summary":"abc","index":0,"id":"k","format":"f"}]"#
    );
    assert_eq!(
        merged(vec![
            text("a", json!({"signature": "s0"})),
            text("b", json!({"id": "z"})),
            text("c", json!({"format": "g", "signature": "s9"})),
        ]),
        r#"[{"type":"reasoning.text","text":"abc","signature":"s0","id":"z","format":"g"}]"#
    );
}
