use std::error::Error;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    types::{AssistantMessage, JsonObject},
    utils::event_stream::now_ms,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct DiagnosticErrorInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AssistantMessageDiagnostic {
    #[serde(rename = "type")]
    pub kind: String,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<DiagnosticErrorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<JsonObject>,
}

pub fn format_thrown_value(error: &(dyn Error + 'static)) -> String {
    error.to_string()
}

pub fn extract_diagnostic_error(error: &(dyn Error + 'static)) -> DiagnosticErrorInfo {
    DiagnosticErrorInfo {
        name: None,
        message: format_thrown_value(error),
        stack: None,
        code: error
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::raw_os_error)
            .map(|code| json!(code)),
    }
}

pub fn thrown_value_diagnostic_error(value: &str) -> DiagnosticErrorInfo {
    DiagnosticErrorInfo {
        name: Some("ThrownValue".into()),
        message: value.into(),
        ..Default::default()
    }
}

pub fn create_assistant_message_diagnostic(
    kind: impl Into<String>,
    error: &(dyn Error + 'static),
    details: Option<JsonObject>,
) -> AssistantMessageDiagnostic {
    AssistantMessageDiagnostic {
        kind: kind.into(),
        timestamp: now_ms(),
        error: Some(extract_diagnostic_error(error)),
        details,
    }
}

pub fn append_assistant_message_diagnostic(
    message: &mut AssistantMessage,
    diagnostic: AssistantMessageDiagnostic,
) {
    let value = serde_json::to_value(diagnostic).unwrap_or(Value::Null);
    let entry = message
        .metadata
        .entry("diagnostics")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = entry.as_array_mut() {
        list.push(value);
    }
}
