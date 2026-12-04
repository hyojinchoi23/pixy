use std::{
    sync::LazyLock,
    time::{Duration, SystemTime},
};

use futures::StreamExt;
use regex::Regex;
use serde_json::Value;

use crate::{
    types::{Model, StreamError, StreamErrorInfo, StreamErrorKind, StreamOptions},
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpHeaders, HttpRequest, HttpResponse},
        provider_retry::abortable,
    },
};

enum SseFailure {
    Aborted,
    Quota(StreamError),
    Other(StreamError),
}

impl From<StreamError> for SseFailure {
    fn from(error: StreamError) -> Self {
        match error.kind() {
            StreamErrorKind::Aborted => Self::Aborted,
            StreamErrorKind::Quota => Self::Quota(error),
            _ => Self::Other(error),
        }
    }
}

impl SseFailure {
    fn from_external(error: StreamError) -> Self {
        if error.error_info.is_none()
            && (matches!(error.name.as_str(), "AbortError")
                || matches!(error.message.as_str(), "Request was aborted"))
        {
            return Self::Aborted;
        }
        let detail = error
            .error_info
            .as_deref()
            .map_or(error.message.as_str(), StreamErrorInfo::external_detail);
        if detail.contains("usage limit") {
            Self::Quota(error)
        } else {
            error.into()
        }
    }
}

pub(super) async fn fetch(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    model: &Model,
    options: &StreamOptions,
) -> Result<HttpResponse, StreamError> {
    let signal = options.signal.as_ref();
    for attempt in 0..=options.max_retries {
        let backoff = 1000_u64.saturating_mul(1_u64 << attempt.min(63));
        let mut server_delay = None;
        let result = async {
            let call = async {
                fetch
                    .fetch(request)
                    .await
                    .map_err(SseFailure::from_external)
            };
            let mut response =
                if let Some(timeout) = options.timeout_ms.filter(|&timeout| timeout > 0) {
                    abortable(
                        signal,
                        tokio::time::timeout(Duration::from_millis(timeout), call),
                    )
                    .await?
                    .map_err(|_| {
                        SseFailure::Other(
                            StreamError::new(format!(
                                "Codex SSE response headers timed out after {timeout}ms"
                            ))
                            .with_kind(StreamErrorKind::Timeout),
                        )
                    })??
                } else {
                    abortable(signal, call).await??
                };
            if let Some(hooks) = &options.hooks {
                hooks
                    .on_response(&response.info, model)
                    .await
                    .map_err(SseFailure::from_external)?;
            }
            let status = response.info.status;
            if (200..300).contains(&status) {
                return Ok(Some(response));
            }
            let mut raw = Vec::new();
            if let Some(body) = &mut response.body {
                while let Some(chunk) = abortable(signal, body.next()).await? {
                    raw.extend_from_slice(&chunk.map_err(SseFailure::from_external)?);
                }
            }
            let raw = String::from_utf8_lossy(&raw);
            if attempt < options.max_retries && is_retryable(status, &raw) {
                server_delay = retry_after(&response.info.headers);
                return Ok(None);
            }
            Err(parse_error(status, &raw))
        }
        .await;

        match result {
            Ok(Some(response)) => return Ok(response),
            Ok(None) => {}
            Err(SseFailure::Aborted) => return Err(aborted()),
            Err(SseFailure::Quota(error)) => return Err(error),
            Err(SseFailure::Other(error)) if attempt == options.max_retries => return Err(error),
            Err(SseFailure::Other(_)) => {}
        }
        let delay = if let Some(delay) = server_delay {
            let max = options.max_retry_delay_ms.unwrap_or(60_000);
            if max > 0 && delay > max as f64 {
                return Err(StreamError::new(format!(
                    "Server requested {}s retry delay (max: {}s)",
                    (delay / 1000.0).ceil(),
                    max.div_ceil(1000)
                ))
                .with_kind(StreamErrorKind::Retryable));
            }
            delay as u64
        } else {
            backoff
        };
        abortable(signal, tokio::time::sleep(Duration::from_millis(delay)))
            .await
            .map_err(|_| aborted())?;
    }
    Err(StreamError::new("Failed after retries"))
}

fn is_retryable(status: u16, raw: &str) -> bool {
    static TERMINAL_LIMIT: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            "(?i)GoUsageLimitError|FreeUsageLimitError|Monthly usage limit reached|available balance|insufficient_quota|out of budget|quota exceeded|billing",
        )
    });
    static TRANSIENT: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            "(?i)rate.?limit|overloaded|service.?unavailable|upstream.?connect|connection.?refused",
        )
    });
    if status == 429
        && TERMINAL_LIMIT
            .as_ref()
            .is_ok_and(|regex| regex.is_match(raw))
    {
        return false;
    }
    matches!(status, 429 | 500 | 502 | 503 | 504)
        || TRANSIENT.as_ref().is_ok_and(|regex| regex.is_match(raw))
}

fn retry_after(headers: &HttpHeaders) -> Option<f64> {
    if let Some(delay) = headers
        .get("retry-after-ms")
        .and_then(|value| finite_number(value))
    {
        return Some(delay.max(0.0));
    }
    let after = headers
        .get("retry-after")
        .filter(|value| !value.is_empty())?;
    if let Some(seconds) = finite_number(after) {
        return Some((seconds * 1000.0).max(0.0));
    }
    let date = httpdate::parse_http_date(after).ok()?;
    Some(
        date.duration_since(SystemTime::now())
            .map_or(0.0, |duration| duration.as_secs_f64() * 1000.0),
    )
}

fn finite_number(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0.0);
    }
    text.parse::<f64>().ok().filter(|number| number.is_finite())
}

fn aborted() -> StreamError {
    StreamError::new("Request was aborted").with_kind(StreamErrorKind::Aborted)
}

fn parse_error(status: u16, raw: &str) -> SseFailure {
    let parsed = serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
    let error = &parsed["error"];
    let code = error["code"]
        .as_str()
        .filter(|value| !value.is_empty())
        .or_else(|| error["type"].as_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !error.is_null()
        && (status == 429
            || [
                "usage_limit_reached",
                "usage_not_included",
                "rate_limit_exceeded",
            ]
            .into_iter()
            .any(|key| code.contains(key)))
    {
        let plan = error["plan_type"]
            .as_str()
            .filter(|plan| !plan.is_empty())
            .map_or_else(String::new, |plan| {
                format!(" ({} plan)", plan.to_lowercase())
            });
        let quota_reset_minutes = error["resets_at"]
            .as_f64()
            .filter(|&at| at != 0.0)
            .map(|at| {
                ((at * 1000.0 - now_ms() as f64) / 60_000.0)
                    .round()
                    .max(0.0)
            });
        let when = quota_reset_minutes
            .map_or_else(String::new, |mins| format!(" Try again in ~{mins} min."));
        let error = StreamError::new(format!(
            "You have hit your ChatGPT usage limit{plan}.{when}"
        ))
        .with_info(StreamErrorInfo {
            kind: StreamErrorKind::Quota,
            status: Some(status),
            provider_code: (!code.is_empty()).then_some(code),
            detail: Some(plan),
            prefixed: true,
            quota_reset_minutes,
            ..StreamErrorInfo::default()
        });
        return SseFailure::Quota(error);
    }
    let detail = error["message"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(if raw.is_empty() {
            "Request failed"
        } else {
            raw
        });
    if matches!(detail, "Request was aborted") {
        return SseFailure::Aborted;
    }
    let error = StreamError::new(detail).with_info(StreamErrorInfo {
        status: Some(status),
        provider_code: (!code.is_empty()).then_some(code),
        detail: Some(detail.into()),
        ..StreamErrorInfo::default()
    });
    if detail.contains("usage limit") {
        SseFailure::Quota(error)
    } else {
        SseFailure::Other(error)
    }
}
