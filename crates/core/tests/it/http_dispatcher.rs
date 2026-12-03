use std::collections::HashMap;

use pixy_ai::utils::http::ProxyConfig;

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

fn proxy_for(config: &ProxyConfig, target: &str) -> Option<String> {
    config
        .proxy_for(&reqwest::Url::parse(target).unwrap())
        .map(|url| url.as_str().to_owned())
}

#[test]
fn applies_http_proxy_to_http_proxy_and_https_proxy() {
    let config = ProxyConfig::resolve(Some("http://127.0.0.1:7890"), &lookup(&[])).unwrap();

    assert_eq!(
        proxy_for(&config, "http://example.com/"),
        Some("http://127.0.0.1:7890/".into())
    );
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://127.0.0.1:7890/".into())
    );
}

#[test]
fn does_not_override_existing_proxy_env_vars() {
    let config = ProxyConfig::resolve(
        Some("http://settings:7890"),
        &lookup(&[
            ("HTTP_PROXY", "http://env-http:8080"),
            ("HTTPS_PROXY", "http://env-https:8080"),
        ]),
    )
    .unwrap();

    assert_eq!(
        proxy_for(&config, "http://example.com/"),
        Some("http://env-http:8080/".into())
    );
    assert_eq!(
        proxy_for(&config, "https://example.com/"),
        Some("http://env-https:8080/".into())
    );
}

#[test]
fn ignores_empty_proxy_setting_values() {
    let config = ProxyConfig::resolve(Some("   "), &lookup(&[])).unwrap();

    assert!(config.is_empty());
}

#[tokio::test]
async fn tunnels_proxied_http_origins() {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
    };

    use futures::StreamExt;
    use pixy_ai::utils::http::{Fetch, HttpConfig, HttpRequest, ReqwestFetch};

    let origin = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin_port = origin.local_addr().unwrap().port();
    thread::spawn(move || {
        while let Ok((mut stream, _)) = origin.accept() {
            let mut buffer = [0_u8; 2048];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-length: 6\r\nconnection: close\r\n\r\norigin",
            );
        }
    });
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = proxy.local_addr().unwrap().port();
    let (lines, seen) = mpsc::channel();
    thread::spawn(move || {
        while let Ok((mut client, _)) = proxy.accept() {
            let mut buffer = [0_u8; 2048];
            let read = client.read(&mut buffer).unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let _ = lines.send(text.lines().next().unwrap_or("").to_owned());
            let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", origin_port)) else {
                continue;
            };
            let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            let (mut client_read, mut upstream_write) =
                (client.try_clone().unwrap(), upstream.try_clone().unwrap());
            thread::spawn(move || {
                let _ = std::io::copy(&mut client_read, &mut upstream_write);
            });
            let _ = std::io::copy(&mut upstream, &mut client);
        }
    });
    let config = HttpConfig {
        proxy: ProxyConfig::resolve(
            None,
            &lookup(&[("HTTP_PROXY", &format!("http://127.0.0.1:{proxy_port}"))]),
        )
        .unwrap(),
        idle_timeout_ms: None,
        ..Default::default()
    };
    let fetch = ReqwestFetch::with_config(&config).unwrap();
    let request = HttpRequest {
        method: "GET".into(),
        url: format!("http://127.0.0.1:{origin_port}/v1/chat/completions"),
        headers: Default::default(),
        body: serde_json::Value::Null,
        body_bytes: None,
    };

    for _ in 0..2 {
        let mut body = fetch.fetch(&request).await.unwrap().body.unwrap();
        let mut text = Vec::new();
        while let Some(chunk) = body.next().await {
            text.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(text, b"origin");
    }
    assert_eq!(
        seen.recv().unwrap(),
        format!("CONNECT 127.0.0.1:{origin_port} HTTP/1.1")
    );
}

#[test]
fn loads_extra_ca_certificates_named_by_the_session_environment() {
    use pixy_core::core::session_environment::SessionEnvironment;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("extra.pem"),
        "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |name| {
        (name == "NODE_EXTRA_CA_CERTS").then(|| "extra.pem".to_owned())
    });
    assert_eq!(
        *environment.http_config().unwrap().extra_ca_der,
        vec![b"abc".to_vec()]
    );

    let missing = SessionEnvironment::new(dir.path(), dir.path(), |name| {
        (name == "NODE_EXTRA_CA_CERTS").then(|| "missing.pem".to_owned())
    });
    assert!(missing.http_config().unwrap().extra_ca_der.is_empty());
}

#[test]
fn validates_the_idle_timeout_once_when_the_session_environment_is_built() {
    use pixy_core::core::{
        sdk::environment_with_http,
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    };

    let dir = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    std::fs::write(
        dir.path().join("settings.json"),
        "{\"httpIdleTimeoutMs\":-1}",
    )
    .unwrap();
    let settings = SettingsManager::create(
        &environment,
        Some(dir.path()),
        SettingsManagerCreateOptions::default(),
    )
    .unwrap();
    let error = environment_with_http(&environment, &settings)
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("Invalid httpIdleTimeoutMs"),
        "{error}"
    );

    std::fs::write(
        dir.path().join("settings.json"),
        "{\"httpIdleTimeoutMs\":0}",
    )
    .unwrap();
    let settings = SettingsManager::create(
        &environment,
        Some(dir.path()),
        SettingsManagerCreateOptions::default(),
    )
    .unwrap();
    let derived = environment_with_http(&environment, &settings).unwrap();
    assert_eq!(derived.http_idle_timeout_ms(), Some(0));
}

#[test]
fn reads_a_broken_extra_ca_file_and_warns_once_per_session_environment() {
    use pixy_core::core::session_environment::SessionEnvironment;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.pem"), "not a certificate").unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |name| {
        (name == "NODE_EXTRA_CA_CERTS").then(|| "broken.pem".to_owned())
    });

    for _ in 0..3 {
        let cloned = environment.clone().with_cwd(dir.path());
        assert!(cloned.http_config().unwrap().extra_ca_der.is_empty());
    }
    assert_eq!(environment.extra_ca_load_count(), 1);
}
