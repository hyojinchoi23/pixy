#![forbid(unsafe_code)]

use pixy_schema::{Value, checks};

pub fn always() -> Result<bool, String> {
    Ok(checks::ALWAYS.test(&Value::Undefined))
}

pub fn never() -> Result<bool, String> {
    Ok(checks::NEVER.test(&Value::Undefined))
}

pub fn is_array(v: serde_json::Value) -> Result<bool, String> {
    Ok(checks::is_array(&Value::from_bridge(v)))
}

pub fn is_object(v: serde_json::Value) -> Result<bool, String> {
    Ok(checks::is_object(&Value::from_bridge(v)))
}

pub fn type_mask(types: serde_json::Value) -> Result<f64, String> {
    checks::type_mask(&Value::from_bridge(types)).map(f64::from)
}

pub fn code_points(s: serde_json::Value) -> Result<f64, String> {
    checks::code_points_value(&Value::from_bridge(s)).map(|count| count as f64)
}

pub fn is_multiple(v: serde_json::Value, d: serde_json::Value) -> Result<bool, String> {
    checks::is_multiple(&Value::from_bridge(v), &Value::from_bridge(d))
}

pub fn unique_check(v: serde_json::Value) -> Result<bool, String> {
    checks::unique_check(&Value::from_bridge(v))
}

pub fn deep_equal(a: serde_json::Value, b: serde_json::Value) -> Result<bool, String> {
    Ok(checks::deep_equal(
        &Value::from_bridge(a),
        &Value::from_bridge(b),
    ))
}
