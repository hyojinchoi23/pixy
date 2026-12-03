use std::time::Duration;

use pixy_core::utils::management_http::{FetchRequest, FetchRetryOptions, fetch_with_retry};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::fakes::{ScriptedFetcher, Step};

#[tokio::test]
async fn retries_a_transient_transport_failure_once() {
    let fetcher = ScriptedFetcher::new(vec![
        Step::failure("fetch failed"),
        Step::failure("fetch failed"),
        Step::json(json!({ "ok": true })),
    ]);
    let response = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        None,
        &FetchRetryOptions::default(),
    )
    .await
    .unwrap();
    assert!(response.ok());
    assert_eq!(fetcher.calls(), 3);
}

#[tokio::test]
async fn shares_the_timeout_budget_across_attempts() {
    let fetcher = ScriptedFetcher::new(vec![
        Step::failure("fetch failed"),
        Step::json(json!({ "ok": true })),
    ]);
    let options = FetchRetryOptions {
        timeout: Some(Duration::from_millis(1000)),
        ..FetchRetryOptions::default()
    };
    let response = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        None,
        &options,
    )
    .await
    .unwrap();
    assert!(response.ok());
    assert_eq!(fetcher.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn shared_timeout_ends_the_whole_retry_loop() {
    let fetcher = ScriptedFetcher::repeating(Step::Hang);
    let options = FetchRetryOptions {
        timeout: Some(Duration::from_millis(1000)),
        ..FetchRetryOptions::default()
    };
    let error = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        None,
        &options,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.name, "TimeoutError");
    assert_eq!(fetcher.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn retries_an_attempt_timeout() {
    let fetcher = ScriptedFetcher::new(vec![Step::Hang, Step::json(json!({ "ok": true }))]);
    let options = FetchRetryOptions {
        attempt_timeout: Some(Duration::from_millis(4000)),
        ..FetchRetryOptions::default()
    };
    let response = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        None,
        &options,
    )
    .await
    .unwrap();
    assert!(response.ok());
    assert_eq!(fetcher.calls(), 2);
}

#[tokio::test]
async fn retries_transient_http_responses_and_returns_the_successful_response() {
    let fetcher = ScriptedFetcher::new(vec![
        Step::status(503, "busy"),
        Step::json(json!({ "ok": true })),
    ]);
    let response = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        None,
        &FetchRetryOptions::default(),
    )
    .await
    .unwrap();
    assert!(response.ok());
    assert_eq!(fetcher.calls(), 2);
}

#[tokio::test]
async fn does_not_retry_caller_cancellation() {
    let fetcher = ScriptedFetcher::repeating(Step::json(json!({})));
    let signal = CancellationToken::new();
    signal.cancel();
    let result = fetch_with_retry(
        &fetcher,
        FetchRequest::new("https://example.test"),
        Some(&signal),
        &FetchRetryOptions::default(),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fetcher.calls(), 0);
}
