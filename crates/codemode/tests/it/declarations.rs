use pixy_codemode::{
    CodemodeTool, RenderDeclarationsOptions, RenderSignatureOptions, SchemaToTypeOptions, ToolView,
    render_declarations, render_tool_sample, render_tool_signature, resolve_schema_ref,
    schema_to_type, tool_view,
};
use serde_json::{Value, json};

fn type_of(schema: Value) -> String {
    schema_to_type(&schema, &SchemaToTypeOptions::default())
}

fn execute_tool(name: &str) -> CodemodeTool {
    CodemodeTool::sync(name, |_| Ok(None))
}

#[test]
fn renders_primitives_literals_and_unions() {
    assert_eq!(type_of(json!({ "type": "string" })), "string");
    assert_eq!(type_of(json!({ "type": "integer" })), "number");
    assert_eq!(
        type_of(json!({ "type": ["string", "null"] })),
        "string | null"
    );
    assert_eq!(type_of(json!({ "const": "a" })), "\"a\"");
    assert_eq!(
        type_of(json!({ "enum": ["a", 1, null] })),
        "\"a\" | 1 | null"
    );
    assert_eq!(
        type_of(json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] })),
        "string | number"
    );
    assert_eq!(
        type_of(json!({ "anyOf": [{ "type": "string" }, {}] })),
        "unknown"
    );
    assert_eq!(
        type_of(
            json!({ "allOf": [{ "anyOf": [{ "type": "string" }, { "type": "number" }] }, { "const": 1 }] })
        ),
        "(string | number) & 1"
    );
    assert_eq!(type_of(json!({ "$ref": "#/defs/x" })), "unknown");
    assert_eq!(type_of(json!(true)), "unknown");
    assert_eq!(type_of(json!(false)), "never");
}

#[test]
fn preserves_intersection_parentheses_and_union_deduplication() {
    assert_eq!(
        type_of(json!({ "allOf": [
            { "anyOf": [true, { "type": "string" }] },
            { "const": "a | b" },
            { "type": "array", "items": { "type": ["string", "number"] } },
            { "properties": { "n": { "type": "number", "description": "| note" } } },
        ] })),
        "(\"a | b\") & (Array<string | number>) & ({\n  // | note\n  n?: number;\n})"
    );
    assert_eq!(
        type_of(json!({ "oneOf": [
            { "anyOf": [{ "type": "string" }, { "type": "number" }] },
            { "type": ["string", "number"] },
        ] })),
        "string | number"
    );
}

#[test]
fn renders_objects_on_one_line_with_sorted_properties() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": { "city": { "type": "string" }, "max-lines": { "type": "number" } },
            "required": ["city"],
            "additionalProperties": false
        })),
        "{ city: string; \"max-lines\"?: number; }"
    );
    assert_eq!(
        type_of(json!({ "type": "object", "additionalProperties": { "type": "number" } })),
        "{ [key: string]: number; }"
    );
    assert_eq!(
        type_of(json!({ "type": "object" })),
        "{ [key: string]: unknown; }"
    );
    assert_eq!(
        type_of(json!({ "type": "object", "properties": {}, "additionalProperties": false })),
        "{}"
    );
}

#[test]
fn puts_property_descriptions_on_comment_lines() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "weather": {
                    "type": "array",
                    "description": "look up weather for a given list of locations",
                    "items": { "type": "object", "properties": { "location": { "type": "string" } }, "required": ["location"] }
                }
            },
            "required": ["weather"]
        })),
        "{\n  // look up weather for a given list of locations\n  weather: Array<{ location: string; }>;\n}"
    );
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "outer": {
                    "type": "object",
                    "description": "Outer",
                    "properties": { "inner": { "type": "string", "description": "Inner" } }
                }
            }
        })),
        "{\n  // Outer\n  outer?: {\n    // Inner\n    inner?: string;\n  };\n}"
    );
}

#[test]
fn puts_constraints_the_type_cannot_express_on_property_comment_lines() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "timeoutMs": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 30000,
                    "default": 0,
                    "description": "Wait in milliseconds."
                },
                "id": { "type": "string", "pattern": "^[a-z]+$", "maxLength": 8 },
                "tags": { "type": "array", "items": { "type": "string" }, "maxItems": 5, "uniqueItems": true, "deprecated": true },
                "name": { "type": "string" }
            },
            "required": ["id"]
        })),
        [
            "{",
            "  // @maxLength 8 @pattern ^[a-z]+$",
            "  id: string;",
            "  name?: string;",
            "  // @maxItems 5 @uniqueItems @deprecated",
            "  tags?: Array<string>;",
            "  // Wait in milliseconds.",
            "  // @integer @minimum 0 @maximum 30000 @default 0",
            "  timeoutMs?: number;",
            "}",
        ]
        .join("\n")
    );
}

#[test]
fn reads_constraints_of_optional_fields_from_the_non_null_branch() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "limit": {
                    "anyOf": [{ "type": "integer", "minimum": 1, "maximum": 100 }, { "type": "null" }],
                    "default": null,
                    "title": "Limit"
                }
            }
        })),
        "{\n  // @integer @minimum 1 @maximum 100\n  limit?: number | null;\n}"
    );
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "n": {
                    "anyOf": [{ "type": "integer", "minimum": 10, "maximum": 50, "format": "int32" }, { "type": "null" }],
                    "minimum": 0,
                    "maximum": 20,
                    "format": "port"
                }
            }
        })),
        "{\n  // @integer @minimum 10 @maximum 20 @format port @format int32\n  n?: number | null;\n}"
    );
}

#[test]
fn reads_draft_04_boolean_exclusive_bounds() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "n": { "type": "integer", "minimum": 0, "exclusiveMinimum": true, "maximum": 10, "exclusiveMaximum": false },
                "m": { "anyOf": [{ "type": "number", "maximum": 5, "exclusiveMaximum": true }, { "type": "null" }], "maximum": 8 }
            }
        })),
        [
            "{",
            "  // @maximum 8 @exclusiveMaximum 5",
            "  m?: number | null;",
            "  // @integer @exclusiveMinimum 0 @maximum 10",
            "  n?: number;",
            "}",
        ]
        .join("\n")
    );
}

#[test]
fn leaves_out_long_tags_and_escapes_line_terminators() {
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": { "config": { "type": "object", "default": { "text": "x".repeat(100) } } }
        })),
        "{ config?: { [key: string]: unknown; }; }"
    );
    assert_eq!(
        type_of(json!({
            "type": "object",
            "properties": {
                "sep": { "type": "string", "pattern": "^[\r\n\u{2028}\u{2029}]$", "default": "\u{2028}", "description": "a\u{2028}b" }
            }
        })),
        [
            "{",
            "  // a",
            "  // b",
            "  // @pattern ^[\\u000d\\u000a\\u2028\\u2029]$ @default \"\\u2028\"",
            "  sep?: string;",
            "}",
        ]
        .join("\n")
    );
}

#[test]
fn drops_constraint_tags_before_rendering_a_type_over_the_budget_as_unknown() {
    let schema =
        json!({ "type": "object", "properties": { "n": { "type": "integer", "minimum": 1 } } });
    assert_eq!(
        schema_to_type(&schema, &SchemaToTypeOptions::default()),
        "{\n  // @integer @minimum 1\n  n?: number;\n}"
    );
    assert_eq!(
        schema_to_type(
            &schema,
            &SchemaToTypeOptions {
                max_chars: Some(20)
            }
        ),
        "{ n?: number; }"
    );
    assert_eq!(
        schema_to_type(
            &schema,
            &SchemaToTypeOptions {
                max_chars: Some(10)
            }
        ),
        "unknown"
    );
}

#[test]
fn resolves_local_references_and_stops_at_recursive_ones() {
    let schema = json!({
        "type": "object",
        "properties": {
            "item": { "$ref": "#/$defs/Item" },
            "legacy": { "$ref": "#/definitions/Legacy" },
            "remote": { "$ref": "https://example.com/schema.json" }
        },
        "required": ["item"],
        "$defs": {
            "Item": {
                "type": "object",
                "properties": { "id": { "type": "string" }, "parent": { "$ref": "#/$defs/Item" } },
                "required": ["id"]
            }
        },
        "definitions": { "Legacy": { "enum": ["a", "b"] } }
    });
    assert_eq!(
        type_of(schema),
        "{ item: { id: string; parent?: unknown; }; legacy?: \"a\" | \"b\"; remote?: unknown; }"
    );
}

#[test]
fn renders_arrays_and_tuples() {
    assert_eq!(
        type_of(json!({ "type": "array", "items": { "type": "string" } })),
        "Array<string>"
    );
    assert_eq!(
        type_of(
            json!({ "type": "array", "prefixItems": [{ "type": "string" }, { "type": "number" }] })
        ),
        "[string, number]"
    );
    assert_eq!(type_of(json!({ "type": "array" })), "unknown[]");
}

#[test]
fn renders_types_over_the_budget_as_unknown() {
    let mut properties = serde_json::Map::new();
    for index in 0..50 {
        properties.insert(format!("field{index}"), json!({ "type": "string" }));
    }
    let schema = json!({ "type": "object", "properties": properties });
    assert_eq!(
        schema_to_type(
            &schema,
            &SchemaToTypeOptions {
                max_chars: Some(100)
            }
        ),
        "unknown"
    );
    assert!(type_of(schema).contains("field49?: string;"));
}

#[test]
fn resolves_local_references_with_escaped_segments() {
    let item = json!({ "type": "string" });
    let root = json!({ "$defs": { "item": item, "a/b": item, "c~d": item, "e f": item } });
    assert_eq!(resolve_schema_ref("#", &root), Some(root.clone()));
    assert_eq!(
        resolve_schema_ref("#/$defs/item", &root),
        Some(item.clone())
    );
    assert_eq!(
        resolve_schema_ref("#/$defs/a~1b", &root),
        Some(item.clone())
    );
    assert_eq!(
        resolve_schema_ref("#/$defs/c~0d", &root),
        Some(item.clone())
    );
    assert_eq!(resolve_schema_ref("#/$defs/e%20f", &root), Some(item));
}

#[test]
fn resolve_returns_none_for_remote_missing_and_malformed_references() {
    let root = json!({ "$defs": { "item": { "type": "string" } } });
    assert_eq!(resolve_schema_ref("other.json#/$defs/item", &root), None);
    assert_eq!(resolve_schema_ref("#/$defs/missing", &root), None);
    assert_eq!(resolve_schema_ref("#/$defs/%E0%A4%A", &root), None);
}

fn view<'a>(name: &'a str, input: Option<&'a Value>, output: Option<&'a Value>) -> ToolView<'a> {
    ToolView {
        name,
        description: None,
        input_schema: input,
        output_schema: output,
    }
}

#[test]
fn renders_signatures_with_normalized_identifiers() {
    let input = json!({
        "type": "object",
        "properties": { "city": { "type": "string" } },
        "required": ["city"],
        "additionalProperties": false
    });
    let output = json!({ "type": "object", "properties": { "ok": { "type": "boolean" } }, "required": ["ok"] });
    assert_eq!(
        render_tool_signature(
            &view("hidden-dynamic-tool", Some(&input), Some(&output)),
            &RenderSignatureOptions::default()
        ),
        "hidden_dynamic_tool(args: { city: string; }): Promise<{ ok: boolean; }>;"
    );
    assert_eq!(
        render_tool_signature(
            &view("free", None, None),
            &RenderSignatureOptions::default()
        ),
        "free(args: unknown): Promise<unknown>;"
    );
}

#[test]
fn renders_output_schemas_shaped_like_an_mcp_call_tool_result_as_plain_types() {
    let output = json!({
        "type": "object",
        "properties": {
            "content": { "type": "array", "items": { "type": "object" } },
            "isError": { "type": "boolean" },
            "_meta": { "type": "object" }
        },
        "required": ["content"]
    });
    let input = json!({ "type": "object", "properties": {} });
    assert_eq!(
        render_tool_signature(
            &view("plain", Some(&input), Some(&output)),
            &RenderSignatureOptions::default()
        ),
        "plain(args: { [key: string]: unknown; }): Promise<{ _meta?: { [key: string]: unknown; }; content: Array<{ [key: string]: unknown; }>; isError?: boolean; }>;"
    );
}

#[test]
fn renders_the_per_tool_sample() {
    let input = json!({ "type": "string" });
    let tool = ToolView {
        name: "foo",
        description: Some("bar"),
        input_schema: Some(&input),
        output_schema: None,
    };
    assert_eq!(
        render_tool_sample(&tool, &RenderSignatureOptions::default()),
        "bar\n\ncodemode tool declaration:\n```ts\ndeclare const tools: { foo(args: string): Promise<unknown>; };\n```"
    );
}

#[test]
fn renders_tools_and_globals() {
    let text = render_declarations(&RenderDeclarationsOptions {
        tools: vec![
            execute_tool("read")
                .with_description("Read a file.\nSecond line.")
                .with_input_schema(json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }))
                .with_output_schema(json!({ "type": "string" })),
            execute_tool("remote-api"),
        ],
        globals: vec![
            execute_tool("attach")
                .with_description("Attach it.")
                .with_input_schema(json!({ "type": "string" })),
        ],
    });
    assert_eq!(
        text,
        [
            "declare const tools: {",
            "  /**",
            "   * Read a file.",
            "   * Second line.",
            "   */",
            "  read(args: { path: string; }): Promise<string>;",
            "  remote_api(args: unknown): Promise<unknown>;",
            "};",
            "",
            "/** Attach it. */",
            "declare function attach(args: string): Promise<unknown>;",
        ]
        .join("\n")
    );
}

#[test]
fn renders_namespaced_globals_and_explicit_signatures() {
    let text = render_declarations(&RenderDeclarationsOptions {
        tools: Vec::new(),
        globals: vec![
            execute_tool("models.list")
                .with_description("List models.")
                .with_signature("(type: string): Promise<string[]>"),
            execute_tool("models.get").with_input_schema(json!({ "type": "string" })),
            execute_tool("plain").with_signature("(): void"),
        ],
    });
    assert_eq!(
        text,
        [
            "declare function plain(): void;",
            "",
            "declare const models: {",
            "  /** List models. */",
            "  list(type: string): Promise<string[]>;",
            "  get(args: string): Promise<unknown>;",
            "};",
        ]
        .join("\n")
    );
}

#[test]
fn escapes_comment_terminators_in_descriptions() {
    let tool = execute_tool("x").with_description("a */ b");
    let text = render_declarations(&RenderDeclarationsOptions {
        tools: vec![tool.clone()],
        globals: Vec::new(),
    });
    assert!(text.contains("/** a *\\/ b */"), "{text}");
    assert_eq!(tool_view(&tool).name, "x");
}
