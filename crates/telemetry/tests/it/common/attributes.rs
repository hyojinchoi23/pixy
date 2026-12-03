use pixy_telemetry::SpanAttributes;
use serde_json::Value;

pub fn attrs(value: Value) -> SpanAttributes {
    serde_json::from_value(value).expect("span attributes")
}
