use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::StreamExt;
use pixy_ai::utils::http::{
    Fetch, HttpConfig, HttpHeaders, HttpRequest, ProxyConfig, ReqwestFetch,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type Lines = Arc<Mutex<Vec<String>>>;

async fn serve(body: &'static str, body_delay: Duration) -> (u16, Lines) {
    serve_with(body, body_delay, false, None).await
}

async fn tunnel_proxy() -> (u16, Lines) {
    serve_with("", Duration::ZERO, true, None).await
}

async fn serve_with(
    body: &'static str,
    body_delay: Duration,
    tunnel: bool,
    redirect: Option<String>,
) -> (u16, Lines) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let lines: Lines = Arc::default();
    let seen = lines.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            let redirect = redirect.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0_u8; 2048];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                seen.lock().unwrap().push(text.clone());
                if let Some(target) = text
                    .strip_prefix("CONNECT ")
                    .and_then(|rest| rest.split_whitespace().next())
                {
                    if !tunnel {
                        let _ = stream
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await;
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                    return;
                }
                if let Some(location) = redirect {
                    let head = format!(
                        "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    return;
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.flush().await;
                tokio::time::sleep(body_delay).await;
                let _ = stream.write_all(body.as_bytes()).await;
            });
        }
    });
    (port, lines)
}

fn first_line(head: &str) -> &str {
    head.lines().next().unwrap_or("")
}

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

fn proxy_for(config: &ProxyConfig, target: &str) -> Option<String> {
    config
        .proxy_for(&reqwest::Url::parse(target).unwrap())
        .map(ToString::to_string)
}

fn get(target: String) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url: target,
        headers: HttpHeaders::new(),
        body: serde_json::Value::Null,
        body_bytes: None,
    }
}

fn client(proxy: ProxyConfig, idle_timeout_ms: Option<u64>) -> ReqwestFetch {
    ReqwestFetch::with_config(&HttpConfig {
        proxy,
        idle_timeout_ms,
        ..Default::default()
    })
    .unwrap()
}

async fn read_body(fetch: &ReqwestFetch, target: String) -> Result<String, String> {
    let response = fetch.fetch(&get(target)).await.map_err(|e| e.message)?;
    let mut body = response.body.unwrap();
    let mut text = Vec::new();
    while let Some(chunk) = body.next().await {
        text.extend_from_slice(&chunk.map_err(|e| e.message)?);
    }
    Ok(String::from_utf8(text).unwrap())
}

#[test]
fn prefers_lowercase_then_uppercase_then_the_setting() {
    let lookup = env(&[
        ("http_proxy", "http://lower:1"),
        ("HTTP_PROXY", "http://upper:2"),
        ("HTTPS_PROXY", "http://upper-https:3"),
    ]);
    let config = ProxyConfig::resolve(Some("http://setting:4"), &lookup).unwrap();
    assert_eq!(
        proxy_for(&config, "http://example.com/"),
        Some("http://lower:1/".into())
    );
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://upper-https:3/".into())
    );

    let config = ProxyConfig::resolve(Some("  http://setting:4  "), &env(&[])).unwrap();
    assert_eq!(
        proxy_for(&config, "http://example.com/"),
        Some("http://setting:4/".into())
    );
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://setting:4/".into())
    );

    let config = ProxyConfig::resolve(
        Some("http://setting:4"),
        &env(&[("HTTP_PROXY", "http://env:5")]),
    )
    .unwrap();
    assert_eq!(
        proxy_for(&config, "http://example.com/"),
        Some("http://env:5/".into())
    );
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://setting:4/".into())
    );
}

#[test]
fn falls_back_to_the_http_proxy_for_https_and_ignores_empty_values() {
    let config = ProxyConfig::resolve(None, &env(&[("HTTP_PROXY", "http://p:1")])).unwrap();
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://p:1/".into())
    );

    let config = ProxyConfig::resolve(Some("   "), &env(&[("HTTP_PROXY", "")])).unwrap();
    assert!(config.is_empty());

    let config = ProxyConfig::resolve(
        None,
        &env(&[
            ("https_proxy", ""),
            ("HTTPS_PROXY", "http://upper:9"),
            ("HTTP_PROXY", "http://p:1"),
        ]),
    )
    .unwrap();
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://p:1/".into())
    );
}

#[test]
fn rejects_a_proxy_that_is_not_an_http_url() {
    for bad in ["not a url", "socks5://127.0.0.1:1080", "proxy:3128"] {
        let error = ProxyConfig::resolve(None, &env(&[("HTTPS_PROXY", bad)])).unwrap_err();
        assert_eq!(error.name, "TypeError", "{bad}");
    }
}

#[test]
fn matches_no_proxy_entries_like_undici() {
    let config = ProxyConfig::resolve(
        None,
        &env(&[
            ("HTTP_PROXY", "http://p:1"),
            (
                "no_proxy",
                "internal.test, .corp.test\t*.wild.test,[::1]:8443 local.test:81",
            ),
            ("NO_PROXY", "ignored.test"),
        ]),
    )
    .unwrap();
    let proxied = |target: &str| proxy_for(&config, target).is_some();
    assert!(!proxied("http://internal.test/"));
    assert!(!proxied("http://a.internal.test/"));
    assert!(!proxied("http://corp.test/"));
    assert!(!proxied("http://x.corp.test/"));
    assert!(!proxied("http://x.wild.test/"));
    assert!(proxied("http://wild.test/"));
    assert!(!proxied("http://[::1]:8443/"));
    assert!(proxied("http://[::1]:9000/"));
    assert!(!proxied("http://local.test:81/"));
    assert!(proxied("http://local.test/"));
    assert!(proxied("http://notinternal.test/"));
    assert!(proxied("http://ignored.test/"));

    let all = ProxyConfig::resolve(
        None,
        &env(&[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "*")]),
    )
    .unwrap();
    assert!(proxy_for(&all, "http://anything.test/").is_none());
    let one_port = ProxyConfig::resolve(
        None,
        &env(&[("HTTP_PROXY", "http://p:1"), ("NO_PROXY", "*:80")]),
    )
    .unwrap();
    assert!(proxy_for(&one_port, "http://anything.test/").is_none());
    assert!(proxy_for(&one_port, "http://anything.test:81/").is_some());
}

#[tokio::test]
async fn tunnels_proxied_http_origins_with_connect() {
    let (origin, origin_lines) = serve("from origin", Duration::ZERO).await;
    let (proxy_port, proxy_lines) = tunnel_proxy().await;
    let proxy = ProxyConfig::resolve(
        None,
        &env(&[("HTTP_PROXY", &format!("http://127.0.0.1:{proxy_port}"))]),
    )
    .unwrap();

    let body = read_body(
        &client(proxy, None),
        format!("http://127.0.0.1:{origin}/v1/x?a=1"),
    )
    .await;

    assert_eq!(body.unwrap(), "from origin");
    assert_eq!(
        first_line(&proxy_lines.lock().unwrap()[0]),
        format!("CONNECT 127.0.0.1:{origin} HTTP/1.1")
    );
    assert_eq!(
        first_line(&origin_lines.lock().unwrap()[0]),
        "GET /v1/x?a=1 HTTP/1.1"
    );
}

#[tokio::test]
async fn follows_redirects_through_the_proxy() {
    let (target, target_lines) = serve("final", Duration::ZERO).await;
    let (origin, _) = serve_with(
        "",
        Duration::ZERO,
        false,
        Some(format!("http://127.0.0.1:{target}/moved")),
    )
    .await;
    let (proxy_port, proxy_lines) = tunnel_proxy().await;
    let proxy =
        ProxyConfig::resolve(Some(&format!("http://127.0.0.1:{proxy_port}")), &env(&[])).unwrap();

    let body = read_body(
        &client(proxy, None),
        format!("http://127.0.0.1:{origin}/start"),
    )
    .await;

    assert_eq!(body.unwrap(), "final");
    assert_eq!(
        first_line(&target_lines.lock().unwrap()[0]),
        "GET /moved HTTP/1.1"
    );
    assert_eq!(proxy_lines.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn sends_decoded_proxy_credentials_for_tunnels() {
    use base64::Engine;

    let expected = |text: &str| {
        format!(
            "proxy-authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode(text)
        )
    };
    for (userinfo, decoded) in [("us%40er:p%3Aw", "us@er:p:w"), ("solo", "solo:")] {
        let (origin, _) = serve("ok", Duration::ZERO).await;
        let (proxy_port, proxy_lines) = tunnel_proxy().await;
        let proxy = ProxyConfig::resolve(
            None,
            &env(&[(
                "HTTP_PROXY",
                &format!("http://{userinfo}@127.0.0.1:{proxy_port}"),
            )]),
        )
        .unwrap();
        let body = read_body(&client(proxy, None), format!("http://127.0.0.1:{origin}/")).await;
        assert_eq!(body.unwrap(), "ok");
        let head = proxy_lines.lock().unwrap()[0].to_ascii_lowercase();
        assert!(
            head.contains(&expected(decoded).to_ascii_lowercase()),
            "{head}"
        );

        let (https_proxy_port, https_lines) = serve("unused", Duration::ZERO).await;
        let proxy = ProxyConfig::resolve(
            None,
            &env(&[(
                "HTTPS_PROXY",
                &format!("http://{userinfo}@127.0.0.1:{https_proxy_port}"),
            )]),
        )
        .unwrap();
        let _ = read_body(&client(proxy, None), "https://origin.invalid/".into()).await;
        let head = https_lines.lock().unwrap()[0].to_ascii_lowercase();
        assert!(
            head.contains(&expected(decoded).to_ascii_lowercase()),
            "{head}"
        );
    }
}

#[tokio::test]
async fn asks_the_proxy_to_connect_for_https_origins() {
    let (port, lines) = serve("unused", Duration::ZERO).await;
    let proxy = ProxyConfig::resolve(Some(&format!("http://127.0.0.1:{port}")), &env(&[])).unwrap();

    let result = read_body(&client(proxy, None), "https://origin.invalid/v1".into()).await;

    assert!(result.is_err());
    assert_eq!(
        first_line(&lines.lock().unwrap()[0]),
        "CONNECT origin.invalid:443 HTTP/1.1"
    );
}

#[tokio::test]
async fn goes_direct_for_hosts_in_no_proxy() {
    let (origin, origin_lines) = serve("direct", Duration::ZERO).await;
    let (proxy_port, proxy_lines) = serve("proxied", Duration::ZERO).await;
    let proxy = ProxyConfig::resolve(
        None,
        &env(&[
            ("HTTP_PROXY", &format!("http://127.0.0.1:{proxy_port}")),
            ("NO_PROXY", "127.0.0.1"),
        ]),
    )
    .unwrap();

    let body = read_body(&client(proxy, None), format!("http://127.0.0.1:{origin}/x")).await;

    assert_eq!(body.unwrap(), "direct");
    assert_eq!(
        first_line(&origin_lines.lock().unwrap()[0]),
        "GET /x HTTP/1.1"
    );
    assert!(proxy_lines.lock().unwrap().is_empty());
}

#[tokio::test]
async fn bounds_body_reads_by_the_idle_timeout_and_zero_disables_it() {
    let (port, _) = serve("late", Duration::from_millis(600)).await;
    let target = format!("http://127.0.0.1:{port}/");

    let bounded = client(ProxyConfig::default(), Some(100));
    assert!(read_body(&bounded, target.clone()).await.is_err());

    let unbounded = client(ProxyConfig::default(), Some(0));
    assert_eq!(read_body(&unbounded, target).await.unwrap(), "late");
}

#[tokio::test]
async fn sends_oauth_token_requests_through_the_session_proxy() {
    use pixy_ai::auth::{
        context::EnvContext,
        oauth::anthropic::AnthropicOAuth,
        types::{OAuthAuth, OAuthCredential},
    };
    use tokio_util::sync::CancellationToken;

    let (port, lines) = serve("unused", Duration::ZERO).await;
    let proxy_url = format!("http://127.0.0.1:{port}");
    let context = Arc::new(EnvContext::new(
        move |name: &str| (name == "HTTPS_PROXY").then(|| proxy_url.clone()),
        None,
    ));
    let oauth = AnthropicOAuth::system(context).unwrap();
    let credential = OAuthCredential {
        refresh: "refresh-token".into(),
        access: "old".into(),
        expires: 0.0,
        extra: Default::default(),
    };

    let result = oauth.refresh(&credential, &CancellationToken::new()).await;

    assert!(result.is_err());
    assert_eq!(
        first_line(&lines.lock().unwrap()[0]),
        "CONNECT platform.claude.com:443 HTTP/1.1"
    );
}

#[tokio::test]
async fn takes_the_global_setting_for_oauth_when_the_environment_has_none() {
    use pixy_ai::auth::{context::EnvContext, types::AuthContext};

    let context = EnvContext::new(|_: &str| None, None)
        .with_http(Some("http://setting-proxy:3128".into()), Some(0));
    let config = context.http_config().unwrap();

    assert_eq!(
        proxy_for(&config.proxy, "https://example.com/"),
        Some("http://setting-proxy:3128/".into())
    );
    assert_eq!(config.idle_timeout_ms, Some(0));
}

#[tokio::test]
async fn tunnels_proxied_http_origins_through_a_tls_proxy() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    let (origin, origin_lines) = serve("from origin", Duration::ZERO).await;
    let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let certificate_der = key.cert.der().to_vec();
    let server_config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(certificate_der.clone())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.key_pair.serialize_der())),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let seen: Lines = Arc::default();
    let recorded = seen.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let recorded = recorded.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    return;
                };
                let mut buffer = [0_u8; 2048];
                let Ok(read) = stream.read(&mut buffer).await else {
                    return;
                };
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let target = text
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                recorded.lock().unwrap().push(text);
                let Ok(mut upstream) = tokio::net::TcpStream::connect(&target).await else {
                    return;
                };
                let _ = stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await;
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
            });
        }
    });
    let proxy = ProxyConfig::resolve(
        None,
        &env(&[("HTTP_PROXY", &format!("https://127.0.0.1:{proxy_port}"))]),
    )
    .unwrap();
    let fetch = ReqwestFetch::with_config(&HttpConfig {
        proxy,
        idle_timeout_ms: None,
        extra_ca_der: Arc::new(vec![certificate_der]),
    })
    .unwrap();

    let body = read_body(&fetch, format!("http://127.0.0.1:{origin}/v1")).await;

    assert_eq!(body.unwrap(), "from origin");
    assert_eq!(
        first_line(&seen.lock().unwrap()[0]),
        format!("CONNECT 127.0.0.1:{origin} HTTP/1.1")
    );
    assert_eq!(
        first_line(&origin_lines.lock().unwrap()[0]),
        "GET /v1 HTTP/1.1"
    );
}

#[tokio::test]
async fn falls_back_to_the_session_http_config_for_provider_requests() {
    use pixy_ai::types::StreamOptions;
    use pixy_ai::utils::http::fetch_for_options;

    let (origin, _) = serve("direct", Duration::ZERO).await;
    let (proxy_port, proxy_lines) = tunnel_proxy().await;
    let options = StreamOptions {
        http: Some(HttpConfig {
            proxy: ProxyConfig::resolve(Some(&format!("http://127.0.0.1:{proxy_port}")), &env(&[]))
                .unwrap(),
            ..Default::default()
        }),
        ..Default::default()
    };

    let body = read_body(
        &fetch_for_options(&options).unwrap(),
        format!("http://127.0.0.1:{origin}/"),
    )
    .await;

    assert_eq!(body.unwrap(), "direct");
    assert_eq!(proxy_lines.lock().unwrap().len(), 1);
}

#[test]
fn keeps_proxy_credentials_out_of_errors_and_debug_output() {
    let error = ProxyConfig::resolve(
        None,
        &env(&[("HTTPS_PROXY", "socks5://user:s3cret-pass@proxy.test:1080")]),
    )
    .unwrap_err();
    assert!(!error.message.contains("s3cret-pass"), "{}", error.message);

    let config = ProxyConfig::resolve(
        None,
        &env(&[("HTTPS_PROXY", "http://user:s3cret-pass@proxy.test:3128")]),
    )
    .unwrap();
    let shown = format!(
        "{config:?} {:?}",
        HttpConfig {
            proxy: config.clone(),
            ..Default::default()
        }
    );
    assert!(!shown.contains("s3cret-pass"), "{shown}");
    assert!(shown.contains("proxy.test"), "{shown}");
}

#[test]
fn never_bypasses_the_proxy_for_a_no_proxy_port_outside_the_port_range() {
    let config = ProxyConfig::resolve(
        None,
        &env(&[
            ("HTTP_PROXY", "http://p:1"),
            ("NO_PROXY", "example.test:65536,[::1]:99999"),
        ]),
    )
    .unwrap();
    assert!(proxy_for(&config, "http://example.test/").is_some());
    assert!(proxy_for(&config, "http://example.test:8080/").is_some());
    assert!(proxy_for(&config, "http://[::1]:80/").is_some());
}

#[test]
fn reads_the_proxy_from_raw_env_in_a_custom_auth_context() {
    use pixy_ai::auth::types::AuthContext;

    struct Custom;
    impl AuthContext for Custom {
        fn env(&self, name: &str) -> Option<String> {
            (name == "HTTPS_PROXY").then(|| "http://custom-proxy:3128".to_owned())
        }
    }

    let config = Custom.http_config().unwrap();

    assert_eq!(
        proxy_for(&config.proxy, "https://example.com/"),
        Some("http://custom-proxy:3128/".into())
    );
}

#[tokio::test]
async fn drops_credential_headers_when_a_redirect_changes_the_origin() {
    let (target, target_lines) = serve("final", Duration::ZERO).await;
    let (origin, _) = serve_with(
        "",
        Duration::ZERO,
        false,
        Some(format!("http://127.0.0.1:{target}/moved")),
    )
    .await;
    let fetch = client(ProxyConfig::default(), None);
    let mut request = get(format!("http://127.0.0.1:{origin}/start"));
    for (name, value) in [
        ("x-api-key", "k1"),
        ("x-goog-api-key", "k2"),
        ("api-key", "k3"),
        ("authorization", "Bearer t"),
        ("cookie", "a=b"),
        ("x-keep", "yes"),
    ] {
        request.headers.insert(name.into(), value.into());
    }

    let response = fetch.fetch(&request).await.unwrap();

    assert_eq!(response.info.status, 200);
    let head = target_lines.lock().unwrap()[0].to_ascii_lowercase();
    for name in [
        "x-api-key",
        "x-goog-api-key",
        "api-key",
        "authorization",
        "cookie",
    ] {
        assert!(!head.contains(&format!("{name}:")), "{name} leaked: {head}");
    }
    assert!(head.contains("x-keep: yes"), "{head}");
}

#[tokio::test]
async fn keeps_redirects_off_for_the_credential_client() {
    use pixy_ai::{types::StreamOptions, utils::http::fetch_for_options_without_redirects};

    let (target, _) = serve("final", Duration::ZERO).await;
    let (origin, _) = serve_with(
        "",
        Duration::ZERO,
        false,
        Some(format!("http://127.0.0.1:{target}/moved")),
    )
    .await;
    let options = StreamOptions {
        http: Some(HttpConfig::default()),
        ..Default::default()
    };
    let fetch = fetch_for_options_without_redirects(&options).unwrap();

    let response = fetch
        .fetch(&get(format!("http://127.0.0.1:{origin}/start")))
        .await
        .unwrap();

    assert_eq!(response.info.status, 302);
}

#[tokio::test]
async fn decodes_gzip_bodies_on_the_tunnel_path() {
    use async_compression::tokio::write::GzipEncoder;

    let mut encoder = GzipEncoder::new(Vec::new());
    encoder
        .write_all(b"compressed body that is read to the end")
        .await
        .unwrap();
    encoder.shutdown().await.unwrap();
    let compressed = encoder.into_inner();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let compressed = compressed.clone();
            tokio::spawn(async move {
                let mut buffer = [0_u8; 2048];
                let _ = stream.read(&mut buffer).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    compressed.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&compressed).await;
            });
        }
    });
    let (proxy_port, proxy_lines) = tunnel_proxy().await;
    let proxy =
        ProxyConfig::resolve(Some(&format!("http://127.0.0.1:{proxy_port}")), &env(&[])).unwrap();

    let response = client(proxy, None)
        .fetch(&get(format!("http://127.0.0.1:{origin}/")))
        .await
        .unwrap();

    assert!(!response.info.headers.contains_key("content-encoding"));
    let mut body = response.body.unwrap();
    let mut text = Vec::new();
    while let Some(chunk) = body.next().await {
        text.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(text, b"compressed body that is read to the end");
    assert_eq!(proxy_lines.lock().unwrap().len(), 1);
}

#[test]
fn reads_a_broken_extra_ca_file_once_per_stream_options() {
    use pixy_ai::{types::StreamOptions, utils::http::fetch_for_options};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.pem");
    std::fs::write(&path, "not a certificate").unwrap();
    let mut options = StreamOptions::default();
    options.env.insert(
        "NODE_EXTRA_CA_CERTS".to_owned(),
        path.to_string_lossy().into_owned(),
    );

    for _ in 0..3 {
        assert!(fetch_for_options(&options).is_ok());
    }

    assert_eq!(options.extra_ca.load_count(), 1);
    assert_eq!(
        options.extra_ca.warning().as_deref(),
        Some(
            format!(
                "Warning: Ignoring extra certs from `{}`, load failed: no certificates found",
                path.display()
            )
            .as_str()
        )
    );
}
