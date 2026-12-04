use std::{collections::HashMap, error::Error, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream::BoxStream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const RETRYABLE_STATUS_CODES: [u16; 7] = [408, 425, 429, 500, 502, 503, 504];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FetchErrorKind {
    Other,
    Aborted,
    Timeout,
    Aggregate,
}

/// An error with the same shape as the errors `fetch` throws: a name, a message, an optional cause,
/// and the members of an aggregate cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    pub kind: FetchErrorKind,
    pub name: String,
    pub message: String,
    pub code: Option<String>,
    pub cause: Option<Box<FetchError>>,
    pub errors: Vec<FetchError>,
}

impl FetchError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            kind: FetchErrorKind::Other,
            name: "Error".into(),
            message: message.into(),
            code: None,
            cause: None,
            errors: Vec::new(),
        }
    }

    pub fn with_cause(mut self, cause: FetchError) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn aggregate(errors: Vec<FetchError>) -> Self {
        Self {
            kind: FetchErrorKind::Aggregate,
            name: "AggregateError".into(),
            message: String::new(),
            code: None,
            cause: None,
            errors,
        }
    }

    pub fn aborted() -> Self {
        Self {
            kind: FetchErrorKind::Aborted,
            name: "AbortError".into(),
            message: "This operation was aborted".into(),
            ..Self::new("")
        }
    }

    pub fn timed_out() -> Self {
        Self {
            kind: FetchErrorKind::Timeout,
            name: "TimeoutError".into(),
            message: "The operation was aborted due to timeout".into(),
            ..Self::new("")
        }
    }

    pub fn is_abort(&self) -> bool {
        self.kind == FetchErrorKind::Aborted
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for FetchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause.as_deref().map(|cause| cause as _)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RedirectMode {
    #[default]
    Follow,
    Manual,
}

#[derive(Clone, Debug, Default)]
pub struct FetchRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub redirect: RedirectMode,
}

impl FetchRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }
}

pub struct FetchResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: BoxStream<'static, Result<Bytes, FetchError>>,
}

impl FetchResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub async fn bytes(mut self) -> Result<Vec<u8>, FetchError> {
        let mut output = Vec::new();
        while let Some(chunk) = self.body.next().await {
            output.extend_from_slice(&chunk?);
        }
        Ok(output)
    }

    pub async fn json(self) -> Result<serde_json::Value, FetchError> {
        let bytes = self.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|error| FetchError::new(error.to_string()))
    }
}

/// Transport used by management requests. Dropping the returned future cancels the request.
pub trait Fetcher: Send + Sync {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>>;
}

pub struct ReqwestFetcher {
    follow: pixy_ai::utils::http::ReqwestFetch,
    manual: pixy_ai::utils::http::ReqwestFetch,
}

impl ReqwestFetcher {
    pub fn for_environment(
        environment: &crate::core::session_environment::SessionEnvironment,
    ) -> Result<Self, FetchError> {
        let config = environment.http_config().map_err(describe_stream_error)?;
        Self::with_config(&config)
    }

    pub fn with_config(config: &pixy_ai::utils::http::HttpConfig) -> Result<Self, FetchError> {
        use pixy_ai::utils::http::ReqwestFetch;

        Ok(Self {
            follow: ReqwestFetch::with_config(config).map_err(describe_stream_error)?,
            manual: ReqwestFetch::with_config_without_redirects(config)
                .map_err(describe_stream_error)?,
        })
    }
}

fn fetch_cause(error: &(dyn Error + 'static)) -> FetchError {
    FetchError {
        cause: error.source().map(|source| Box::new(fetch_cause(source))),
        ..FetchError::new(error.to_string())
    }
}

fn describe_stream_error(error: pixy_ai::types::StreamError) -> FetchError {
    let detail = FetchError {
        cause: error.source().map(|source| Box::new(fetch_cause(source))),
        ..FetchError::new(error.connection_detail())
    };
    FetchError::new("fetch failed").with_cause(detail)
}

impl Fetcher for ReqwestFetcher {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, FetchError>> {
        Box::pin(async move {
            use pixy_ai::utils::http::{Fetch, HttpRequest};

            let fetch = match request.redirect {
                RedirectMode::Follow => &self.follow,
                RedirectMode::Manual => &self.manual,
            };
            let outgoing = HttpRequest {
                method: "GET".into(),
                url: request.url.clone(),
                headers: request.headers.iter().cloned().collect(),
                body: serde_json::Value::Null,
                body_bytes: Some(Bytes::new()),
            };
            let response = fetch
                .fetch(&outgoing)
                .await
                .map_err(describe_stream_error)?;
            let body = match response.body {
                Some(stream) => stream
                    .map(|chunk| chunk.map_err(describe_stream_error))
                    .boxed(),
                None => futures::stream::empty().boxed(),
            };
            Ok(FetchResponse {
                status: response.info.status,
                headers: response.info.headers.into_iter().collect(),
                body,
            })
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct FetchRetryOptions {
    /// Number of additional attempts after the initial request. Defaults to two.
    pub max_retries: Option<f64>,
    /// Retry transient HTTP responses as well as transport failures. Defaults to true.
    pub retry_on_status: Option<bool>,
    /// Overall time budget shared by all attempts.
    pub timeout: Option<Duration>,
    /// Per-attempt timeout.
    pub attempt_timeout: Option<Duration>,
}

enum Interrupted {
    Parent,
    Overall,
    Attempt,
}

async fn race_attempt<T>(
    operation: impl Future<Output = T>,
    parent: Option<&CancellationToken>,
    overall_deadline: Option<Instant>,
    attempt_timeout: Option<Duration>,
) -> Result<T, Interrupted> {
    let parent_cancelled = async {
        match parent {
            Some(token) => token.cancelled().await,
            None => std::future::pending().await,
        }
    };
    let overall = async {
        match overall_deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    };
    let attempt = async {
        match attempt_timeout {
            Some(duration) => tokio::time::sleep(duration).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = parent_cancelled => Err(Interrupted::Parent),
        () = overall => Err(Interrupted::Overall),
        () = attempt => Err(Interrupted::Attempt),
        value = operation => Ok(value),
    }
}

struct BoundedBody {
    body: BoxStream<'static, Result<Bytes, FetchError>>,
    parent: Option<CancellationToken>,
    overall_deadline: Option<Instant>,
    attempt_deadline: Option<Instant>,
    finished: bool,
}

fn bound_body(
    response: FetchResponse,
    parent: Option<CancellationToken>,
    overall_deadline: Option<Instant>,
    attempt_deadline: Option<Instant>,
) -> FetchResponse {
    if parent.is_none() && overall_deadline.is_none() && attempt_deadline.is_none() {
        return response;
    }
    let state = BoundedBody {
        body: response.body,
        parent,
        overall_deadline,
        attempt_deadline,
        finished: false,
    };
    let body = futures::stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        let parent_cancelled = async {
            match &state.parent {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let deadline = |at: Option<Instant>| async move {
            match at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let overall = deadline(state.overall_deadline);
        let attempt = deadline(state.attempt_deadline);
        let interrupted = tokio::select! {
            biased;
            () = parent_cancelled => Some(FetchError::aborted()),
            () = overall => Some(FetchError::timed_out()),
            () = attempt => Some(FetchError::timed_out()),
            chunk = state.body.next() => return chunk.map(|chunk| (chunk, state)),
        };
        state.finished = true;
        interrupted.map(|error| (Err(error), state))
    })
    .boxed();
    FetchResponse {
        status: response.status,
        headers: response.headers,
        body,
    }
}

/// Fetch a management HTTP resource with a bounded immediate retry.
///
/// This is a transport-level helper for idempotent management requests (catalogs and
/// downloads). Caller cancellation and `timeout` are terminal. `attempt_timeout` aborts only the current
/// attempt so a hung connection can be retried.
pub async fn fetch_with_retry(
    fetcher: &dyn Fetcher,
    request: FetchRequest,
    signal: Option<&CancellationToken>,
    options: &FetchRetryOptions,
) -> Result<FetchResponse, FetchError> {
    let max_retries = match options.max_retries {
        Some(value) if value.is_finite() => value.floor().max(0.0) as u32,
        _ => 2,
    };
    let retry_on_status = options.retry_on_status.unwrap_or(true);
    let overall_deadline = options
        .timeout
        .filter(|timeout| !timeout.is_zero())
        .map(|timeout| Instant::now() + timeout);
    let attempt_timeout = options.attempt_timeout.filter(|timeout| !timeout.is_zero());

    let mut attempt = 0;
    loop {
        if signal.is_some_and(CancellationToken::is_cancelled) {
            return Err(FetchError::aborted());
        }
        if overall_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(FetchError::timed_out());
        }
        let attempt_deadline = attempt_timeout.map(|timeout| Instant::now() + timeout);
        let outcome = race_attempt(
            fetcher.fetch(request.clone()),
            signal,
            overall_deadline,
            attempt_timeout,
        )
        .await;
        match outcome {
            Ok(Ok(response)) => {
                let should_retry = retry_on_status
                    && RETRYABLE_STATUS_CODES.contains(&response.status)
                    && attempt < max_retries;
                if !should_retry {
                    return Ok(bound_body(
                        response,
                        signal.cloned(),
                        overall_deadline,
                        attempt_deadline,
                    ));
                }
                drop(response);
            }
            Ok(Err(error)) => {
                if error.is_abort() && overall_deadline.is_none() || attempt >= max_retries {
                    return Err(error);
                }
            }
            Err(Interrupted::Parent) => return Err(FetchError::aborted()),
            Err(Interrupted::Overall) => return Err(FetchError::timed_out()),
            Err(Interrupted::Attempt) => {
                if attempt >= max_retries {
                    return Err(FetchError::timed_out());
                }
            }
        }
        attempt += 1;
    }
}
