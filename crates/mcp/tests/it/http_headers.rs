use pixy_mcp::protocol::http_headers::{
    ToolHeaderBinding, ToolHeaderBindings, encode_header_value, standard_request_headers,
    tool_header_bindings, tool_param_headers,
};
use serde_json::{Map, Value, json};

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

fn binding(path: &[&str], header: &str) -> ToolHeaderBinding {
    ToolHeaderBinding {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        header: header.to_owned(),
    }
}

fn headers_of(headers: indexmap::IndexMap<String, String>) -> Vec<(String, String)> {
    headers.into_iter().collect()
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

#[test]
fn encodes_header_values_as_the_spec_examples_do() {
    let cases = [
        ("us-west1", "us-west1"),
        ("us west 1", "us west 1"),
        ("", ""),
        ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
        (" padded ", "=?base64?IHBhZGRlZCA=?="),
        ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
        ("\tindented", "=?base64?CWluZGVudGVk?="),
        ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
    ];
    for (value, encoded) in cases {
        assert_eq!(encode_header_value(value), encoded, "{value:?}");
    }
}

#[test]
fn names_the_method_and_the_tool_prompt_or_resource_where_the_method_has_one() {
    assert_eq!(
        headers_of(standard_request_headers("tools/list", Some(&json!({})))),
        vec![pair("Mcp-Method", "tools/list")]
    );
    assert_eq!(
        headers_of(standard_request_headers(
            "tools/call",
            Some(&json!({"name": "my-tool"}))
        )),
        vec![
            pair("Mcp-Method", "tools/call"),
            pair("Mcp-Name", "my-tool")
        ]
    );
    assert_eq!(
        headers_of(standard_request_headers(
            "prompts/get",
            Some(&json!({"name": "greet"}))
        )),
        vec![pair("Mcp-Method", "prompts/get"), pair("Mcp-Name", "greet")]
    );
    assert_eq!(
        headers_of(standard_request_headers(
            "resources/read",
            Some(&json!({"uri": "file:///a%20b.txt"}))
        )),
        vec![
            pair("Mcp-Method", "resources/read"),
            pair("Mcp-Name", "file:///a%20b.txt")
        ]
    );
    assert_eq!(
        standard_request_headers("tools/call", Some(&json!({"name": "café"})))["Mcp-Name"],
        "=?base64?Y2Fmw6k=?="
    );
}

#[test]
fn collects_annotations_reached_through_properties_including_nested_objects() {
    let schema = object(json!({
        "type": "object",
        "properties": {
            "region": {"type": "string", "x-mcp-header": "Region"},
            "options": {
                "type": "object",
                "properties": {"verbose": {"type": ["boolean", "null"], "x-mcp-header": "Verbose"}},
            },
            "count": {"type": "integer", "x-mcp-header": "Count"},
            "query": {"type": "string"},
        },
    }));
    assert_eq!(
        tool_header_bindings(&schema),
        ToolHeaderBindings::Valid {
            bindings: vec![
                binding(&["region"], "Region"),
                binding(&["options", "verbose"], "Verbose"),
                binding(&["count"], "Count"),
            ]
        }
    );
}

#[test]
fn ignores_the_key_in_instance_data() {
    let schema = object(json!({
        "type": "object",
        "properties": {"config": {"type": "object", "default": {"x-mcp-header": "nope"}}},
    }));
    assert_eq!(
        tool_header_bindings(&schema),
        ToolHeaderBindings::Valid { bindings: vec![] }
    );
}

#[test]
fn rejects_invalid_annotations() {
    let cases = [
        (
            "empty",
            json!({"value": {"type": "string", "x-mcp-header": ""}}),
        ),
        (
            "object",
            json!({"data": {"type": "object", "x-mcp-header": "Data"}}),
        ),
        (
            "array",
            json!({"items": {"type": "array", "items": {"type": "string"}, "x-mcp-header": "Items"}}),
        ),
        (
            "null",
            json!({"nil": {"type": "null", "x-mcp-header": "Nil"}}),
        ),
        (
            "number",
            json!({"ratio": {"type": "number", "x-mcp-header": "Ratio"}}),
        ),
        ("untyped", json!({"value": {"x-mcp-header": "Value"}})),
        (
            "duplicate",
            json!({
                "field1": {"type": "string", "x-mcp-header": "Region"},
                "field2": {"type": "string", "x-mcp-header": "Region"},
            }),
        ),
        (
            "duplicate ignoring case",
            json!({
                "field1": {"type": "string", "x-mcp-header": "MyField"},
                "field2": {"type": "string", "x-mcp-header": "myfield"},
            }),
        ),
        (
            "space",
            json!({"value": {"type": "string", "x-mcp-header": "My Region"}}),
        ),
        (
            "colon",
            json!({"value": {"type": "string", "x-mcp-header": "Region:Primary"}}),
        ),
        (
            "non-ASCII",
            json!({"value": {"type": "string", "x-mcp-header": "Région"}}),
        ),
        (
            "control character",
            json!({"value": {"type": "string", "x-mcp-header": "Region\t1"}}),
        ),
        (
            "array items",
            json!({"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Item"}}}),
        ),
        (
            "composition",
            json!({"value": {"anyOf": [{"type": "string", "x-mcp-header": "Value"}]}}),
        ),
    ];
    for (name, properties) in cases {
        let schema = object(json!({"type": "object", "properties": properties}));
        assert!(
            matches!(
                tool_header_bindings(&schema),
                ToolHeaderBindings::Invalid { .. }
            ),
            "{name}"
        );
    }
}

#[test]
fn rejects_annotations_in_definitions_and_on_the_root() {
    let definitions = object(
        json!({"type": "object", "$defs": {"id": {"type": "string", "x-mcp-header": "Id"}}}),
    );
    assert!(matches!(
        tool_header_bindings(&definitions),
        ToolHeaderBindings::Invalid { .. }
    ));
    let root = object(json!({"type": "object", "x-mcp-header": "Root"}));
    assert!(matches!(
        tool_header_bindings(&root),
        ToolHeaderBindings::Invalid { .. }
    ));
}

fn param_bindings() -> Vec<ToolHeaderBinding> {
    vec![
        binding(&["region"], "Region"),
        binding(&["priority"], "Priority"),
        binding(&["verbose"], "Verbose"),
        binding(&["options", "mode"], "Mode"),
    ]
}

#[test]
fn mirrors_strings_integers_and_booleans_encoding_unsafe_strings() {
    let args = object(
        json!({"region": " us-west1", "priority": 42, "verbose": false, "options": {"mode": "fast"}}),
    );
    assert_eq!(
        headers_of(tool_param_headers(&param_bindings(), Some(&args))),
        vec![
            pair("Mcp-Param-Region", "=?base64?IHVzLXdlc3Qx?="),
            pair("Mcp-Param-Priority", "42"),
            pair("Mcp-Param-Verbose", "false"),
            pair("Mcp-Param-Mode", "fast"),
        ]
    );
}

#[test]
fn omits_absent_null_and_non_primitive_values() {
    let args = object(json!({"region": null, "priority": 1.5, "options": "flat"}));
    assert!(tool_param_headers(&param_bindings(), Some(&args)).is_empty());
    assert!(tool_param_headers(&param_bindings(), None).is_empty());
}
