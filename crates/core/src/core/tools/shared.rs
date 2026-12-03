use std::future::Future;

use pixy_agent::types::AgentToolResult;
use pixy_ai::types::InputContent;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::truncate::{TruncationOptions, TruncationResult};

pub(crate) const ABORTED: &str = "Operation aborted";
pub(crate) const MAX_SAFE_INTEGER: usize = 9_007_199_254_740_991;

pub(crate) fn throw_if_aborted(signal: Option<&CancellationToken>) -> Result<(), String> {
    if signal.is_some_and(CancellationToken::is_cancelled) {
        Err(ABORTED.to_owned())
    } else {
        Ok(())
    }
}

pub(crate) async fn abortable<T>(
    signal: Option<&CancellationToken>,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match signal {
        Some(signal) => tokio::select! {
            biased;
            () = signal.cancelled() => Err(ABORTED.to_owned()),
            result = operation => result,
        },
        None => operation.await,
    }
}

pub(crate) fn string_arg<'a>(input: &'a Value, tool: &str, key: &str) -> Result<&'a str, String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{tool} tool input is invalid. {key} must be a string."))
}

pub(crate) fn optional_string_arg<'a>(
    input: &'a Value,
    tool: &str,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(format!(
            "{tool} tool input is invalid. {key} must be a string."
        )),
    }
}

pub(crate) fn number_arg(input: &Value, tool: &str, key: &str) -> Result<Option<f64>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => Ok(number.as_f64()),
        Some(_) => Err(format!(
            "{tool} tool input is invalid. {key} must be a number."
        )),
    }
}

pub(crate) fn bool_arg(input: &Value, tool: &str, key: &str) -> Result<Option<bool>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(format!(
            "{tool} tool input is invalid. {key} must be a boolean."
        )),
    }
}

pub(crate) fn js_number(value: f64) -> String {
    ryu_js::Buffer::new().format(value).to_owned()
}

pub(crate) fn floored_limit(value: Option<f64>, default: usize) -> usize {
    match value {
        Some(value) => value.floor().max(1.0) as usize,
        None => default,
    }
}

pub(crate) fn unbounded_lines() -> TruncationOptions {
    TruncationOptions {
        max_lines: Some(MAX_SAFE_INTEGER),
        max_bytes: None,
    }
}

pub(crate) fn truncation_value(truncation: &TruncationResult) -> Result<Value, String> {
    serde_json::to_value(truncation).map_err(|error| error.to_string())
}

pub(crate) fn text_result(text: String, details: Map<String, Value>) -> AgentToolResult {
    AgentToolResult {
        content: Some(vec![InputContent::Text(text.as_str().into())]),
        details: (!details.is_empty()).then_some(Value::Object(details)),
        ..AgentToolResult::default()
    }
}
