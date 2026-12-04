use std::cmp::Ordering;

use pixy_core::{
    core::session_environment::SessionEnvironment,
    utils::{
        management_http::FetchError,
        version_check::{
            LatestPiRelease, LatestReleaseOptions, check_for_new_pi_version,
            compare_package_versions, format_version_check_error, get_latest_pi_release,
            get_latest_pi_version, is_newer_package_version,
        },
    },
};
use pixy_identity::ENV_SKIP_VERSION_CHECK;
use serde_json::json;

use super::fakes::{ScriptedFetcher, Step};

fn environment(variables: &'static [(&'static str, &'static str)]) -> SessionEnvironment {
    SessionEnvironment::new("/", "/", move |name| {
        variables
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

fn release(version: &str) -> LatestPiRelease {
    LatestPiRelease {
        version: version.to_owned(),
        package_name: None,
        note: None,
    }
}

#[test]
fn compares_package_versions() {
    assert_eq!(
        compare_package_versions("0.70.6", "0.70.5"),
        Some(Ordering::Greater)
    );
    assert_eq!(
        compare_package_versions("0.70.5", "0.70.5"),
        Some(Ordering::Equal)
    );
    assert_eq!(
        compare_package_versions("0.70.4", "0.70.5"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_package_versions("5.0.0-beta.20", "5.0.0-beta.9"),
        Some(Ordering::Greater)
    );
    assert!(!is_newer_package_version("0.70.5", "0.70.5"));
    assert!(is_newer_package_version("0.70.6", "0.70.5"));
}

#[tokio::test]
async fn returns_only_newer_versions() {
    let fetcher = ScriptedFetcher::repeating(Step::json(json!({ "version": "1.2.3" })));
    let env = environment(&[]);
    assert_eq!(
        check_for_new_pi_version(&fetcher, &env, "1.2.3").await,
        None
    );
    assert_eq!(
        check_for_new_pi_version(&fetcher, &env, "1.2.2").await,
        Some(release("1.2.3"))
    );
}

#[tokio::test]
async fn uses_the_pi_dev_version_check_api_with_a_pi_user_agent() {
    let fetcher = ScriptedFetcher::repeating(Step::json(json!({ "version": "1.2.4" })));
    let version = get_latest_pi_version(
        &fetcher,
        &environment(&[]),
        "1.2.3",
        &LatestReleaseOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(version.as_deref(), Some("1.2.4"));
    let requests = fetcher.requests.lock().unwrap();
    assert_eq!(requests[0].url, "https://pi.dev/api/latest-version");
    let header = |name: &str| {
        requests[0]
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    assert!(header("User-Agent").unwrap().starts_with("pi/1.2.3 "));
    assert_eq!(header("accept").as_deref(), Some("application/json"));
}

#[tokio::test]
async fn retries_a_transient_version_request_when_explicitly_requested() {
    let fetcher = ScriptedFetcher::new(vec![
        Step::failure("fetch failed"),
        Step::failure("fetch failed"),
        Step::json(json!({ "version": "1.2.4" })),
    ]);
    let options = LatestReleaseOptions {
        retry: true,
        ..LatestReleaseOptions::default()
    };
    let found = get_latest_pi_release(&fetcher, &environment(&[]), "1.2.3", &options)
        .await
        .unwrap();
    assert_eq!(found, Some(release("1.2.4")));
    assert_eq!(fetcher.calls(), 3);
}

#[tokio::test]
async fn keeps_automatic_version_checks_to_one_request() {
    let fetcher = ScriptedFetcher::repeating(Step::failure("fetch failed"));
    assert_eq!(
        check_for_new_pi_version(&fetcher, &environment(&[]), "1.2.3").await,
        None
    );
    assert_eq!(fetcher.calls(), 1);
}

#[test]
fn formats_nested_network_error_details() {
    let error = FetchError::new("fetch failed").with_cause(FetchError::aggregate(vec![
        FetchError::new("connect timeout").with_code("ETIMEDOUT"),
        FetchError::new("network unreachable").with_code("ENETUNREACH"),
    ]));
    assert_eq!(
        format_version_check_error(&error),
        "fetch failed (ETIMEDOUT, ENETUNREACH)"
    );
}

#[tokio::test]
async fn returns_the_active_package_metadata_from_the_version_check_api() {
    let fetcher = ScriptedFetcher::repeating(Step::json(
        json!({ "packageName": "@new-scope/pi", "version": "1.2.4" }),
    ));
    let found = get_latest_pi_release(
        &fetcher,
        &environment(&[]),
        "1.2.3",
        &LatestReleaseOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        found,
        Some(LatestPiRelease {
            version: "1.2.4".into(),
            package_name: Some("@new-scope/pi".into()),
            note: None,
        })
    );
}

#[tokio::test]
async fn returns_update_notes_from_the_version_check_api() {
    let fetcher = ScriptedFetcher::repeating(Step::json(
        json!({ "note": " **Read this** ", "version": "1.2.4" }),
    ));
    let found = get_latest_pi_release(
        &fetcher,
        &environment(&[]),
        "1.2.3",
        &LatestReleaseOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        found,
        Some(LatestPiRelease {
            version: "1.2.4".into(),
            package_name: None,
            note: Some("**Read this**".into()),
        })
    );
}

#[tokio::test]
async fn skips_automatic_api_calls_when_version_checks_are_disabled() {
    let fetcher = ScriptedFetcher::repeating(Step::json(json!({ "version": "1.2.4" })));
    let env = environment(&[(ENV_SKIP_VERSION_CHECK, "1")]);
    assert_eq!(
        check_for_new_pi_version(&fetcher, &env, "1.2.3").await,
        None
    );
    assert_eq!(fetcher.calls(), 0);
}

#[tokio::test]
async fn allows_direct_api_calls_when_automatic_version_checks_are_disabled() {
    let fetcher = ScriptedFetcher::repeating(Step::json(json!({ "version": "1.2.4" })));
    let env = environment(&[(ENV_SKIP_VERSION_CHECK, "1")]);
    let version = get_latest_pi_version(&fetcher, &env, "1.2.3", &LatestReleaseOptions::default())
        .await
        .unwrap();
    assert_eq!(version.as_deref(), Some("1.2.4"));
    assert_eq!(fetcher.calls(), 1);
}

#[tokio::test]
async fn sends_the_version_check_through_the_session_proxy() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    use pixy_core::utils::management_http::ReqwestFetcher;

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
        (name == "HTTPS_PROXY").then(|| proxy.clone())
    });
    let fetcher = ReqwestFetcher::for_environment(&environment).unwrap();

    let result = get_latest_pi_release(
        &fetcher,
        &environment,
        "1.0.0",
        &LatestReleaseOptions {
            retry: false,
            timeout: Some(std::time::Duration::from_secs(5)),
        },
    )
    .await;

    assert!(result.is_err());
    assert!(received.recv().unwrap().starts_with("CONNECT "));
}

#[tokio::test]
async fn tunnels_plain_http_management_requests_with_connect() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    use pixy_core::utils::management_http::{FetchRequest, Fetcher, ReqwestFetcher};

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
        (name == "HTTP_PROXY").then(|| proxy.clone())
    });
    let fetcher = ReqwestFetcher::for_environment(&environment).unwrap();

    let result = fetcher
        .fetch(FetchRequest::new("http://origin.invalid/version"))
        .await;

    assert!(result.is_err());
    assert_eq!(
        received.recv().unwrap(),
        "CONNECT origin.invalid:80 HTTP/1.1"
    );
}
