use serde_json::Value;

use crate::types::StreamError;

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

pub(crate) fn sdk_error_message(status: Option<u16>, error: &Value, fallback: &str) -> String {
    let embedded = &error["message"];
    let detail = if truthy(embedded) {
        embedded
            .as_str()
            .map_or_else(|| embedded.to_string(), str::to_owned)
    } else if truthy(error) {
        error.to_string()
    } else {
        fallback.to_owned()
    };

    match (status, detail.is_empty()) {
        (Some(status), false) => format!("{status} {detail}"),
        (Some(status), true) => format!("{status} status code (no body)"),
        (None, false) => detail,
        (None, true) => "(no status code or body)".into(),
    }
}

pub(crate) fn api_error(status: Option<u16>, error: &Value, fallback: &str) -> StreamError {
    let mut message = sdk_error_message(status, error, fallback);
    if let Some(status) = status
        && error.as_object().is_some_and(|object| !object.is_empty())
    {
        let body = truncate_error_text(&error.to_string(), 4000);
        if !message.contains(&body) {
            message = format!("{status}: {body}");
        }
    }
    if truthy(&error["metadata"]["raw"]) {
        let raw = &error["metadata"]["raw"];
        let raw = raw.as_str().map_or_else(|| raw.to_string(), str::to_owned);
        if !message.contains(&raw) {
            message.push('\n');
            message.push_str(&raw);
        }
    }
    StreamError::named("APIError", message)
}

pub(crate) fn truncate_error_text(text: &str, limit: usize) -> String {
    let length = text.encode_utf16().count();
    if length <= limit {
        return text.to_owned();
    }
    let excerpt = String::from_utf16_lossy(&text.encode_utf16().take(limit).collect::<Vec<_>>());
    format!("{excerpt}... [truncated {} chars]", length - limit)
}

pub(crate) const MAX_PROVIDER_ERROR_BODY_CHARS: usize = 4000;

#[derive(Clone, Debug)]
pub struct ProviderFailure {
    pub message: String,
    pub status: Option<u16>,
    pub headers: Option<super::http::HttpHeaders>,
    pub body: String,
    pub retryable_shape: bool,
}

impl ProviderFailure {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: None,
            headers: None,
            body: String::new(),
            retryable_shape: false,
        }
    }

    pub(crate) fn aborted() -> Self {
        Self::plain("Request aborted")
    }

    pub fn format(&self, prefix: Option<&str>) -> String {
        let trimmed = self.body.trim();
        let body = (!trimmed.is_empty())
            .then(|| truncate_error_text(trimmed, MAX_PROVIDER_ERROR_BODY_CHARS));
        let carries_body = body.as_ref().is_none_or(|body| self.message.contains(body));
        match (self.status, body) {
            (Some(status), Some(body)) if !carries_body => match prefix {
                Some(prefix) => format!("{prefix} ({status}): {body}"),
                None => format!("{status}: {body}"),
            },
            (Some(status), _) => match prefix {
                Some(prefix) => format!("{prefix} ({status}): {}", self.message),
                None => self.message.clone(),
            },
            _ => self.message.clone(),
        }
    }
}

impl From<StreamError> for ProviderFailure {
    fn from(error: StreamError) -> Self {
        Self::plain(error.message)
    }
}
