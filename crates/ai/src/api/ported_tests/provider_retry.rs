use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::{future::BoxFuture, stream};
use tokio_util::sync::CancellationToken;

use crate::types::StreamError;
use crate::utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo};
use crate::utils::provider_retry::{RetryOptions, fetch_with_retries};

type Reply = (u16, Vec<(&'static str, &'static str)>);

struct Sequence {
    replies: Mutex<Vec<Reply>>,
    calls: AtomicUsize,
}

impl Sequence {
    fn new(replies: Vec<Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Fetch for Sequence {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut replies = self.replies.lock().expect("replies");
        let (status, headers) = if replies.len() > 1 {
            replies.remove(0)
        } else {
            replies[0].clone()
        };
        Box::pin(async move {
            let headers: HttpHeaders = headers
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect();
            Ok(HttpResponse {
                info: HttpResponseInfo { status, headers },
                body: Some(Box::pin(stream::once(async {
                    Ok(Bytes::from_static(b"{\"error\":{\"message\":\"failed\"}}"))
                }))),
            })
        })
    }
}

fn request() -> HttpRequest {
    HttpRequest {
        method: "POST".into(),
        url: "https://example.test/v1".into(),
        headers: HttpHeaders::new(),
        body: serde_json::Value::Null,
        body_bytes: None,
    }
}

fn options(
    max_retries: u32,
    max_delay: Option<u64>,
    signal: Option<&CancellationToken>,
) -> RetryOptions<'_> {
    RetryOptions {
        no_retry_statuses: &[],
        max_retries,
        max_retry_delay_ms: max_delay,
        timeout_ms: 600_000,
        signal,
        error_prefix: None,
    }
}

async fn run(
    fetch: &Arc<Sequence>,
    options: RetryOptions<'_>,
    seen: Option<Arc<Mutex<Vec<HttpResponseInfo>>>>,
) -> Result<u16, StreamError> {
    fetch_with_retries(fetch.as_ref(), &request(), options, move |info| {
        let seen = seen.clone();
        async move {
            if let Some(seen) = seen {
                seen.lock().expect("seen").push(info);
            }
            Ok(())
        }
    })
    .await
    .map(|response| response.info.status)
}

#[tokio::test(start_paused = true)]
async fn retries_retryable_provider_errors() {
    let fetch = Sequence::new(vec![(429, vec![("retry-after-ms", "1000")]), (200, vec![])]);
    let task = {
        let fetch = fetch.clone();
        tokio::spawn(async move { run(&fetch, options(1, None, None), None).await })
    };
    tokio::time::sleep(Duration::from_millis(999)).await;
    assert_eq!(fetch.calls(), 1);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(task.await.expect("task").expect("ok"), 200);
    assert_eq!(fetch.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_errors_the_provider_marks_as_non_retryable() {
    let fetch = Sequence::new(vec![(429, vec![("x-should-retry", "false")])]);
    assert!(run(&fetch, options(2, None, None), None).await.is_err());
    assert_eq!(fetch.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn does_not_retry_statuses_listed_in_no_retry_statuses() {
    let fetch = Sequence::new(vec![(504, vec![("retry-after-ms", "0")])]);
    let mut listed = options(2, None, None);
    listed.no_retry_statuses = &[504];
    assert!(run(&fetch, listed, None).await.is_err());
    assert_eq!(fetch.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn rejects_a_provider_requested_retry_delay_above_the_limit() {
    let fetch = Sequence::new(vec![(429, vec![("retry-after", "277403")])]);
    let error = run(&fetch, options(1, Some(1000), None), None)
        .await
        .expect_err("error");
    assert!(
        error
            .message
            .contains("Server requested 277403s retry delay (max: 1s)"),
        "{}",
        error.message
    );
    assert_eq!(fetch.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn allows_disabling_the_provider_requested_retry_delay_cap() {
    let fetch = Sequence::new(vec![(429, vec![("retry-after", "2")]), (200, vec![])]);
    let task = {
        let fetch = fetch.clone();
        tokio::spawn(async move { run(&fetch, options(1, Some(0), None), None).await })
    };
    tokio::time::sleep(Duration::from_millis(1999)).await;
    assert_eq!(fetch.calls(), 1);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(task.await.expect("task").expect("ok"), 200);
    assert_eq!(fetch.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn aborts_a_provider_requested_retry_delay() {
    let fetch = Sequence::new(vec![(429, vec![("retry-after", "277403")])]);
    let signal = CancellationToken::new();
    let task = {
        let fetch = fetch.clone();
        let signal = signal.clone();
        tokio::spawn(async move { run(&fetch, options(2, Some(0), Some(&signal)), None).await })
    };
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fetch.calls(), 1);
    signal.cancel();
    let error = task.await.expect("task").expect_err("aborted");
    assert_eq!(error.name, "AbortError");
    assert_eq!(fetch.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn reports_each_failed_attempt_s_status_and_headers_before_retrying() {
    let fetch = Sequence::new(vec![
        (429, vec![("retry-after-ms", "0")]),
        (503, vec![("retry-after-ms", "0")]),
        (200, vec![]),
    ]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let status = run(&fetch, options(2, None, None), Some(seen.clone()))
        .await
        .expect("ok");
    assert_eq!(status, 200);
    let seen: Vec<(u16, Option<String>)> = seen
        .lock()
        .expect("seen")
        .iter()
        .take(2)
        .map(|info| (info.status, info.headers.get("retry-after-ms").cloned()))
        .collect();
    assert_eq!(
        seen,
        vec![(429, Some("0".to_owned())), (503, Some("0".to_owned()))]
    );
}

#[tokio::test(start_paused = true)]
async fn reports_the_final_non_retryable_failure() {
    let fetch = Sequence::new(vec![(400, vec![("x-request-id", "req-1")])]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    assert!(
        run(&fetch, options(2, None, None), Some(seen.clone()))
            .await
            .is_err()
    );
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].status, 400);
    assert_eq!(
        seen[0].headers.get("x-request-id").map(String::as_str),
        Some("req-1")
    );
}

#[tokio::test(start_paused = true)]
async fn fails_the_request_with_the_callback_s_error_when_the_callback_throws() {
    let fetch = Sequence::new(vec![(429, vec![("retry-after-ms", "0")])]);
    let result = fetch_with_retries(
        fetch.as_ref(),
        &request(),
        options(2, None, None),
        |_| async { Err(StreamError::new("callback failed")) },
    )
    .await;
    assert_eq!(result.err().expect("error").message, "callback failed");
    assert_eq!(fetch.calls(), 1);
}

struct Failing;

impl Fetch for Failing {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(async { Err(StreamError::new("Connection error.")) })
    }
}

#[tokio::test(start_paused = true)]
async fn does_not_report_failures_without_an_http_status() {
    let reported = Arc::new(AtomicUsize::new(0));
    let counter = reported.clone();
    let result = fetch_with_retries(&Failing, &request(), options(0, None, None), move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    })
    .await;
    assert_eq!(result.err().expect("error").message, "Connection error.");
    assert_eq!(reported.load(Ordering::SeqCst), 0);
}

struct Hanging;

impl Fetch for Hanging {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        Box::pin(futures::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn does_not_report_a_failure_after_the_request_was_aborted() {
    let signal = CancellationToken::new();
    signal.cancel();
    let reported = Arc::new(AtomicUsize::new(0));
    let counter = reported.clone();
    let result = fetch_with_retries(
        &Hanging,
        &request(),
        options(0, None, Some(&signal)),
        move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    )
    .await;
    assert_eq!(result.err().expect("error").name, "AbortError");
    assert_eq!(reported.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn prefixes_http_body_errors_once_after_the_last_attempt() {
    let fetch = Sequence::new(vec![(403, vec![])]);
    let mut options = options(2, None, None);
    options.error_prefix = Some("OpenAI API error");
    let error = run(&fetch, options, None).await.expect_err("http error");
    assert_eq!(error.name, "APIError");
    assert_eq!(
        error.message,
        r#"OpenAI API error (403): {"message":"failed"}"#
    );
    assert_eq!(fetch.calls(), 1);
}
