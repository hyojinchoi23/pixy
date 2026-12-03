use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::transports::streamable_http::McpHttpError;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Number(Number),
    String(String),
}

impl From<u64> for JsonRpcId {
    fn from(id: u64) -> Self {
        Self::Number(Number::from(id))
    }
}

impl From<&str> for JsonRpcId {
    fn from(id: &str) -> Self {
        Self::String(id.to_owned())
    }
}

impl JsonRpcId {
    pub fn to_value(&self) -> Value {
        match self {
            Self::Number(number) => Value::Number(number.clone()),
            Self::String(text) => Value::String(text.clone()),
        }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) => Some(Self::String(text.clone())),
            Value::Number(number) => Some(Self::Number(number.clone())),
            _ => None,
        }
    }
}

/// The client's request IDs and progress tokens are integers. Some servers echo them back as strings
/// ("1" for 1); map those to the integer so they match, like other MCP clients do.
pub fn normalize_own_request_id(id: &JsonRpcId) -> JsonRpcId {
    if let JsonRpcId::String(text) = id {
        let canonical = text == "0"
            || (!text.is_empty()
                && !text.starts_with('0')
                && text.bytes().all(|byte| byte.is_ascii_digit()));
        if canonical && let Ok(number) = text.parse::<f64>() {
            return JsonRpcId::Number(number_from_f64(number));
        }
    }
    id.clone()
}

fn number_from_f64(number: f64) -> Number {
    if number.fract() == 0.0 && number >= 0.0 && number < u64::MAX as f64 {
        Number::from(number as u64)
    } else {
        Number::from_f64(number).unwrap_or_else(|| Number::from(0))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcRequest {
    pub id: JsonRpcId,
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcNotification {
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonRpcErrorObject {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonRpcResponse {
    Success {
        id: JsonRpcId,
        result: Value,
    },
    Error {
        id: JsonRpcId,
        error: JsonRpcErrorObject,
    },
}

impl JsonRpcResponse {
    pub fn id(&self) -> &JsonRpcId {
        match self {
            Self::Success { id, .. } | Self::Error { id, .. } => id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonRpcMessage {
    Request(JsonRpcRequest),
    Notification(JsonRpcNotification),
    Response(JsonRpcResponse),
}

pub struct JsonRpcErrorCodes {
    pub parse_error: i64,
    pub invalid_request: i64,
    pub method_not_found: i64,
    pub invalid_params: i64,
    pub internal_error: i64,
}

pub const JSON_RPC_ERROR_CODES: JsonRpcErrorCodes = JsonRpcErrorCodes {
    parse_error: -32700,
    invalid_request: -32600,
    method_not_found: -32601,
    invalid_params: -32602,
    internal_error: -32603,
};

impl JsonRpcMessage {
    pub fn request(id: impl Into<JsonRpcId>, method: &str, params: Option<Value>) -> Self {
        Self::Request(JsonRpcRequest {
            id: id.into(),
            method: method.to_owned(),
            params,
        })
    }

    pub fn notification(method: &str, params: Option<Value>) -> Self {
        Self::Notification(JsonRpcNotification {
            method: method.to_owned(),
            params,
        })
    }

    pub fn success(id: impl Into<JsonRpcId>, result: Value) -> Self {
        Self::Response(JsonRpcResponse::Success {
            id: id.into(),
            result,
        })
    }

    pub fn failure(id: impl Into<JsonRpcId>, error: JsonRpcErrorObject) -> Self {
        Self::Response(JsonRpcResponse::Error {
            id: id.into(),
            error,
        })
    }

    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("jsonrpc".into(), Value::from("2.0"));
        match self {
            Self::Request(request) => {
                object.insert("id".into(), request.id.to_value());
                object.insert("method".into(), Value::from(request.method.as_str()));
                if let Some(params) = &request.params {
                    object.insert("params".into(), params.clone());
                }
            }
            Self::Notification(notification) => {
                object.insert("method".into(), Value::from(notification.method.as_str()));
                if let Some(params) = &notification.params {
                    object.insert("params".into(), params.clone());
                }
            }
            Self::Response(JsonRpcResponse::Success { id, result }) => {
                object.insert("id".into(), id.to_value());
                object.insert("result".into(), result.clone());
            }
            Self::Response(JsonRpcResponse::Error { id, error }) => {
                object.insert("id".into(), id.to_value());
                let mut fields = Map::new();
                fields.insert("code".into(), Value::from(error.code));
                fields.insert("message".into(), Value::from(error.message.as_str()));
                if let Some(data) = &error.data {
                    fields.insert("data".into(), data.clone());
                }
                object.insert("error".into(), Value::Object(fields));
            }
        }
        Value::Object(object)
    }

    pub fn to_json(&self) -> String {
        self.to_value().to_string()
    }
}

#[derive(Clone, Debug)]
pub struct McpError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl McpError {
    pub fn new(code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code,
            message: message.into(),
            data,
        }
    }
}

#[derive(Clone, Debug)]
pub struct McpInitializeRejectedError {
    pub message: String,
    pub rejection: McpFailure,
    pub discover_error: McpFailure,
}

#[derive(Clone, Debug)]
pub enum McpFailure {
    Rpc(McpError),
    ConnectionClosed(String),
    Timeout(u64),
    Abort(String),
    Http(McpHttpError),
    InitializeRejected(Box<McpInitializeRejectedError>),
    Network(String),
    OAuth(crate::oauth::errors::OAuthFailure),
    Io { message: String, broken_pipe: bool },
    Other(String),
}

pub const DEFAULT_CLOSED_MESSAGE: &str = "MCP connection closed";
pub const DEFAULT_ABORT_MESSAGE: &str = "MCP request aborted";

impl McpFailure {
    pub fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    pub fn closed() -> Self {
        Self::ConnectionClosed(DEFAULT_CLOSED_MESSAGE.into())
    }

    pub fn aborted() -> Self {
        Self::Abort(DEFAULT_ABORT_MESSAGE.into())
    }

    pub fn rpc(code: i64, message: impl Into<String>) -> Self {
        Self::Rpc(McpError::new(code, message, None))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Rpc(_) => "McpError",
            Self::ConnectionClosed(_) => "McpConnectionClosedError",
            Self::Timeout(_) => "McpTimeoutError",
            Self::Abort(_) => "AbortError",
            Self::Http(error) => error.name(),
            Self::InitializeRejected(_) => "McpInitializeRejectedError",
            Self::Network(_) => "TypeError",
            Self::OAuth(failure) => failure.name(),
            Self::Io { .. } | Self::Other(_) => "Error",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Rpc(error) => error.message.clone(),
            Self::ConnectionClosed(message)
            | Self::Abort(message)
            | Self::Network(message)
            | Self::Other(message)
            | Self::Io { message, .. } => message.clone(),
            Self::OAuth(failure) => failure.message(),
            Self::Timeout(timeout_ms) => format!("MCP request timed out after {timeout_ms}ms"),
            Self::Http(error) => error.message.clone(),
            Self::InitializeRejected(error) => error.message.clone(),
        }
    }

    pub fn as_rpc(&self) -> Option<&McpError> {
        match self {
            Self::Rpc(error) => Some(error),
            _ => None,
        }
    }

    pub fn as_oauth(&self) -> Option<&crate::oauth::errors::OAuthFailure> {
        match self {
            Self::OAuth(failure) => Some(failure),
            _ => None,
        }
    }

    pub fn is_connection_closed(&self) -> bool {
        matches!(self, Self::ConnectionClosed(_))
    }
}

impl fmt::Display for McpFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for McpFailure {}

pub fn is_object(value: &Value) -> bool {
    value.is_object()
}

pub fn is_json_rpc_id(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_))
}

fn has_jsonrpc_2(object: &Map<String, Value>) -> bool {
    object.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
}

pub fn is_json_rpc_request(message: &Value) -> bool {
    message.as_object().is_some_and(|object| {
        has_jsonrpc_2(object)
            && object.get("id").is_some_and(is_json_rpc_id)
            && object.get("method").is_some_and(Value::is_string)
    })
}

pub fn is_json_rpc_notification(message: &Value) -> bool {
    message.as_object().is_some_and(|object| {
        has_jsonrpc_2(object)
            && !object.contains_key("id")
            && object.get("method").is_some_and(Value::is_string)
    })
}

pub fn is_json_rpc_response(message: &Value) -> bool {
    let Some(object) = message.as_object() else {
        return false;
    };
    if !has_jsonrpc_2(object) || !object.get("id").is_some_and(is_json_rpc_id) {
        return false;
    }
    if object.contains_key("result") {
        return !object.contains_key("error");
    }
    object
        .get("error")
        .and_then(Value::as_object)
        .is_some_and(|error| {
            error.get("code").is_some_and(Value::is_number)
                && error.get("message").is_some_and(Value::is_string)
        })
}

pub fn parse_json_rpc_message(value: Value) -> Result<JsonRpcMessage, McpFailure> {
    let invalid = || {
        McpFailure::rpc(
            JSON_RPC_ERROR_CODES.invalid_request,
            "Invalid JSON-RPC message",
        )
    };
    let Value::Object(mut object) = value else {
        return Err(invalid());
    };
    let probe = Value::Object(object.clone());
    if is_json_rpc_request(&probe) {
        let id = object
            .get("id")
            .and_then(JsonRpcId::from_value)
            .ok_or_else(invalid)?;
        let method = take_string(&mut object, "method").ok_or_else(invalid)?;
        return Ok(JsonRpcMessage::Request(JsonRpcRequest {
            id,
            method,
            params: object.remove("params"),
        }));
    }
    if is_json_rpc_notification(&probe) {
        let method = take_string(&mut object, "method").ok_or_else(invalid)?;
        return Ok(JsonRpcMessage::Notification(JsonRpcNotification {
            method,
            params: object.remove("params"),
        }));
    }
    if is_json_rpc_response(&probe) {
        let id = object
            .get("id")
            .and_then(JsonRpcId::from_value)
            .ok_or_else(invalid)?;
        if let Some(result) = object.remove("result") {
            return Ok(JsonRpcMessage::Response(JsonRpcResponse::Success {
                id,
                result,
            }));
        }
        let Some(Value::Object(mut error)) = object.remove("error") else {
            return Err(invalid());
        };
        let code = error
            .get("code")
            .and_then(|code| {
                code.as_i64()
                    .or_else(|| code.as_f64().map(|float| float as i64))
            })
            .ok_or_else(invalid)?;
        let message = take_string(&mut error, "message").ok_or_else(invalid)?;
        return Ok(JsonRpcMessage::Response(JsonRpcResponse::Error {
            id,
            error: JsonRpcErrorObject {
                code,
                message,
                data: error.remove("data"),
            },
        }));
    }
    Err(invalid())
}

fn take_string(object: &mut Map<String, Value>, key: &str) -> Option<String> {
    match object.remove(key) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}
