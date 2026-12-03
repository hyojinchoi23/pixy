//! The output schema of an MCP tool for programs that call it: the whole `CallToolResult`, with the tool's own output
//! schema as `structuredContent`.

use serde_json::{Map, Value, json};

const SCHEMA_DATA_KEYWORDS: [&str; 4] = ["const", "enum", "default", "examples"];
const SCHEMA_MAP_KEYWORDS: [&str; 6] = [
    "properties",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
    "$defs",
    "definitions",
];

fn content_block_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "type": { "enum": ["text", "image", "audio", "resource_link", "resource"] },
            "text": { "type": "string" },
            "data": { "type": "string" },
            "mimeType": { "type": "string" },
        },
        "required": ["type"],
        "additionalProperties": true,
    })
}

/// Output schema of an MCP tool: the `CallToolResult` programs receive (without `_meta`, which callers drop), with the
/// tool's own output schema as `structuredContent`. Without one, structured content may be any JSON value.
pub fn create_mcp_result_schema(
    structured_content_schema: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let structured = structured_content_schema.map_or_else(
        || Value::Object(Map::new()),
        |schema| {
            relocate_schema(
                &Value::Object(schema.clone()),
                "#/properties/structuredContent",
            )
        },
    );
    let Value::Object(schema) = json!({
        "type": "object",
        "properties": {
            "content": { "type": "array", "items": content_block_schema() },
            "structuredContent": structured,
            "isError": { "type": "boolean" },
        },
        "required": ["content"],
        "additionalProperties": true,
    }) else {
        return Map::new();
    };
    schema
}

/// `schema` as a subschema at the JSON pointer `pointer` (`#/properties/structuredContent`) of
/// another schema: its local references (`#`, `#/$defs/Item`) are rewritten to point below
/// `pointer`, so they resolve to the same subschemas as before.
fn relocate_schema(schema: &Value, pointer: &str) -> Value {
    match schema {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| relocate_schema(item, pointer))
                .collect(),
        ),
        Value::Object(object) => {
            let mut relocated = Map::new();
            for (key, value) in object {
                let moved = match value {
                    Value::String(reference)
                        if key == "$ref" && (reference == "#" || reference.starts_with("#/")) =>
                    {
                        Value::String(format!("{pointer}{}", &reference[1..]))
                    }
                    _ if SCHEMA_DATA_KEYWORDS.contains(&key.as_str()) => value.clone(),
                    Value::Object(names) if SCHEMA_MAP_KEYWORDS.contains(&key.as_str()) => {
                        Value::Object(
                            names
                                .iter()
                                .map(|(name, subschema)| {
                                    (name.clone(), relocate_schema(subschema, pointer))
                                })
                                .collect(),
                        )
                    }
                    _ => relocate_schema(value, pointer),
                };
                relocated.insert(key.clone(), moved);
            }
            Value::Object(relocated)
        }
        other => other.clone(),
    }
}
