use std::{
    future::Future,
    time::{Duration, SystemTime},
};

use futures::StreamExt;
use rand::Rng;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::types::{HttpErrorDisplay, StreamError, StreamErrorKind};

use super::{
    error_body::{api_error, sdk_error},
    http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo, request_timeout},
};

pub(crate) async fn abortable<T>(
    signal: Option<&CancellationToken>,
    future: impl Future<Output = T>,
) -> Result<T, StreamError> {
    if let Some(signal) = signal {
        tokio::select! {
            biased;
            () = signal.cancelled() => Err(StreamError::named("AbortError", "Request aborted").with_kind(StreamErrorKind::Aborted)),
            result = future => Ok(result),
        }
    } else {
        Ok(future.await)
    }
}

pub(crate) fn sdk_error_value(parsed: &Value) -> &Value {
    match parsed {
        Value::Object(_) | Value::Array(_) if parsed["error"].is_null() => parsed,
        _ => &parsed["error"],
    }
}

pub(crate) struct RetryOptions<'a> {
    pub max_retries: u32,
    pub max_retry_delay_ms: Option<u64>,
    pub timeout_ms: u64,
    pub signal: Option<&'a CancellationToken>,
    pub error_prefix: Option<&'a str>,
    pub no_retry_statuses: &'a [u16],
}

pub(crate) struct RequestError {
    pub error: StreamError,
    pub response: Option<HttpFailure>,
}

pub(crate) struct HttpFailure {
    pub status: u16,
    pub body: Option<Box<Value>>,
}

impl From<StreamError> for RequestError {
    fn from(error: StreamError) -> Self {
        Self {
            error,
            response: None,
        }
    }
}

pub(crate) async fn fetch_with_retries<F, Fut>(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    options: RetryOptions<'_>,
    on_response: F,
) -> Result<HttpResponse, StreamError>
where
    F: FnMut(HttpResponseInfo) -> Fut,
    Fut: Future<Output = Result<(), StreamError>>,
{
    fetch_with_http_errors(
        fetch,
        request,
        options,
        on_response,
        |status, parsed, body, prefix| {
            let (error, fallback) =
                parsed.map_or((&Value::Null, body), |parsed| (sdk_error_value(parsed), ""));
            api_error(Some(status), error, fallback, prefix)
        },
    )
    .await
    .map_err(|error| error.error)
}

pub(crate) async fn fetch_with_http_errors<F, Fut>(
    fetch: &dyn Fetch,
    request: &HttpRequest,
    options: RetryOptions<'_>,
    mut on_response: F,
    format_error: impl Fn(u16, Option<&Value>, &str, Option<&str>) -> StreamError,
) -> Result<HttpResponse, RequestError>
where
    F: FnMut(HttpResponseInfo) -> Fut,
    Fut: Future<Output = Result<(), StreamError>>,
{
    for retry_index in 0..=options.max_retries {
        let response = abortable(
            options.signal,
            tokio::time::timeout(
                Duration::from_millis(options.timeout_ms),
                fetch.fetch(request),
            ),
        )
        .await?
        .unwrap_or_else(|_| Err(request_timeout()));

        let (failure, headers, can_retry) = match response {
            Ok(response) if (200..300).contains(&response.info.status) => return Ok(response),
            Ok(mut response) => {
                let mut body = Vec::new();
                if let Some(stream) = &mut response.body {
                    while let Some(chunk) = abortable(options.signal, stream.next()).await? {
                        match chunk {
                            Ok(chunk) => body.extend_from_slice(&chunk),
                            Err(_) => {
                                body.clear();
                                break;
                            }
                        }
                    }
                }
                let body = String::from_utf8_lossy(&body);
                let parsed = serde_json::from_str::<Value>(&body).ok();
                let status = response.info.status;
                let retry = match response
                    .info
                    .headers
                    .get("x-should-retry")
                    .map(String::as_str)
                {
                    Some("true") => true,
                    Some("false") => false,
                    _ => matches!(status, 408 | 409 | 429 | 500..=u16::MAX),
                };
                let info = response.info;
                on_response(info.clone()).await?;
                (
                    Ok((
                        HttpFailure {
                            status,
                            body: parsed.map(Box::new),
                        },
                        body.into_owned(),
                    )),
                    info.headers,
                    retry,
                )
            }
            Err(error) => (Err(error), HttpHeaders::new(), true),
        };

        let blocked = failure
            .as_ref()
            .is_ok_and(|(response, _)| options.no_retry_statuses.contains(&response.status));
        if !can_retry || blocked || retry_index == options.max_retries {
            return Err(match failure {
                Ok((response, body)) => RequestError {
                    error: format_error(
                        response.status,
                        response.body.as_deref(),
                        &body,
                        options.error_prefix,
                    ),
                    response: Some(response),
                },
                Err(error) => error.into(),
            });
        }

        let delay = match server_delay(&headers) {
            Some(delay) => {
                let max_delay = options.max_retry_delay_ms.unwrap_or(60_000);
                if max_delay > 0 && delay > max_delay as f64 {
                    let mut error = match failure {
                        Ok((response, body)) if options.error_prefix.is_some() => {
                            let (error, fallback) = response
                                .body
                                .as_deref()
                                .map_or((&Value::Null, body.as_str()), |parsed| {
                                    (sdk_error_value(parsed), "")
                                });
                            sdk_error(Some(response.status), error, fallback)
                        }
                        Ok((response, body)) => {
                            format_error(response.status, response.body.as_deref(), &body, None)
                        }
                        Err(error) => error,
                    };
                    error.name = "Error".into();
                    error.message = format!(
                        "Server requested {}s retry delay (max: {}s). {}",
                        (delay / 1000.0).ceil(),
                        max_delay.div_ceil(1000),
                        error.message,
                    );
                    if let Some(info) = &mut error.error_info {
                        info.kind = StreamErrorKind::Retryable;
                        info.status_display = HttpErrorDisplay::Hidden;
                        info.prefixed = true;
                    }
                    return Err(error.into());
                }
                delay
            }
            None => {
                500.0
                    * (1_u32 << retry_index.min(4)) as f64
                    * (1.0 - rand::rng().random::<f64>() * 0.25)
            }
        };
        abortable(
            options.signal,
            tokio::time::sleep(Duration::from_millis(delay as u64)),
        )
        .await?;
    }
    Err(StreamError::new("Request attempts exhausted").into())
}

pub(crate) fn server_delay(headers: &HttpHeaders) -> Option<f64> {
    if let Some(delay) = headers
        .get("retry-after-ms")
        .and_then(|value| parse_float(value))
    {
        return Some(delay);
    }
    let after = headers.get("retry-after")?;
    if let Some(seconds) = parse_float(after) {
        return Some(seconds * 1000.0);
    }
    let date = httpdate::parse_http_date(after).ok()?;
    Some(
        date.duration_since(SystemTime::now())
            .map_or(0.0, |duration| duration.as_secs_f64() * 1000.0),
    )
}

fn parse_float(value: &str) -> Option<f64> {
    let value = value.trim_start();
    let end = value
        .find(|character: char| !matches!(character, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))
        .unwrap_or(value.len());
    let prefix = &value[..end];
    for (index, _) in prefix
        .char_indices()
        .chain(std::iter::once((prefix.len(), '\0')))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        if let Ok(value) = prefix[..index].parse::<f64>() {
            return value.is_finite().then_some(value);
        }
    }
    None
}
