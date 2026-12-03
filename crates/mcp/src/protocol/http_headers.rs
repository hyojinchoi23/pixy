//! HTTP headers that MCP 2026-07-28 mirrors from the request body: `Mcp-Method`, `Mcp-Name`, and
//! `Mcp-Param-*` for tool arguments a tool's input schema marks with `x-mcp-header`.

use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::js::js_trim;

/// One tool argument mirrored into a header: the `properties` path to it and the header name part.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolHeaderBinding {
    pub path: Vec<String>,
    pub header: String,
}

/// A tool's header bindings, or why its `x-mcp-header` annotations are invalid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolHeaderBindings {
    Valid { bindings: Vec<ToolHeaderBinding> },
    Invalid { reason: String },
}

const HEADER_ANNOTATION: &str = "x-mcp-header";
const MAX_SCHEMA_DEPTH: usize = 64;
const DATA_KEYWORDS: [&str; 4] = ["const", "default", "enum", "examples"];
const PRIMITIVE_TYPES: [&str; 3] = ["string", "integer", "boolean"];

fn is_base64_sentinel(value: &str) -> bool {
    value.len() >= 11 && value.starts_with("=?base64?") && value.ends_with("?=")
}

fn is_header_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// A header value for `value`: as is when it is plain ASCII without leading or trailing whitespace,
/// otherwise Base64 of its UTF-8 in the `=?base64?…?=` form. Values that look like that form are
/// encoded too, so they are not mistaken for it.
pub fn encode_header_value(value: &str) -> String {
    let plain = value == js_trim(value)
        && !is_base64_sentinel(value)
        && value.chars().all(|c| ('\u{20}'..='\u{7e}').contains(&c));
    if plain {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", STANDARD.encode(value.as_bytes()))
    }
}

/// `Mcp-Method`, and `Mcp-Name` for the methods that name a tool, prompt, or resource.
pub fn standard_request_headers(method: &str, params: Option<&Value>) -> IndexMap<String, String> {
    let mut headers = IndexMap::new();
    headers.insert("Mcp-Method".to_owned(), method.to_owned());
    let key = match method {
        "resources/read" => Some("uri"),
        "tools/call" | "prompts/get" => Some("name"),
        _ => None,
    };
    if let Some(name) = key
        .and_then(|key| params.and_then(|params| params.get(key)))
        .and_then(Value::as_str)
    {
        headers.insert("Mcp-Name".to_owned(), encode_header_value(name));
    }
    headers
}

struct Visitor {
    bindings: Vec<ToolHeaderBinding>,
    seen: HashSet<String>,
    problem: Option<String>,
}

impl Visitor {
    fn visit(&mut self, schema: &Value, path: Option<&[String]>, depth: usize) {
        if self.problem.is_some() || depth > MAX_SCHEMA_DEPTH {
            return;
        }
        if let Value::Array(items) = schema {
            for item in items {
                self.visit(item, None, depth + 1);
            }
            return;
        }
        let Value::Object(object) = schema else {
            return;
        };
        if object.contains_key(HEADER_ANNOTATION) {
            let Some(path) = path else {
                self.problem = Some(format!("{HEADER_ANNOTATION} outside of nested properties"));
                return;
            };
            match read_annotation(object, &self.seen) {
                Err(reason) => {
                    self.problem = Some(reason);
                    return;
                }
                Ok(header) => {
                    self.seen.insert(header.to_lowercase());
                    self.bindings.push(ToolHeaderBinding {
                        path: path.to_vec(),
                        header,
                    });
                }
            }
        }
        for (key, value) in object {
            if key == "properties"
                && let (Some(path), Value::Object(properties)) = (path, value)
            {
                for (name, property) in properties {
                    let mut nested = path.to_vec();
                    nested.push(name.clone());
                    self.visit(property, Some(&nested), depth + 1);
                }
            } else if key != HEADER_ANNOTATION && !DATA_KEYWORDS.contains(&key.as_str()) {
                self.visit(value, None, depth + 1);
            }
        }
    }
}

/// The arguments a tool mirrors into headers (wire input). Annotations are valid only on `string`,
/// `integer`, and `boolean` properties reached from the schema root through `properties` alone, with
/// non-empty token names that are unique ignoring case. Clients on HTTP exclude tools with an invalid
/// annotation.
pub fn tool_header_bindings(input_schema: &Map<String, Value>) -> ToolHeaderBindings {
    let mut visitor = Visitor {
        bindings: Vec::new(),
        seen: HashSet::new(),
        problem: None,
    };
    if let Some(Value::Object(properties)) = input_schema.get("properties") {
        for (name, property) in properties {
            visitor.visit(property, Some(std::slice::from_ref(name)), 1);
        }
    }
    for (key, value) in input_schema {
        if key == HEADER_ANNOTATION {
            if visitor.problem.is_none() {
                visitor.problem = Some(format!("{HEADER_ANNOTATION} on the schema root"));
            }
        } else if key != "properties" && !DATA_KEYWORDS.contains(&key.as_str()) {
            visitor.visit(value, None, 1);
        }
    }
    match visitor.problem {
        Some(reason) => ToolHeaderBindings::Invalid { reason },
        None => ToolHeaderBindings::Valid {
            bindings: visitor.bindings,
        },
    }
}

fn read_annotation(schema: &Map<String, Value>, seen: &HashSet<String>) -> Result<String, String> {
    let invalid = |reason: String| Err(format!("{HEADER_ANNOTATION} {reason}"));
    let header = match schema.get(HEADER_ANNOTATION) {
        Some(Value::String(header)) if !header.is_empty() => header.clone(),
        _ => return invalid("must be a non-empty string".into()),
    };
    if !is_header_token(&header) {
        return invalid(format!("\"{header}\" is not a valid header name"));
    }
    if seen.contains(&header.to_lowercase()) {
        return invalid(format!("\"{header}\" is not unique"));
    }
    let types: Vec<Option<&Value>> = match schema.get("type") {
        Some(Value::Array(types)) => types
            .iter()
            .filter(|kind| kind.as_str() != Some("null"))
            .map(Some)
            .collect(),
        other => vec![other],
    };
    let primitive = match types.as_slice() {
        [Some(Value::String(kind))] => PRIMITIVE_TYPES.contains(&kind.as_str()),
        _ => false,
    };
    if !primitive {
        return invalid(format!(
            "\"{header}\" must be on a string, integer, or boolean property"
        ));
    }
    Ok(header)
}

/// `Mcp-Param-*` headers for a tool call. Arguments that are absent, null, or not primitive get no header.
pub fn tool_param_headers(
    bindings: &[ToolHeaderBinding],
    args: Option<&Map<String, Value>>,
) -> IndexMap<String, String> {
    let mut headers = IndexMap::new();
    for ToolHeaderBinding { path, header } in bindings {
        let mut value: Option<&Value> = None;
        for (index, key) in path.iter().enumerate() {
            value = if index == 0 {
                args.and_then(|args| args.get(key))
            } else {
                value.and_then(|value| value.get(key))
            };
        }
        if let Some(encoded) = value.and_then(param_header_value) {
            headers.insert(format!("Mcp-Param-{header}"), encoded);
        }
    }
    headers
}

fn param_header_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(encode_header_value(text)),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                return Some(integer.to_string());
            }
            if let Some(integer) = number.as_u64() {
                return Some(integer.to_string());
            }
            number
                .as_f64()
                .filter(|float| float.fract() == 0.0 && float.is_finite())
                .map(crate::js::js_number_string)
        }
        _ => None,
    }
}
