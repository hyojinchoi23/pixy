use pixy_core::core::tools::edit::prepare_edit_arguments;
use serde_json::json;

#[test]
fn parses_edits_sent_as_a_json_string() {
    let prepared = prepare_edit_arguments(json!({
        "path": "a.txt",
        "edits": "[{\"oldText\":\"a\",\"newText\":\"b\"}]"
    }));

    assert_eq!(
        prepared,
        json!({"path": "a.txt", "edits": [{"oldText": "a", "newText": "b"}]})
    );
}

#[test]
fn wraps_a_single_edit_object_and_a_single_edit_json_string() {
    let object = prepare_edit_arguments(json!({
        "path": "a.txt",
        "edits": {"oldText": "a", "newText": "b"}
    }));
    let string = prepare_edit_arguments(json!({
        "path": "a.txt",
        "edits": "{\"oldText\":\"a\",\"newText\":\"b\"}"
    }));

    let expected = json!({"path": "a.txt", "edits": [{"oldText": "a", "newText": "b"}]});
    assert_eq!(object, expected);
    assert_eq!(string, expected);
}

#[test]
fn moves_legacy_top_level_edit_fields_into_edits_in_original_key_order() {
    let prepared = prepare_edit_arguments(json!({
        "path": "a.txt",
        "oldText": "a",
        "newText": "b",
        "edits": [{"oldText": "x", "newText": "y"}]
    }));

    assert_eq!(
        serde_json::to_string(&prepared).unwrap(),
        r#"{"path":"a.txt","edits":[{"oldText":"x","newText":"y"},{"oldText":"a","newText":"b"}]}"#
    );
    let appended = prepare_edit_arguments(json!({"path": "a.txt", "oldText": "a", "newText": "b"}));
    assert_eq!(
        serde_json::to_string(&appended).unwrap(),
        r#"{"path":"a.txt","edits":[{"oldText":"a","newText":"b"}]}"#
    );
}

#[test]
fn leaves_unrecognized_input_unchanged() {
    for input in [
        json!("text"),
        json!(null),
        json!([1]),
        json!({"path": "a.txt", "edits": "not json"}),
        json!({"path": "a.txt", "oldText": "a"}),
    ] {
        assert_eq!(prepare_edit_arguments(input.clone()), input);
    }
}
