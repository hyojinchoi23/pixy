#![forbid(unsafe_code)]

use pixy_schema::{Value, resolver};

pub fn is_schema_object(value: serde_json::Value) -> Result<bool, String> {
    Ok(resolver::is_schema_object(&Value::from_bridge(value)))
}

pub fn resolve_uri(r#ref: serde_json::Value, base: serde_json::Value) -> Result<Vec<u16>, String> {
    resolver::resolve_uri_value(&Value::from_bridge(r#ref), &Value::from_bridge(base))
}

pub fn document_of(uri: serde_json::Value) -> Result<serde_json::Value, String> {
    resolver::document_of_bridge(uri)
}
