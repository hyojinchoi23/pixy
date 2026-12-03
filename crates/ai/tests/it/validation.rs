use std::sync::Arc;

use pixy_ai::{
    types::{Tool, ToolCall},
    utils::validation::{ToolValidator, validate_tool_arguments, validate_tool_call},
};
use serde_json::{Value, json};

fn tool(name: &str, parameters: Value) -> Tool {
    serde_json::from_value(json!({"name": name, "description": "", "parameters": parameters}))
        .expect("tool")
}

fn call(name: &str, arguments: Value) -> ToolCall {
    serde_json::from_value(
        json!({"type": "toolCall", "id": "1", "name": name, "arguments": arguments}),
    )
    .expect("tool call")
}

fn outcome(name: &str, schema: &Value, arguments: &Value) -> String {
    match validate_tool_arguments(&tool(name, schema.clone()), &call(name, arguments.clone())) {
        Ok(value) => format!("ok {value}"),
        Err(error) => {
            let message = error.message;
            if message.starts_with("Validation failed") {
                format!(
                    "REJECT {}",
                    message.lines().nth(1).unwrap_or_default().trim()
                )
            } else {
                format!(
                    "THROW {}",
                    engine_neutral(message.lines().next().unwrap_or_default())
                )
            }
        }
    }
}

fn engine_neutral(line: &str) -> String {
    match line.strip_prefix("Invalid regular expression: /") {
        Some(rest) => match rest.rfind("/: ") {
            Some(end) => format!("Invalid regular expression: /{}", &rest[..end + 3]),
            None => line.into(),
        },
        None => line.into(),
    }
}

fn echo(schema: Value, value: Value) -> (Tool, ToolCall) {
    (
        tool(
            "echo",
            json!({"type": "object", "properties": {"value": schema}, "required": ["value"]}),
        ),
        call("echo", json!({"value": value})),
    )
}

fn fixture() -> Vec<Value> {
    let raw = include_str!("../fixtures/validation-probes.json")
        .replace("\\\\ud800", "\\ufffd")
        .replace("\\ud800", "\\ufffd");
    serde_json::from_str(&raw).expect("fixture")
}

fn check(prefix: &str, skip: &[&str]) {
    let mut seen = 0;
    let mut failures = Vec::new();
    for row in fixture() {
        let test = row["test"].as_str().expect("test");
        if !test.starts_with(prefix) || skip.iter().any(|name| test.contains(name)) {
            continue;
        }
        seen += 1;
        let actual = outcome(
            row["name"].as_str().expect("name"),
            &row["schema"],
            &row["args"],
        );
        let expected = row["result"].as_str().expect("result");
        let expected = match expected.strip_prefix("THROW ") {
            Some(line) => format!("THROW {}", engine_neutral(line)),
            None => expected.to_owned(),
        };
        if actual != expected {
            failures.push(format!(
                "{test}\n  expected {expected}\n  actual   {actual}"
            ));
        }
    }
    assert!(seen > 0, "{prefix}");
    assert!(
        failures.is_empty(),
        "{} of {seen} differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn reviewer_probes() {
    check("reviewer probes > ", &["bigint "]);
}

#[test]
fn reviewer_probes_sol() {
    check(
        "reviewer probes (Sol) > ",
        &[
            "keeps the validator of a schema object",
            "BigInt from a JSON string",
        ],
    );
}

#[test]
fn reviewer_probes_round_2() {
    check("reviewer probes (round 2) > ", &[]);
}

#[test]
fn coerces_serialized_plain_json_schemas() {
    let cases = [
        (json!({"type": "number"}), json!("42"), json!(42)),
        (json!({"type": "number"}), json!(true), json!(1)),
        (json!({"type": "number"}), json!(null), json!(0)),
        (json!({"type": "integer"}), json!("42"), json!(42)),
        (json!({"type": "boolean"}), json!("true"), json!(true)),
        (json!({"type": "boolean"}), json!("false"), json!(false)),
        (json!({"type": "boolean"}), json!(1), json!(true)),
        (json!({"type": "boolean"}), json!(0), json!(false)),
        (json!({"type": "string"}), json!(null), json!("null")),
        (json!({"type": "string"}), json!(true), json!("true")),
        (json!({"type": "null"}), json!(""), json!(null)),
        (json!({"type": "null"}), json!(0), json!(null)),
        (json!({"type": "null"}), json!(false), json!(null)),
        (
            json!({"type": ["number", "string"]}),
            json!("1"),
            json!("1"),
        ),
        (json!({"type": ["boolean", "number"]}), json!("1"), json!(1)),
        (json!({"type": "boolean"}), json!("1"), json!(true)),
        (json!({"type": "boolean"}), json!("0"), json!(false)),
        (json!({"type": "null"}), json!("null"), json!(null)),
        (json!({"type": "integer"}), json!("42.1"), json!(42)),
        (
            json!({"type": "array", "items": {"type": "number"}}),
            json!("7"),
            json!([7]),
        ),
    ];
    for (schema, input, expected) in cases {
        let (tool, call) = echo(schema.clone(), input.clone());
        let value = validate_tool_arguments(&tool, &call).expect("valid");
        assert_eq!(value, json!({"value": expected}), "{schema} {input}");
    }
}

#[test]
fn treats_null_as_omission_for_optional_non_nullable_properties() {
    let tool = tool(
        "echo",
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "number"},
                "nullable": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                "metadata": {"type": "object", "properties": {"enabled": {"type": "boolean"}}},
            },
            "required": ["path", "metadata"],
        }),
    );
    let call = call(
        "echo",
        json!({"path": "file.txt", "offset": null, "nullable": null, "metadata": {"enabled": null}}),
    );
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"path": "file.txt", "nullable": null, "metadata": {}})
    );
}

#[test]
fn preserves_optional_nulls_whose_referenced_schema_is_nullable() {
    let tool = tool(
        "echo",
        json!({
            "type": "object",
            "properties": {"value": {"$ref": "#/$defs/value"}},
            "$defs": {"value": {"anyOf": [{"type": "number"}, {"type": "null"}]}},
        }),
    );
    let call = call("echo", json!({"value": null}));
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"value": null})
    );
}

#[test]
fn preserves_a_value_that_already_matches_a_nullable_union_arm() {
    let tool = tool(
        "echo",
        json!({
            "type": "object",
            "properties": {"value": {"anyOf": [{"type": "number"}, {"type": "null"}]}},
            "required": ["value"],
        }),
    );
    let call = call("echo", json!({"value": null}));
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"value": null})
    );
}

#[test]
fn preserves_a_value_that_already_matches_a_one_of_nullable_union_arm() {
    let (tool, call) = echo(
        json!({"oneOf": [{"type": "number"}, {"type": "null"}]}),
        json!(null),
    );
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"value": null})
    );
}

#[test]
fn still_coerces_nullable_unions_when_the_original_value_does_not_match_any_arm() {
    let (tool, call) = echo(
        json!({"anyOf": [{"type": "number"}, {"type": "null"}]}),
        json!("42"),
    );
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"value": 42})
    );
}

#[test]
fn accepts_null_for_nullable_array_schemas_with_items() {
    let (tool, call) = echo(
        json!({"type": ["array", "null"], "items": {"type": "string"}}),
        json!(null),
    );
    assert_eq!(
        validate_tool_arguments(&tool, &call).expect("valid"),
        json!({"value": null})
    );
}

#[test]
fn rejects_invalid_coercions_for_serialized_plain_json_schemas() {
    for (schema, input) in [
        (json!({"type": "boolean"}), json!("yes")),
        (json!({"type": "number"}), json!("abc")),
        (json!({"type": "null"}), json!("nil")),
        (json!({"type": "integer"}), json!("4x")),
    ] {
        let (tool, call) = echo(schema, input);
        let error = validate_tool_arguments(&tool, &call).expect_err("invalid");
        assert!(
            error.message.contains("Validation failed"),
            "{}",
            error.message
        );
    }
}

#[test]
fn lists_schema_errors_then_the_arguments_it_received() {
    let (tool, call) = echo(json!({"type": "number"}), json!("many"));
    let error = validate_tool_arguments(&tool, &call).expect_err("invalid");
    assert!(
        error.message.contains(
            "Validation failed for tool \"echo\":\n  - value: expected number, got string\n\nReceived arguments:\n{\n  \"value\": \"many\"\n}"
        ),
        "{}",
        error.message
    );
}

#[test]
fn reports_a_missing_required_property_at_the_property() {
    let (tool, mut call) = echo(json!({"type": "string"}), json!("x"));
    call.arguments = json!({});
    let error = validate_tool_arguments(&tool, &call).expect_err("invalid");
    assert!(
        error.message.contains("  - value: missing"),
        "{}",
        error.message
    );
}

#[test]
fn returns_a_copy_of_the_arguments_also_when_nothing_is_coerced() {
    let (tool, call) = echo(json!({"type": "string"}), json!("x"));
    let mut value = validate_tool_arguments(&tool, &call).expect("valid");
    assert_eq!(value, json!({"value": "x"}));
    value["value"] = json!("changed");
    assert_eq!(call.arguments, json!({"value": "x"}));
}

#[test]
fn reports_malformed_arguments_json_instead_of_validating_empty_arguments() {
    let tool = tool(
        "echo",
        json!({"type": "object", "properties": {"value": {"type": "string"}}}),
    );
    let mut call = call("echo", json!({}));
    call.arguments_error = Some("Unexpected token".into());
    let error = validate_tool_arguments(&tool, &call).expect_err("invalid");
    assert_eq!(
        error.message,
        "Invalid arguments for tool \"echo\": Unexpected token"
    );
}

#[test]
fn finds_a_tool_by_name_and_reports_an_unknown_one() {
    let tools = vec![ToolValidator::new(Arc::new(tool(
        "echo",
        json!({"type": "object", "properties": {}}),
    )))];
    assert_eq!(
        validate_tool_call(&tools, &call("echo", json!({}))).expect("valid"),
        json!({})
    );
    let error = validate_tool_call(&tools, &call("missing", json!({}))).expect_err("missing");
    assert_eq!(error.message, "Tool \"missing\" not found");
}
