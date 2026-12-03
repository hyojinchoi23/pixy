use std::{
    sync::LazyLock,
    time::{Duration, SystemTime},
};

use futures::StreamExt;
use regex::Regex;
use serde_json::Value;

use crate::{
    types::{Model, StreamError, StreamOptions},
    utils::{
        event_stream::now_ms,
        http::{Fetch, HttpHeaders, HttpRequest, HttpResponse},
        provider_retry::abortable,
    },
};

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
            let call = fetch.fetch(request);
            let mut response =
                if let Some(timeout) = options.timeout_ms.filter(|&timeout| timeout > 0) {
                    abortable(
                        signal,
                        tokio::time::timeout(Duration::from_millis(timeout), call),
                    )
                    .await?
                    .map_err(|_| {
                        StreamError::new(format!(
                            "Codex SSE response headers timed out after {timeout}ms"
                        ))
                    })??
                } else {
                    abortable(signal, call).await??
                };
            if let Some(hooks) = &options.hooks {
                hooks.on_response(&response.info, model).await?;
            }
            let status = response.info.status;
            if (200..300).contains(&status) {
                return Ok(Some(response));
            }
            let mut raw = Vec::new();
            if let Some(body) = &mut response.body {
                while let Some(chunk) = abortable(signal, body.next()).await? {
                    raw.extend_from_slice(&chunk?);
                }
            }
            let raw = String::from_utf8_lossy(&raw);
            if attempt < options.max_retries && is_retryable(status, &raw) {
                server_delay = retry_after(&response.info.headers);
                return Ok(None);
            }
            Err(StreamError::new(parse_error(status, &raw)))
        }
        .await;

        match result {
            Ok(Some(response)) => return Ok(response),
            Ok(None) => {}
            Err(error) => {
                if error.name == "AbortError" || error.message == "Request was aborted" {
                    return Err(StreamError::new("Request was aborted"));
                }
                if attempt == options.max_retries || error.message.contains("usage limit") {
                    return Err(error);
                }
            }
        }
        let delay = if let Some(delay) = server_delay {
            let max = options.max_retry_delay_ms.unwrap_or(60_000);
            if max > 0 && delay > max as f64 {
                return Err(StreamError::new(format!(
                    "Server requested {}s retry delay (max: {}s)",
                    (delay / 1000.0).ceil(),
                    max.div_ceil(1000)
                )));
            }
            delay as u64
        } else {
            backoff
        };
        abortable(signal, tokio::time::sleep(Duration::from_millis(delay)))
            .await
            .map_err(|_| StreamError::new("Request was aborted"))?;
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

fn parse_error(status: u16, raw: &str) -> String {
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
        let when = error["resets_at"]
            .as_f64()
            .filter(|&at| at != 0.0)
            .map_or_else(String::new, |at| {
                let mins = ((at * 1000.0 - now_ms() as f64) / 60_000.0)
                    .round()
                    .max(0.0);
                format!(" Try again in ~{mins} min.")
            });
        return format!("You have hit your ChatGPT usage limit{plan}.{when}");
    }
    error["message"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(if raw.is_empty() {
            "Request failed"
        } else {
            raw
        })
        .into()
}
