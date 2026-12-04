use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use futures::future::BoxFuture;
use regress::Regex;
use tokio_util::sync::CancellationToken;

use crate::types::{AssistantMessage, HttpErrorDisplay, StopReason, StreamError, StreamErrorKind};

const NON_RETRYABLE_PROVIDER_LIMIT_ERROR_PATTERNS: &[&str] = &[
    r"GoUsageLimitError",
    r"FreeUsageLimitError",
    r"Monthly usage limit reached",
    r"available balance",
    r"insufficient_quota",
    r"out of budget",
    r"quota exceeded",
    r"billing",
    r"subscription_sharing_usage_limit_exceeded",
    r"subscription_sharing_workplace_individual_usage_limit_exceeded",
    r#""code"\s*:\s*"?1308(?![0-9])"#,
];

const RETRYABLE_PROVIDER_ERROR_PATTERNS: &[&str] = &[
    r"overloaded",
    r"server_busy",
    r"servers are currently busy",
    r"currently experiencing high demand",
    r"model is at capacity",
    r"admission ceiling",
    r"rate.?limit",
    r"too many requests",
    r"rate increased too quickly",
    r"(?<![a-z0-9])(?:429|500|502|503|504|520|524|525)(?![a-z0-9])",
    r"service.?(?:is.?)?(?:temporarily.?)?unavailable",
    r"provider.?(?:is.?)?temporarily.?unavailable",
    r"server.?error",
    r"internal.?error",
    r"provider.?returned.?(?:an.?)?error",
    r#""type"\s*:\s*"api_error""#,
    r"exceeded request buffer limit while retrying upstream",
    r"unable to forward upstream",
    r"upstream.?request.?failed",
    r"upstream_stream_read_error",
    r"stream was interrupted",
    r"http/?2 stream failed",
    r"upstream.?sse.?stream.?failed",
    r"network.?error",
    r"connection.?error",
    r"connection.?refused",
    r"connection.?lost",
    r"connection.?closed",
    r"other side closed",
    r"fetch failed",
    r"request to \S+ failed, reason:",
    r"getaddrinfo",
    r"(?<![a-z0-9_])(?:ECONNRESET|ECONNABORTED|ECONNREFUSED|ETIMEDOUT|EPIPE)(?![a-z0-9_])",
    r"connection reset by peer",
    r"ENOTFOUND",
    r"EAI_AGAIN",
    r"upstream.?connect",
    r"reset before headers",
    r"socket hang up",
    r"socket connection was closed",
    r"timed? out",
    r"timeout",
    r"terminated",
    r"websocket.?closed",
    r"websocket.?error",
    r"websocket.?connection.?limit.?reached",
    r"ended without",
    r"stream ended before message_stop",
    r"stream ended before a terminal response event",
    r"http2 request did not get a response",
    r"provider finish_reason: error",
    r"provider stopped with: error",
    r"provider stopped with: malformed_response",
    r"returned an empty response",
    r"stopped before completing the response",
    r"stream disconnected before completion",
    r"cut short after the reply had begun",
    r"ended the response before it was complete",
    r"connection to the provider was reset",
    r"reported a failure while generating the response",
    r"pending stream has been canceled",
    r"retry delay",
    r"you can retry your request",
    r"try your request again",
    r"please retry your request",
    r"repeat the request later",
    r"ResourceExhausted",
    r"subscription_sharing_usage_unavailable",
    r"subscription_sharing_user_unavailable",
];

fn combined(patterns: &[&str]) -> Regex {
    // INFALLIBLE: The fixed ECMAScript patterns are compiled by regress.
    Regex::with_flags(&patterns.join("|"), "i").expect("valid retry pattern")
}

static NON_RETRYABLE_PROVIDER_LIMIT_ERROR: LazyLock<Regex> =
    LazyLock::new(|| combined(NON_RETRYABLE_PROVIDER_LIMIT_ERROR_PATTERNS));

static RETRYABLE_PROVIDER_ERROR: LazyLock<Regex> =
    LazyLock::new(|| combined(RETRYABLE_PROVIDER_ERROR_PATTERNS));

static THROTTLING_PREFIX: LazyLock<Regex> = LazyLock::new(|| combined(&[r"^throttling error:"]));

const RETRYABLE_PROVIDER_STATUSES: [u16; 8] = [429, 500, 502, 503, 504, 520, 524, 525];

pub const DEFAULT_MAX_AGENT_RETRY_DELAY_MS: f64 = 60_000.0;

/// Bounded attempts with exponential backoff (`base_delay_ms * 2^(attempt-1)`), capped by
/// `max_agent_delay_ms` (60 seconds by default).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetryPolicy {
    pub enabled: bool,
    pub max_retries: f64,
    pub base_delay_ms: f64,
    pub max_agent_delay_ms: Option<f64>,
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub fn retry_delay_ms(base_delay_ms: f64, max_agent_delay_ms: Option<f64>, attempt: u32) -> f64 {
    let delay = base_delay_ms * 2f64.powi(attempt.saturating_sub(1) as i32);
    let safe_delay = if delay.is_finite() && delay.fract() == 0.0 && delay.abs() <= MAX_SAFE_INTEGER
    {
        delay
    } else {
        MAX_SAFE_INTEGER
    };
    safe_delay.min(max_agent_delay_ms.unwrap_or(DEFAULT_MAX_AGENT_RETRY_DELAY_MS))
}

pub type RetryScheduledCallback = Arc<dyn Fn(u32, u32, u64, &str) + Send + Sync>;
pub type RetryAttemptStartCallback = Arc<dyn Fn() + Send + Sync>;
pub type RetryFinishedCallback = Arc<dyn Fn(bool, u32, Option<&str>) + Send + Sync>;

/// Callbacks emitted by [`retry_assistant_call`] around each retry.
#[derive(Clone, Default)]
pub struct RetryCallbacks {
    pub on_retry_scheduled: Option<RetryScheduledCallback>,
    pub on_retry_attempt_start: Option<RetryAttemptStartCallback>,
    pub on_retry_finished: Option<RetryFinishedCallback>,
}

async fn sleep_abortable(delay_ms: f64, signal: Option<&CancellationToken>) -> bool {
    let duration = Duration::from_secs_f64((delay_ms / 1000.0).max(0.0));
    match signal {
        Some(signal) => {
            if signal.is_cancelled() {
                return false;
            }
            tokio::select! {
                biased;
                () = signal.cancelled() => false,
                () = tokio::time::sleep(duration) => true,
            }
        }
        None => {
            tokio::time::sleep(duration).await;
            true
        }
    }
}

/// Run one assistant-producing call with bounded retry on transient errors.
pub async fn retry_assistant_call<'a>(
    produce: &'a (dyn Fn() -> BoxFuture<'a, Result<AssistantMessage, StreamError>> + Send + Sync),
    policy: Option<&RetryPolicy>,
    signal: Option<&CancellationToken>,
    callbacks: &RetryCallbacks,
) -> Result<AssistantMessage, StreamError> {
    let max_attempts = match policy {
        Some(policy) if policy.enabled => policy.max_retries,
        _ => 0.0,
    };
    let finished = |success: bool, attempt: u32, error: Option<&str>| {
        if let Some(callback) = &callbacks.on_retry_finished {
            callback(success, attempt, error);
        }
    };

    let mut attempt: u32 = 0;
    let mut last_retry: Option<(u32, String)> = None;
    loop {
        let response = produce().await?;

        if response.stop_reason == StopReason::Aborted {
            if let Some((retry_attempt, _)) = &last_retry {
                finished(false, *retry_attempt, None);
            }
            return Ok(response);
        }

        if response.stop_reason != StopReason::Error {
            if let Some((retry_attempt, _)) = &last_retry {
                finished(true, *retry_attempt, None);
            }
            return Ok(response);
        }

        if f64::from(attempt) >= max_attempts || !is_retryable_assistant_error(&response) {
            if let Some((retry_attempt, _)) = &last_retry {
                finished(false, *retry_attempt, response.error_message.as_deref());
            }
            return Ok(response);
        }

        attempt += 1;
        let error_message = response
            .error_message
            .as_deref()
            .filter(|message| !message.is_empty())
            .unwrap_or("Unknown error")
            .to_owned();
        last_retry = Some((attempt, error_message.clone()));
        let delay_ms = match policy {
            Some(policy) => {
                retry_delay_ms(policy.base_delay_ms, policy.max_agent_delay_ms, attempt)
            }
            None => 0.0,
        };
        if let Some(callback) = &callbacks.on_retry_scheduled {
            callback(
                attempt,
                max_attempts as u32,
                delay_ms as u64,
                &error_message,
            );
        }

        if !sleep_abortable(delay_ms, signal).await {
            finished(false, attempt, Some(&error_message));
            let mut aborted = response;
            aborted.error_message = None;
            aborted.error_info = None;
            aborted.stop_reason = StopReason::Aborted;
            return Ok(aborted);
        }
        if let Some(callback) = &callbacks.on_retry_attempt_start {
            callback();
        }
    }
}

/// Whether a failed assistant message looks like a transient provider or transport error.
pub fn is_retryable_assistant_error(message: &AssistantMessage) -> bool {
    if message.stop_reason != StopReason::Error {
        return false;
    }
    let Some(error_message) = message
        .error_message
        .as_deref()
        .filter(|text| !text.is_empty())
    else {
        return false;
    };
    let info = message.error_info.as_deref();
    let detail = info.map_or(
        error_message,
        crate::types::StreamErrorInfo::external_detail,
    );
    let http_detail = info
        .and_then(|info| info.http_prefix.as_deref())
        .map(|prefix| format!("{prefix}{detail}"));
    let detail = http_detail.as_deref().unwrap_or(detail);
    if NON_RETRYABLE_PROVIDER_LIMIT_ERROR.find(detail).is_some() {
        return false;
    }
    if let Some(info) = info {
        match info.kind {
            StreamErrorKind::Aborted => return false,
            StreamErrorKind::Connection
            | StreamErrorKind::Timeout
            | StreamErrorKind::Interrupted
            | StreamErrorKind::Retryable
            | StreamErrorKind::Throttled
            | StreamErrorKind::Unavailable => return true,
            StreamErrorKind::Quota
                if info.quota_reset_minutes.is_some_and(|minutes| {
                    RETRYABLE_PROVIDER_STATUSES
                        .iter()
                        .any(|&status| minutes == f64::from(status))
                }) =>
            {
                return true;
            }
            StreamErrorKind::Other | StreamErrorKind::Quota => {}
        }
        if info.status_display != HttpErrorDisplay::Hidden
            && info
                .status
                .is_some_and(|status| RETRYABLE_PROVIDER_STATUSES.contains(&status))
        {
            return true;
        }
    }
    RETRYABLE_PROVIDER_ERROR.find(detail).is_some()
        || (!info.is_some_and(|info| info.prefixed && info.http_prefix.is_none())
            && THROTTLING_PREFIX.find(detail).is_some())
}
