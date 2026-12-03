use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        oauth::{
            kimi_coding::KimiCodingOAuth,
            openai_chatgpt::OpenAIChatGPTOAuth,
            radius::{RadiusOAuth, RadiusOAuthOptions},
            xai::XaiOAuth,
        },
        types::{OAuthAuth, OAuthCredential},
    },
    utils::http::{Fetch, HttpRequest},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

use crate::fetch::{FetchFn, response};

type TestResult = Result<(), Box<dyn Error>>;

const SECRET: &str = "FAKE-TOKEN-VALUE";

fn stored() -> OAuthCredential {
    OAuthCredential {
        access: "old-access".into(),
        refresh: "old-refresh".into(),
        expires: 0.0,
        extra: [("clientId".to_owned(), serde_json::json!("client"))]
            .into_iter()
            .collect(),
    }
}

fn echoing(status: u16, body: String) -> Arc<dyn Fetch> {
    Arc::new(FetchFn(move |_: &HttpRequest| {
        response(status, body.clone())
    }))
}

fn bodies() -> [String; 2] {
    [
        serde_json::json!({
            "error": "invalid_grant", "error_description": format!("echo {SECRET}"),
            "refresh_token": SECRET, "access_token": SECRET,
        })
        .to_string(),
        format!("plain text {SECRET}"),
    ]
}

#[tokio::test]
async fn token_failures_expose_only_the_status_and_a_safe_error_code() {
    for body in bodies() {
        let fetch = echoing(400, body.clone());
        let providers: Vec<(&str, Arc<dyn OAuthAuth>)> = vec![
            (
                "chatgpt",
                Arc::new(OpenAIChatGPTOAuth::new(
                    Arc::new(EmptyAuthContext),
                    fetch.clone(),
                )),
            ),
            (
                "radius",
                Arc::new(RadiusOAuth::new(
                    RadiusOAuthOptions {
                        name: "Radius".into(),
                        gateway: "https://radius.example".into(),
                    },
                    fetch.clone(),
                )),
            ),
            ("xai", Arc::new(XaiOAuth::new(fetch.clone()))),
            (
                "kimi",
                Arc::new(KimiCodingOAuth::new(
                    Arc::new(EmptyAuthContext),
                    fetch.clone(),
                )),
            ),
        ];
        for (name, oauth) in providers {
            let error = oauth
                .refresh(&stored(), &CancellationToken::new())
                .await
                .err()
                .unwrap_or_else(|| panic!("{name} should fail"));
            assert!(!error.message.contains(SECRET), "{name}: {}", error.message);
            assert!(!error.message.contains("echo"), "{name}: {}", error.message);
        }
    }
}

async fn redirecting_server(target: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let target = target.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0; 8192];
                let _ = socket.read(&mut buffer).await;
                let reply = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (format!("http://{address}"), hits)
}

#[tokio::test]
async fn token_requests_do_not_follow_redirects_to_another_origin() -> TestResult {
    let sink = TcpListener::bind("127.0.0.1:0").await?;
    let sink_address = sink.local_addr()?;
    let sink_hits = Arc::new(AtomicUsize::new(0));
    let counter = sink_hits.clone();
    tokio::spawn(async move {
        while sink.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let (gateway, hits) = redirecting_server(format!("http://{sink_address}/steal")).await;
    let context = pixy_ai::auth::context::EnvContext::new(|_: &str| None, None);
    let oauth = RadiusOAuth::system(
        RadiusOAuthOptions {
            name: "Radius".into(),
            gateway,
        },
        &context,
    )?;
    let error = oauth
        .refresh(&stored(), &CancellationToken::new())
        .await
        .err()
        .ok_or("refresh should fail")?;
    assert!(error.message.contains("307"), "{}", error.message);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(sink_hits.load(Ordering::SeqCst), 0);
    Ok(())
}
