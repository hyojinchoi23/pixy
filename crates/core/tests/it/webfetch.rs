use std::{sync::Arc, time::Duration};

use pixy_agent::types::ToolExecution;
use pixy_ai::types::InputContent;
use pixy_core::core::{
    session_environment::SessionEnvironment,
    tools::{ToolName, create_tool_definition},
};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use crate::{
    session_support::{HarnessOptions, create_harness},
    tool_support::{ToolHarness, run_tool},
};

async fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.ends_with(b"\r\n\r\n") {
        let count = stream.read(&mut buffer).await.unwrap();
        assert_ne!(count, 0);
        request.extend_from_slice(&buffer[..count]);
    }
    String::from_utf8(request).unwrap()
}

#[tokio::test]
async fn fetches_and_checks_redirects_status_and_body_limits() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let origin = format!("http://{address}");
    let waiting = Arc::new(tokio::sync::Notify::new());
    let timeout_started = waiting.clone();
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            let timeout_started = timeout_started.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        return;
                    }
                    request.extend_from_slice(&buffer[..count]);
                }
                let request = std::str::from_utf8(&request).unwrap();
                let mut start_line = request.split_whitespace();
                assert_eq!(start_line.next(), Some("GET"));
                let path = start_line.next().unwrap();
                let (status, headers, body) = match path {
                    "/start" => ("302 Found", "Location: /docs/final\r\n".to_owned(), String::new()),
                    "/ftp-redirect" => ("302 Found", "Location: ftp://example.test/fixture\r\n".to_owned(), String::new()),
                    "/file-redirect" => ("302 Found", "Location: file:///tmp/fixture\r\n".to_owned(), String::new()),
                    "/data-redirect" => ("302 Found", "Location: data:text/plain,fixture\r\n".to_owned(), String::new()),
                    "/userinfo-redirect" => ("302 Found", format!("Location: http://user:test-password@{address}/docs/final\r\n"), String::new()),
                    "/loop" => ("302 Found", "Location: /loop\r\n".to_owned(), String::new()),
                    "/docs/final" => (
                        "200 OK",
                        "Content-Type: text/html\r\n".to_owned(),
                        "<title>Test page</title><header>Outside</header><main><nav>Menu</nav><a href='next'>Next</a></main>".to_owned(),
                    ),
                    "/declared-too-large" => (
                        "200 OK",
                        "Content-Type: text/plain\r\nContent-Length: 5242881\r\n".to_owned(),
                        String::new(),
                    ),
                    "/stream-too-large" => (
                        "200 OK",
                        "Content-Type: text/plain\r\n".to_owned(),
                        "a".repeat(5242881),
                    ),
                    "/timeout" => {
                        timeout_started.notify_one();
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        ("200 OK", "Content-Type: text/plain\r\n".to_owned(), String::new())
                    }
                    _ => ("404 Not Found", String::new(), String::new()),
                };
                let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n");
                if stream.write_all(head.as_bytes()).await.is_ok() {
                    let _ = stream.write_all(body.as_bytes()).await;
                }
            });
        }
    });

    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(vec!["webfetch".to_owned()]),
        ..Default::default()
    })
    .await;
    let state = harness.session.state();
    let tool = state
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "webfetch")
        .unwrap();
    let fetch = |path: &str| {
        (tool.execute)(ToolExecution {
            tool_call_id: "fetch".to_owned(),
            args: json!({"url": format!("{origin}{path}")}),
            signal: None,
            on_update: Arc::new(|_| {}),
        })
    };
    let result = fetch("/start").await.unwrap();
    let expected =
        format!("URL: {origin}/docs/final\nTitle: Test page\n\n[Next]({origin}/docs/next)");
    let Some([InputContent::Text(direct)]) = result.content.as_deref() else {
        panic!("expected a single text result");
    };
    assert_eq!(direct.text, expected);
    let error = fetch("/userinfo-redirect").await.unwrap_err();
    assert_eq!(
        error.message,
        "Invalid webfetch URL. Use an absolute http or https URL."
    );
    for (path, message) in [
        ("/missing", "HTTP 404 Not Found"),
        ("/declared-too-large", "too large"),
        ("/stream-too-large", "too large"),
        ("/ftp-redirect", "Invalid webfetch URL"),
        ("/file-redirect", "Invalid webfetch URL"),
        ("/data-redirect", "Invalid webfetch URL"),
        ("/loop", "too many redirects"),
    ] {
        let error = fetch(path).await.unwrap_err();
        assert!(error.message.contains(message), "{path}: {error}");
    }
    let (timeout, ()) = tokio::join!(fetch("/timeout"), async {
        waiting.notified().await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
    });
    assert!(timeout.unwrap_err().message.contains("timed out"));
    tokio::time::resume();
    server_task.abort();
    server_task.await.unwrap_err();
    let error = fetch("/start").await.unwrap_err();
    assert!(error.message.starts_with("Webfetch network failure:"));
    assert!(error.message.contains("tcp connect error"), "{error}");
}

#[tokio::test]
async fn public_origin_blocks_loopback_redirect_from_a_proxy() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://localhost:{}", proxy.local_addr().unwrap().port());
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&buffer[..count]);
        }
        assert!(request.starts_with(b"GET http://8.8.8.8/start "));
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
    });

    let environment = SessionEnvironment::new(".", ".", move |name| match name {
        "http_proxy" => Some(proxy_url.clone()),
        "no_proxy" => Some("127.0.0.1".to_owned()),
        _ => None,
    });
    let harness = ToolHarness::with_environment(environment);
    let tool = harness.tool(create_tool_definition(
        ToolName::Webfetch,
        &Default::default(),
    ));
    let error = run_tool(&tool, json!({"url": "http://8.8.8.8/start"}), None)
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "Webfetch blocked a redirect or address to a non-public network address."
    );
    server.await.unwrap();
}

#[tokio::test]
async fn redirect_limit_is_cumulative_across_proxy_and_direct_clients() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let direct = format!("http://{address}");
    let proxied = "http://127.0.0.2";
    let server = tokio::spawn(async move {
        for redirects in [10, 11] {
            for hop in 0..=10 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_request(&mut stream).await;
                let via_proxy = hop < 5 || hop == redirects;
                let prefix = if via_proxy { proxied } else { "" };
                assert!(request.starts_with(&format!("GET {prefix}/{redirects}/{hop} ")));
                let has_proxy_auth = request.lines().any(|line| {
                    line.split_once(':')
                        .is_some_and(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
                });
                assert_eq!(has_proxy_auth, via_proxy, "{redirects}/{hop}");
                let response = if hop == redirects {
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK".to_owned()
                } else {
                    let next = hop + 1;
                    let origin = if next < 5 || next == redirects {
                        proxied
                    } else {
                        &direct
                    };
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {origin}/{redirects}/{next}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        }
    });

    let environment = SessionEnvironment::new(".", ".", move |name| match name {
        "http_proxy" => Some(format!("http://test-user:test-password@{address}")),
        "NO_PROXY" => Some("127.0.0.1".to_owned()),
        _ => None,
    });
    let harness = ToolHarness::with_environment(environment);
    let tool = harness.tool(create_tool_definition(
        ToolName::Webfetch,
        &Default::default(),
    ));
    let result = run_tool(&tool, json!({"url": format!("{proxied}/10/0")}), None)
        .await
        .unwrap();
    let Some([InputContent::Text(page)]) = result.content.as_deref() else {
        panic!("expected a single text result");
    };
    assert_eq!(page.text, format!("URL: {proxied}/10/10\n\nOK"));
    let error = run_tool(&tool, json!({"url": format!("{proxied}/11/0")}), None)
        .await
        .unwrap_err();
    assert!(error.message.contains("too many redirects"), "{error}");
    server.await.unwrap();
}

#[tokio::test]
async fn cross_origin_redirect_does_not_send_a_referer() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/private?query=fixture",
        origin.local_addr().unwrap()
    );
    let target = format!("http://{}/final", destination.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut first, _) = origin.accept().await.unwrap();
        let request = read_request(&mut first).await;
        assert!(request.starts_with("GET /private?query=fixture "));
        first.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let (mut second, _) = destination.accept().await.unwrap();
        let request = read_request(&mut second).await;
        assert!(request.starts_with("GET /final "));
        second.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").await.unwrap();
        request
    });

    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(vec!["webfetch".to_owned()]),
        ..Default::default()
    })
    .await;
    let state = harness.session.state();
    let tool = state
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "webfetch")
        .unwrap();
    (tool.execute)(ToolExecution {
        tool_call_id: "fetch".to_owned(),
        args: json!({"url": url}),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap();
    let request = server.await.unwrap();
    assert!(
        !request.lines().any(|line| line
            .split_once(':')
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case("referer"))),
        "{request}"
    );
}
