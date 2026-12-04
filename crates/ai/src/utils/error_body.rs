use serde_json::Value;

use crate::types::{HttpErrorDisplay, StreamError, StreamErrorInfo};

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

struct SdkError {
    status: Option<u16>,
    detail: String,
    code: Option<String>,
}

impl SdkError {
    fn new(status: Option<u16>, error: &Value, fallback: &str) -> Self {
        let embedded = &error["message"];
        let detail = if truthy(embedded) {
            value_text(embedded)
        } else if truthy(error) {
            error.to_string()
        } else {
            fallback.to_owned()
        };
        let code = error
            .get("code")
            .filter(|code| !code.is_null())
            .map(value_text);
        Self {
            status,
            detail,
            code,
        }
    }

    fn render(
        self,
        api_body: Option<String>,
        raw: Option<&str>,
        prefix: Option<&str>,
    ) -> StreamError {
        let bodyless = self.detail.is_empty();
        let replacement = api_body.is_some();
        let (heading, mut detail, external_detail) = match (self.status, api_body, bodyless) {
            (Some(status), Some(body), _) => (format!("{status}: "), body, true),
            (Some(status), _, true) => (
                format!("{status} "),
                "status code (no body)".to_owned(),
                false,
            ),
            (Some(status), _, false) => (format!("{status} "), self.detail, true),
            (None, _, true) => (String::new(), "(no status code or body)".to_owned(), false),
            (None, _, false) => (String::new(), self.detail, true),
        };
        let raw = raw.filter(|raw| !contains_detail(&heading, &detail, raw));
        if let Some(raw) = raw {
            detail.push('\n');
            detail.push_str(raw);
        }
        let external = if external_detail {
            detail.clone()
        } else {
            raw.unwrap_or_default().to_owned()
        };
        let (message, status_display, http_prefix) = match (self.status, prefix) {
            (Some(status), Some(prefix)) => {
                let status_display = if prefix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'_' | b'-'))
                {
                    HttpErrorDisplay::ApiPrefix
                } else {
                    HttpErrorDisplay::Embedded
                };
                let heading = if replacement { "" } else { &heading };
                let http_prefix = format!("{prefix} ({status}): {heading}");
                (
                    format!("{http_prefix}{detail}"),
                    status_display,
                    Some(http_prefix),
                )
            }
            (Some(_), None) => (
                format!("{heading}{detail}"),
                if bodyless {
                    HttpErrorDisplay::Bodyless
                } else if replacement {
                    HttpErrorDisplay::Status
                } else {
                    HttpErrorDisplay::SdkStatus
                },
                None,
            ),
            (None, _) => (detail, HttpErrorDisplay::Hidden, None),
        };
        StreamError::named("APIError", message).with_info(StreamErrorInfo {
            status: self.status,
            status_display,
            http_prefix,
            provider_code: self.code,
            detail: Some(external),
            prefixed: self.status.is_some(),
            ..StreamErrorInfo::default()
        })
    }
}

fn value_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn contains_detail(heading: &str, detail: &str, candidate: &str) -> bool {
    detail.contains(candidate)
        || heading.contains(candidate)
        || heading.char_indices().any(|(offset, _)| {
            candidate
                .strip_prefix(&heading[offset..])
                .is_some_and(|rest| detail.starts_with(rest))
        })
}

pub(crate) fn sdk_error(status: Option<u16>, error: &Value, fallback: &str) -> StreamError {
    SdkError::new(status, error, fallback).render(None, None, None)
}

pub(crate) fn api_error(
    status: Option<u16>,
    error: &Value,
    fallback: &str,
    prefix: Option<&str>,
) -> StreamError {
    let sdk = SdkError::new(status, error, fallback);
    let body = status
        .filter(|_| error.as_object().is_some_and(|object| !object.is_empty()))
        .and_then(|status| {
            let body = truncate_error_text(&error.to_string(), MAX_PROVIDER_ERROR_BODY_CHARS);
            (!contains_detail(&format!("{status} "), &sdk.detail, &body)).then_some(body)
        });
    let raw = &error["metadata"]["raw"];
    let raw = truthy(raw).then(|| value_text(raw));
    sdk.render(body, raw.as_deref(), prefix)
}

pub(crate) fn separate_detail<'a>(message: &str, detail: &'a str) -> Option<&'a str> {
    let detail = detail.trim();
    (!detail.is_empty() && !contains_detail("", message, detail)).then_some(detail)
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
    pub(crate) body_excerpt: Option<String>,
}

impl ProviderFailure {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            status: None,
            headers: None,
            body: String::new(),
            retryable_shape: false,
            body_excerpt: None,
        }
    }

    pub(crate) fn from_http_parts(
        heading: &str,
        detail: &str,
        status: u16,
        headers: Option<super::http::HttpHeaders>,
        body: String,
    ) -> Self {
        let excerpt = truncate_error_text(body.trim(), MAX_PROVIDER_ERROR_BODY_CHARS);
        let body_excerpt =
            (!excerpt.is_empty() && !contains_detail(heading, detail, &excerpt)).then_some(excerpt);
        Self {
            message: format!("{heading}{detail}"),
            status: Some(status),
            headers,
            body,
            retryable_shape: true,
            body_excerpt,
        }
    }

    pub(crate) fn aborted() -> Self {
        Self::plain("Request aborted")
    }

    pub fn format(&self, prefix: Option<&str>) -> String {
        let Some(status) = self.status else {
            return self.message.clone();
        };
        match (prefix, self.body_excerpt.as_deref()) {
            (Some(prefix), Some(body)) => format!("{prefix} ({status}): {body}"),
            (None, Some(body)) => format!("{status}: {body}"),
            (Some(prefix), None) => format!("{prefix} ({status}): {}", self.message),
            (None, None) => self.message.clone(),
        }
    }
}

impl From<StreamError> for ProviderFailure {
    fn from(error: StreamError) -> Self {
        Self::plain(error.message)
    }
}
