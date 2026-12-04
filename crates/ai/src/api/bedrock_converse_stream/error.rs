use serde_json::{Value, json};

use crate::{
    types::{AssistantMessage, HttpErrorDisplay, StreamError, StreamErrorInfo, StreamErrorKind},
    utils::{error_body::truncate_error_text, event_stream::now_ms},
};

use super::super::openai_responses_shared::append_diagnostic;

const DATA_RETENTION_DOCS_URL: &str =
    "https://docs.aws.amazon.com/bedrock/latest/userguide/data-retention.html";
const MAX_DIAGNOSTIC_VALUE_CHARS: usize = 200;

#[derive(Clone, Debug, Default)]
pub(super) struct BedrockError {
    pub name: String,
    pub message: String,
    pub service: bool,
    pub status: Option<u16>,
    pub request_id: Option<String>,
    pub raw_body: Option<String>,
    pub(super) error_info: Option<Box<StreamErrorInfo>>,
}

impl BedrockError {
    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            name: "Error".into(),
            message: message.into(),
            ..Self::default()
        }
    }

    pub fn service(name: &str, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            service: true,
            ..Self::default()
        }
    }

    pub fn aborted() -> Self {
        Self {
            error_info: Some(Box::new(StreamErrorInfo {
                kind: StreamErrorKind::Aborted,
                ..StreamErrorInfo::default()
            })),
            ..Self::plain("Request aborted")
        }
    }

    pub fn into_stream_error(self) -> StreamError {
        let detail = self.raw_body.as_deref().unwrap_or(&self.message);
        let hint = if detail.to_ascii_lowercase().contains("data retention mode") {
            format!(" See {DATA_RETENTION_DOCS_URL} for supported data retention modes.")
        } else {
            String::new()
        };
        if self.service {
            let translated = match self.name.as_str() {
                "InternalServerException" => {
                    Some(("Internal server error", StreamErrorKind::Retryable))
                }
                "ModelStreamErrorException" => Some(("Model stream error", StreamErrorKind::Other)),
                "ValidationException" => Some(("Validation error", StreamErrorKind::Other)),
                "ThrottlingException" => Some(("Throttling error", StreamErrorKind::Throttled)),
                "ServiceUnavailableException" => {
                    Some(("Service unavailable", StreamErrorKind::Unavailable))
                }
                _ => None,
            };
            let (prefix, kind) = translated.unwrap_or((&self.name, StreamErrorKind::Other));
            let message = format!("{prefix}: {detail}{hint}");
            let detail = if translated.is_some() {
                detail.to_owned()
            } else {
                format!("{prefix}: {detail}")
            };
            return StreamError::new(message).with_info(StreamErrorInfo {
                kind,
                status: self.status,
                provider_code: Some(self.name),
                detail: Some(detail),
                prefixed: translated.is_some(),
                ..StreamErrorInfo::default()
            });
        }
        if let (Some(body), Some(status)) = (self.raw_body, self.status) {
            return StreamError::new(format!("{status}: {body}{hint}")).with_info(
                StreamErrorInfo {
                    status: Some(status),
                    status_display: HttpErrorDisplay::Status,
                    detail: Some(body),
                    prefixed: true,
                    ..StreamErrorInfo::default()
                },
            );
        }
        let mut error = StreamError::new(format!("{}{hint}", self.message));
        error.error_info = self.error_info;
        error
    }

    pub fn is_retryable(&self) -> bool {
        const THROTTLING: [&str; 14] = [
            "BandwidthLimitExceeded",
            "EC2ThrottledException",
            "LimitExceededException",
            "PriorRequestNotComplete",
            "ProvisionedThroughputExceededException",
            "RequestLimitExceeded",
            "RequestThrottled",
            "RequestThrottledException",
            "SlowDown",
            "ThrottledException",
            "Throttling",
            "ThrottlingException",
            "TooManyRequestsException",
            "TransactionInProgressException",
        ];
        THROTTLING.contains(&self.name.as_str())
            || self.error_info.as_ref().is_some_and(|info| {
                matches!(
                    info.kind,
                    StreamErrorKind::Connection | StreamErrorKind::Timeout
                )
            })
            || matches!(self.status, Some(429 | 500 | 502 | 503 | 504))
            || matches!(
                self.name.as_str(),
                "TimeoutError" | "RequestTimeout" | "RequestTimeoutException"
            )
    }

    pub fn is_throttling(&self) -> bool {
        self.status == Some(429) || self.name.contains("Throttl")
    }

    pub fn from_http(status: u16, headers: &crate::utils::http::HttpHeaders, body: &[u8]) -> Self {
        let request_id =
            normalize_diagnostic_value(headers.get("x-amzn-requestid").map(String::as_str));
        let text = String::from_utf8_lossy(body);
        let parsed = if text.trim().is_empty() {
            Some(Value::Null)
        } else {
            serde_json::from_str::<Value>(&text).ok()
        };
        let Some(parsed) = parsed else {
            return Self {
                name: "SyntaxError".into(),
                message: truncate_error_text(text.trim(), 4000),
                status: Some(status),
                request_id,
                raw_body: Some(truncate_error_text(text.trim(), 4000)),
                ..Self::default()
            };
        };
        let code = headers
            .get("x-amzn-errortype")
            .map(|value| sanitize_error_code(value))
            .or_else(|| {
                parsed
                    .as_object()
                    .and_then(|object| {
                        object
                            .iter()
                            .find(|(key, _)| key.eq_ignore_ascii_case("code"))
                            .map(|(_, value)| value)
                    })
                    .and_then(Value::as_str)
                    .map(sanitize_error_code)
            })
            .or_else(|| parsed["__type"].as_str().map(sanitize_error_code));
        let message = ["message", "Message"]
            .iter()
            .find_map(|key| parsed[*key].as_str())
            .unwrap_or("UnknownError");
        Self {
            name: code.unwrap_or_else(|| "Unknown".into()),
            message: message.into(),
            service: true,
            status: Some(status),
            request_id,
            raw_body: None,
            error_info: None,
        }
    }

    pub fn diagnostic(&self, fallback_request_id: Option<&str>, output: &mut AssistantMessage) {
        let mut details = serde_json::Map::new();
        if let Some(status) = self.status {
            details.insert("status".into(), json!(status));
        }
        if self.name.ends_with("Exception")
            && let Some(code) = normalize_diagnostic_value(Some(&self.name))
        {
            details.insert("errorCode".into(), json!(code));
        }
        let request_id = self
            .request_id
            .clone()
            .or_else(|| fallback_request_id.map(str::to_owned));
        if let Some(request_id) = request_id {
            details.insert("requestId".into(), json!(request_id));
        }
        if details.is_empty() {
            return;
        }
        append_diagnostic(
            output,
            json!({"type": "bedrock_response_failure", "timestamp": now_ms(), "details": details}),
        );
    }
}

impl From<StreamError> for BedrockError {
    fn from(error: StreamError) -> Self {
        Self {
            name: error.name,
            message: error.message,
            error_info: error.error_info,
            ..Self::default()
        }
    }
}

pub(super) fn normalize_diagnostic_value(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty() && trimmed.encode_utf16().count() <= MAX_DIAGNOSTIC_VALUE_CHARS)
        .then(|| trimmed.to_owned())
}

fn sanitize_error_code(value: &str) -> String {
    let mut clean = value;
    if let Some((first, _)) = clean.split_once(',') {
        clean = first;
    }
    if let Some((first, _)) = clean.split_once(':') {
        clean = first;
    }
    if let Some((_, after)) = clean.split_once('#') {
        clean = after.split('#').next().unwrap_or(after);
    }
    clean.to_owned()
}
