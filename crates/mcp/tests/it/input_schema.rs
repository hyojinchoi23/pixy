use pixy_mcp::input_schema::normalize_mcp_input_schema;
use serde_json::{Map, Value, json};

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

#[test]
fn adds_type_object_and_empty_properties_when_missing() {
    assert_eq!(
        Value::Object(normalize_mcp_input_schema(&object(json!({})))),
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        Value::Object(normalize_mcp_input_schema(&object(
            json!({"type": "object"})
        ))),
        json!({"type": "object", "properties": {}})
    );
}

#[test]
fn keeps_the_schemas_own_keywords() {
    let schema = json!({
        "type": "object",
        "properties": {"query": {"type": "string"}},
        "required": ["query"],
        "additionalProperties": false,
    });
    assert_eq!(
        Value::Object(normalize_mcp_input_schema(&object(schema.clone()))),
        schema
    );
    assert_eq!(
        Value::Object(normalize_mcp_input_schema(&object(
            json!({"properties": {"a": {}}, "$defs": {"x": {}}})
        ))),
        json!({"type": "object", "properties": {"a": {}}, "$defs": {"x": {}}})
    );
}
