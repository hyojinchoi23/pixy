//! Message shapes shared by the host and its clients.

use pixy_core::modes::rpc::jsonl::serialize_json_line;
use serde_json::{Map, Value, json};

pub const PROTOCOL_VERSION: u64 = 2;

pub const HOST_PREFIX: &str = "host.";

pub const HELLO: &str = "host.hello";
pub const LIST: &str = "host.list";
pub const CREATE: &str = "host.create";
pub const ATTACH: &str = "host.attach";
pub const DETACH: &str = "host.detach";
pub const CLOSE: &str = "host.close";
pub const SHUTDOWN: &str = "host.shutdown";
pub const LIST_STORED: &str = "host.list_stored";
pub const CONVERSATION_CHANGED: &str = "host.conversation_changed";
pub const GAP: &str = "host.gap";
pub const SESSION_CLOSED: &str = "host.session_closed";
pub const STDERR: &str = "host.stderr";

pub const TOO_MANY_PENDING: &str = "too_many_pending";

pub const EXTENSION_UI_RESPONSE: &str = "extension_ui_response";

pub fn success(id: Option<&Value>, command: &str, data: Option<Value>) -> Value {
    let mut wire = Map::new();
    if let Some(id) = id {
        wire.insert("id".into(), id.clone());
    }
    wire.insert("type".into(), json!("response"));
    wire.insert("command".into(), json!(command));
    wire.insert("success".into(), json!(true));
    if let Some(data) = data {
        wire.insert("data".into(), data);
    }
    Value::Object(wire)
}

pub fn failure(id: Option<&Value>, command: Option<&Value>, message: &str) -> Value {
    let mut wire = Map::new();
    if let Some(id) = id {
        wire.insert("id".into(), id.clone());
    }
    wire.insert("type".into(), json!("response"));
    if let Some(command) = command {
        wire.insert("command".into(), command.clone());
    }
    wire.insert("success".into(), json!(false));
    wire.insert("error".into(), json!(message));
    Value::Object(wire)
}

pub fn encode(value: &Value) -> String {
    serialize_json_line(value)
        .map(|line| line.trim_end_matches('\n').to_owned())
        .unwrap_or_else(|_| value.to_string())
}

pub fn required_str<'a>(command: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match command.get(key) {
        Some(Value::String(text)) => Ok(text),
        _ => Err(format!("Invalid command: \"{key}\" must be a string")),
    }
}

pub fn optional_u64(command: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match command.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Invalid command: \"{key}\" must be a non-negative integer")),
    }
}

pub fn optional_bool(command: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match command.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("Invalid command: \"{key}\" must be a boolean")),
    }
}
