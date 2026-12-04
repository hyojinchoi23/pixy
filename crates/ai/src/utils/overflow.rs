use std::sync::LazyLock;

use regress::Regex;

use crate::types::{
    AssistantMessage, HttpErrorDisplay, StopReason, StreamErrorInfo, StreamErrorKind,
};

pub const OVERFLOW_PATTERNS: &[&str] = &[
    r"prompt (?:is )?too long",
    r"prompt exceeds max length",
    r"(?<![a-z0-9_])request_too_large(?![a-z0-9_])",
    r"decoded body exceeds \d+ bytes",
    r"input is too long for requested model",
    r"exceeds the context window",
    r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
    r"context window exceeded",
    r"input token count.*exceeds the maximum",
    r"maximum prompt length is \d+",
    r"reduce the length of the messages",
    r"maximum context length is \d+ tokens",
    r"exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
    r"input \(\d+ tokens\) is longer than the model'?s context length \(\d+ tokens\)",
    r"exceeds the limit of \d+",
    r"exceeds the available context size",
    r"greater than the context length",
    r"context window exceeds limit",
    r"exceeded model token limit",
    r"too large for model with \d+ maximum context length",
    r"prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
    r"model_context_window_exceeded",
    r"prompt too long; exceeded (?:max )?context length",
    r"range of input length should be",
    r"context[_ ]length[_ ]exceeded",
    r"too many tokens",
    r"token limit exceeded",
    r"^(?:[\w -]+ API error \(413\):|413(?:\s|:|$))",
];

const NON_OVERFLOW_PATTERNS: &[&str] = &[r"rate limit", r"too many requests"];

static NON_OVERFLOW_PREFIX: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile_all(&[r"^(Throttling error|Service unavailable):"]));

const CEREBRAS_BODYLESS_OVERFLOW_PATTERN: &str = r"^4(?:00|13)\s*(?:status code)?\s*\(no body\)";

fn compile_all(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .map(|pattern| {
            // INFALLIBLE: The fixed ECMAScript patterns are compiled by regress.
            Regex::with_flags(pattern, "i").expect("valid overflow pattern")
        })
        .collect()
}

static OVERFLOW_REGEXES: LazyLock<Vec<Regex>> = LazyLock::new(|| compile_all(OVERFLOW_PATTERNS));

static NON_OVERFLOW_REGEXES: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile_all(NON_OVERFLOW_PATTERNS));

static CEREBRAS_BODYLESS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags(CEREBRAS_BODYLESS_OVERFLOW_PATTERN, "i").expect("valid overflow pattern")
});

static CEREBRAS_BODYLESS_DETAIL: LazyLock<Vec<Regex>> =
    LazyLock::new(|| compile_all(&[r"^\s*(?:status code)?\s*\(no body\)"]));

fn matches_any(regexes: &[Regex], text: &str) -> bool {
    regexes.iter().any(|regex| regex.find(text).is_some())
}

/// Check if an assistant message represents a context overflow error, including silent
/// overflow and length-stop overflow when `context_window` is known.
pub fn is_context_overflow(message: &AssistantMessage, context_window: Option<i64>) -> bool {
    if message.stop_reason == StopReason::Error
        && let Some(error_message) = message
            .error_message
            .as_deref()
            .filter(|text| !text.is_empty())
    {
        return match message.error_info.as_deref() {
            Some(info) => typed_overflow(info, message.provider == "cerebras"),
            None => {
                !matches_any(&NON_OVERFLOW_REGEXES, error_message)
                    && !matches_any(&NON_OVERFLOW_PREFIX, error_message)
                    && (matches_any(&OVERFLOW_REGEXES, error_message)
                        || (message.provider == "cerebras"
                            && CEREBRAS_BODYLESS_REGEX.find(error_message).is_some()))
            }
        };
    }

    let Some(context_window) = context_window.filter(|window| *window != 0) else {
        return false;
    };
    if message.stop_reason == StopReason::Stop {
        let input_tokens = message.usage.input + message.usage.cache_read;
        if input_tokens > context_window {
            return true;
        }
    }
    if message.stop_reason == StopReason::Length && message.usage.output == 0 {
        let input_tokens = message.usage.input + message.usage.cache_read;
        if input_tokens as f64 >= context_window as f64 * 0.99 {
            return true;
        }
    }
    false
}

fn typed_overflow(info: &StreamErrorInfo, cerebras: bool) -> bool {
    let detail = info.external_detail();
    if matches!(
        info.kind,
        StreamErrorKind::Throttled | StreamErrorKind::Unavailable
    ) || matches_any(&NON_OVERFLOW_REGEXES, detail)
    {
        return false;
    }
    if matches!(
        (info.status, info.status_display),
        (
            Some(413),
            HttpErrorDisplay::Status
                | HttpErrorDisplay::SdkStatus
                | HttpErrorDisplay::Bodyless
                | HttpErrorDisplay::ApiPrefix
        )
    ) || (cerebras
        && info.status == Some(400)
        && (info.status_display == HttpErrorDisplay::Bodyless
            || (info.status_display == HttpErrorDisplay::SdkStatus
                && matches_any(&CEREBRAS_BODYLESS_DETAIL, detail))))
    {
        return true;
    }
    if info.prefixed {
        let patterns = &OVERFLOW_REGEXES[..OVERFLOW_REGEXES.len() - 1];
        matches_any(patterns, detail)
    } else {
        !matches_any(&NON_OVERFLOW_PREFIX, detail)
            && (matches_any(&OVERFLOW_REGEXES, detail)
                || (cerebras && CEREBRAS_BODYLESS_REGEX.find(detail).is_some()))
    }
}

/// Whether a length stop ended below the intended output limit, so one bounded
/// compact-and-retry attempt is worthwhile.
pub fn is_recoverable_length(message: &AssistantMessage, desired_max_output: i64) -> bool {
    message.stop_reason == StopReason::Length
        && desired_max_output > 0
        && message.usage.output < desired_max_output
}

pub fn get_overflow_patterns() -> Vec<&'static str> {
    OVERFLOW_PATTERNS.to_vec()
}
