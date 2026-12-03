use pixy_mcp::result_schema::create_mcp_result_schema;
use serde_json::{Map, Value, json};

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

#[test]
fn declares_the_call_tool_result_with_any_structured_content_without_an_output_schema() {
    let schema = create_mcp_result_schema(None);
    let properties = schema["properties"].as_object().expect("properties");
    assert_eq!(
        properties.keys().map(String::as_str).collect::<Vec<_>>(),
        ["content", "structuredContent", "isError"]
    );
    assert_eq!(properties["structuredContent"], json!({}));
    assert_eq!(schema["required"], json!(["content"]));
    assert_eq!(schema["additionalProperties"], json!(true));
}

#[test]
fn moves_local_references_below_structured_content_keeping_data_and_remote_references() {
    let hit = json!({"type": "object", "properties": {"id": {"type": "string"}}});
    let mut hit_with_default = hit.clone();
    hit_with_default["default"] = json!({"$ref": "#/stays"});
    let schema = create_mcp_result_schema(Some(&object(json!({
        "type": "object",
        "properties": {
            "hits": {"type": "array", "items": {"$ref": "#/$defs/Hit"}},
            "children": {"type": "array", "items": {"$ref": "#"}},
            "default": {"$ref": "#/definitions/Hit"},
            "remote": {"$ref": "https://example.com/schema.json"},
        },
        "$defs": {"Hit": hit_with_default},
        "definitions": {"Hit": hit},
    }))));
    let moved = &schema["properties"]["structuredContent"];
    let at = "#/properties/structuredContent";
    assert_eq!(
        moved["properties"]["hits"],
        json!({"type": "array", "items": {"$ref": format!("{at}/$defs/Hit")}})
    );
    assert_eq!(
        moved["properties"]["children"],
        json!({"type": "array", "items": {"$ref": at}})
    );
    assert_eq!(
        moved["properties"]["default"],
        json!({"$ref": format!("{at}/definitions/Hit")})
    );
    assert_eq!(
        moved["properties"]["remote"],
        json!({"$ref": "https://example.com/schema.json"})
    );
    assert_eq!(moved["$defs"]["Hit"]["default"], json!({"$ref": "#/stays"}));
}
