use std::time::Duration;

use pixy_core::{
    core::session_environment::SessionEnvironment,
    utils::management_http::{FetchRequest, FetchRetryOptions, fetch_with_retry},
};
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
    assert_eq!(
        error.to_string(),
        "The operation was aborted due to timeout"
    );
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
    let error = result.err().unwrap();
    assert_eq!(error.name, "AbortError");
    assert_eq!(error.to_string(), "This operation was aborted");
    assert_eq!(fetcher.calls(), 0);
}

#[tokio::test]
async fn tunnels_plain_http_management_requests_with_connect() {
    assert_eq!(
        failed_proxy_connect("HTTP_PROXY", "http://origin.invalid/version").await,
        "CONNECT origin.invalid:80 HTTP/1.1"
    );
}

#[tokio::test]
async fn tunnels_https_management_requests_with_connect() {
    assert!(
        failed_proxy_connect("HTTPS_PROXY", "https://origin.invalid/version")
            .await
            .starts_with("CONNECT ")
    );
}

async fn failed_proxy_connect(proxy_key: &'static str, target: &str) -> String {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    use pixy_core::utils::management_http::{Fetcher, ReqwestFetcher};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).unwrap();
        let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
        let _ = sent.send(text.lines().next().unwrap_or("").to_owned());
        let _ = stream.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        );
    });
    let proxy = format!("http://127.0.0.1:{port}");
    let environment = SessionEnvironment::new("/work", "/home", move |name| {
        (name == proxy_key).then(|| proxy.clone())
    });
    let fetcher = ReqwestFetcher::for_environment(&environment).unwrap();

    assert!(fetcher.fetch(FetchRequest::new(target)).await.is_err());
    received.recv().unwrap()
}
