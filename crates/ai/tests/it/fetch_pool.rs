use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::StreamExt;
use pixy_ai::{
    session_resources::SessionResources,
    types::StreamOptions,
    utils::http::{Fetch, HttpConfig, HttpHeaders, HttpRequest, fetch_for_options},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

async fn keep_alive_server() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = connections.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buffer = [0_u8; 2048];
                loop {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            let reply = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
                            if stream.write_all(reply.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    (port, connections)
}

fn get(port: u16) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url: format!("http://127.0.0.1:{port}/"),
        headers: HttpHeaders::new(),
        body: serde_json::Value::Null,
        body_bytes: None,
    }
}

async fn drain(fetch: &impl Fetch, request: &HttpRequest) {
    let response = fetch.fetch(request).await.unwrap();
    let mut body = response.body.unwrap();
    while body.next().await.is_some() {}
}

fn options(resources: &Arc<SessionResources>, idle_timeout_ms: Option<u64>) -> StreamOptions {
    StreamOptions {
        session_resources: Some(resources.clone()),
        http: Some(HttpConfig {
            idle_timeout_ms,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_session_reuses_one_connection_for_equal_http_settings() {
    let (port, connections) = keep_alive_server().await;
    let resources = Arc::new(SessionResources::default());
    let request = get(port);
    for _ in 0..3 {
        let fetch = fetch_for_options(&options(&resources, Some(1000))).unwrap();
        drain(&fetch, &request).await;
    }
    assert_eq!(connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn different_http_settings_or_sessions_do_not_share_a_client() {
    let (port, connections) = keep_alive_server().await;
    let resources = Arc::new(SessionResources::default());
    let other = Arc::new(SessionResources::default());
    let request = get(port);
    for options in [
        options(&resources, Some(1000)),
        options(&resources, Some(2000)),
        options(&other, Some(1000)),
    ] {
        let fetch = fetch_for_options(&options).unwrap();
        drain(&fetch, &request).await;
    }
    assert_eq!(connections.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn without_session_resources_every_call_builds_a_client() {
    let (port, connections) = keep_alive_server().await;
    let request = get(port);
    for _ in 0..2 {
        let fetch = fetch_for_options(&StreamOptions::default()).unwrap();
        drain(&fetch, &request).await;
    }
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}
