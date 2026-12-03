use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{SinkExt, StreamExt};
use pixy_ai::{
    api::openai_codex_responses::{self, OpenAICodexResponsesOptions},
    session_resources::SessionResources,
    types::{
        AssistantMessage, CacheRetention, Message, Model, StreamHooks, ThinkingLevel,
        TranscriptContext,
    },
    utils::http::{Fetch, resolve_http_config},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message as Frame,
        handshake::server::{Request, Response},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use crate::provider_support::{Capture, Reply, Script, collect, data_events, message, model, wire};

enum Action {
    Send(Value),
    Close(u16, &'static str),
    Hang,
}

type Handler = Arc<dyn Fn(usize, &Value) -> Vec<Action> + Send + Sync>;

type Header = (String, String);

struct Server {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    headers: Arc<Mutex<Vec<Vec<Header>>>>,
    frames: Arc<Mutex<Vec<(usize, Value)>>>,
}

impl Server {
    async fn start(handler: Handler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = Self {
            addr,
            connections: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicUsize::new(0)),
            headers: Arc::default(),
            frames: Arc::default(),
        };
        let (connections, closed, headers, frames) = (
            server.connections.clone(),
            server.closed.clone(),
            server.headers.clone(),
            server.frames.clone(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let index = connections.fetch_add(1, Ordering::SeqCst);
                let (handler, headers, frames, closed) = (
                    handler.clone(),
                    headers.clone(),
                    frames.clone(),
                    closed.clone(),
                );
                tokio::spawn(async move {
                    let capture = |request: &Request, response: Response| {
                        headers.lock().expect("headers").push(
                            request
                                .headers()
                                .iter()
                                .map(|(name, value)| {
                                    (
                                        name.to_string(),
                                        value.to_str().unwrap_or_default().to_owned(),
                                    )
                                })
                                .collect(),
                        );
                        Ok(response)
                    };
                    let Ok(mut socket) = accept_hdr_async(stream, capture).await else {
                        return;
                    };
                    while let Some(Ok(frame)) = socket.next().await {
                        let Frame::Text(text) = frame else { continue };
                        let Ok(body) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        frames.lock().expect("frames").push((index, body.clone()));
                        for action in handler(index, &body) {
                            match action {
                                Action::Send(event) => {
                                    if socket.send(Frame::text(event.to_string())).await.is_err() {
                                        return;
                                    }
                                }
                                Action::Close(code, reason) => {
                                    let _ = socket
                                        .send(Frame::Close(Some(CloseFrame {
                                            code: CloseCode::from(code),
                                            reason: reason.into(),
                                        })))
                                        .await;
                                    return;
                                }
                                Action::Hang => {
                                    std::future::pending::<()>().await;
                                }
                            }
                        }
                    }
                    closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        server
    }

    fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn header(&self, connection: usize, name: &str) -> Option<String> {
        self.headers.lock().expect("headers")[connection]
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    fn frames(&self) -> Vec<(usize, Value)> {
        self.frames.lock().expect("frames").clone()
    }
}

fn token(account: &str) -> String {
    let payload = URL_SAFE_NO_PAD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": account}}).to_string(),
    );
    format!("header.{payload}.signature")
}

fn codex_model(base_url: &str) -> Arc<Model> {
    Arc::new(model(json!({
        "id": "gpt-5.1-codex", "api": "openai-codex-responses", "provider": "openai-codex",
        "baseUrl": base_url, "contextWindow": 400_000, "maxTokens": 128_000,
    })))
}

fn user(text: &str) -> Message {
    message(json!({"role": "user", "content": text}))
}

fn context(messages: Vec<Message>) -> TranscriptContext {
    TranscriptContext { messages }
}

fn text_response(id: &str, text: &str) -> Vec<Action> {
    vec![
        Action::Send(json!({"type": "response.created", "response": {"id": id}})),
        Action::Send(json!({
            "type": "response.output_item.added", "output_index": 0,
            "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []},
        })),
        Action::Send(
            json!({"type": "response.content_part.added", "output_index": 0, "part": {"type": "output_text", "text": ""}}),
        ),
        Action::Send(
            json!({"type": "response.output_text.delta", "output_index": 0, "delta": text}),
        ),
        Action::Send(json!({
            "type": "response.output_item.done", "output_index": 0,
            "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": text}]},
        })),
        Action::Send(json!({
            "type": "response.done",
            "response": {"id": id, "status": "completed",
                "usage": {"input_tokens": 5, "output_tokens": 3, "total_tokens": 8}},
        })),
    ]
}

fn sse_fetch(text: &str) -> Arc<Script> {
    let body = data_events([
        json!({"type": "response.created", "response": {"id": "resp_sse"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
            "item": {"type": "message", "id": "msg_s", "role": "assistant", "status": "in_progress", "content": []}}),
        json!({"type": "response.content_part.added", "output_index": 0, "part": {"type": "output_text", "text": ""}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "delta": text}),
        json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "message", "id": "msg_s", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": text}]}}),
        json!({"type": "response.completed", "response": {"id": "resp_sse", "status": "completed",
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
    ]);
    Script::constant(move || Reply::sse(body.clone()))
}

struct Call<'a> {
    base_url: String,
    account: &'a str,
    session: Option<&'a str>,
    transport: &'a str,
    fetch: Arc<Script>,
    resources: Arc<SessionResources>,
    connect_timeout_ms: Option<f64>,
    timeout_ms: Option<u64>,
    cache_retention: Option<CacheRetention>,
    effort: Option<ThinkingLevel>,
    hooks: Option<Arc<dyn StreamHooks>>,
    model: Option<Arc<Model>>,
    proxy: Option<String>,
}

impl<'a> Call<'a> {
    fn new(server: &Server, fetch: &Arc<Script>, resources: &Arc<SessionResources>) -> Self {
        Self {
            base_url: format!("http://{}/backend-api", server.addr),
            account: "acct-a",
            session: Some("session-1"),
            transport: "auto",
            fetch: fetch.clone(),
            resources: resources.clone(),
            connect_timeout_ms: None,
            timeout_ms: None,
            cache_retention: None,
            effort: None,
            hooks: None,
            model: None,
            proxy: None,
        }
    }

    async fn run(&self, context: TranscriptContext) -> (Value, AssistantMessage) {
        let mut options = OpenAICodexResponsesOptions::default();
        options.stream.api_key = Some(token(self.account));
        options.stream.session_id = self.session.map(str::to_owned);
        options.stream.transport = Some(self.transport.into());
        options.stream.fetch = Some(self.fetch.clone() as Arc<dyn Fetch>);
        options.stream.session_resources = Some(self.resources.clone());
        options.stream.websocket_connect_timeout_ms = self.connect_timeout_ms;
        options.stream.timeout_ms = self.timeout_ms;
        options.stream.max_retries = 0;
        options.stream.cache_retention = self.cache_retention;
        options.stream.hooks.clone_from(&self.hooks);
        if let Some(proxy) = &self.proxy {
            options.stream.http = Some(
                resolve_http_config(Some(proxy), None, &|_| None, Arc::default()).expect("proxy"),
            );
        }
        options.reasoning_effort = self.effort;
        let model = self
            .model
            .clone()
            .unwrap_or_else(|| codex_model(&self.base_url));
        let stream = openai_codex_responses::stream(model, context, options);
        let (_, shared) = collect(stream).await;
        (wire(&shared), shared.read(Clone::clone))
    }
}

fn echo(id: &'static str, text: &'static str) -> Handler {
    Arc::new(move |_, _| text_response(id, text))
}

fn text_of(message: &Value) -> String {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect()
}

#[tokio::test]
async fn streams_a_response_over_the_websocket_transport() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.transport = "websocket";
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(text_of(&result), "Hello");
    assert!(fetch.requests().is_empty());
    let frames = server.frames();
    assert_eq!(frames[0].1["type"], "response.create");
    assert_eq!(frames[0].1["model"], "gpt-5.1-codex");
    assert_eq!(
        server.header(0, "chatgpt-account-id").as_deref(),
        Some("acct-a")
    );
    assert_eq!(
        server.header(0, "openai-beta").as_deref(),
        Some("responses_websockets=2026-02-06")
    );
    assert_eq!(server.header(0, "session-id").as_deref(), Some("session-1"));
    assert_eq!(
        server.header(0, "x-client-request-id").as_deref(),
        Some("session-1")
    );
    assert!(
        server
            .header(0, "authorization")
            .is_some_and(|value| value == format!("Bearer {}", token("acct-a")))
    );
}

#[tokio::test]
async fn reuses_the_socket_and_sends_only_the_new_input_with_the_previous_response_id() {
    let server = Server::start(Arc::new(|connection, frame: &Value| {
        let id = if frame.get("previous_response_id").is_some() {
            "resp_2"
        } else {
            "resp_1"
        };
        let _ = connection;
        text_response(id, "Hello")
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let call = Call::new(&server, &fetch, &resources);
    let (first, assistant) = call.run(context(vec![user("hi")])).await;
    assert_eq!(first["stopReason"], "stop", "{first}");
    let second_context = context(vec![
        user("hi"),
        Message::Assistant(Arc::new(assistant)),
        user("again"),
    ]);
    let (second, _) = call.run(second_context).await;
    assert_eq!(second["stopReason"], "stop", "{second}");
    assert_eq!(server.connections(), 1);
    let frames = server.frames();
    assert!(frames[0].1.get("previous_response_id").is_none());
    assert_eq!(frames[1].1["previous_response_id"], "resp_1");
    let delta = frames[1].1["input"].as_array().expect("delta input");
    assert_eq!(delta.len(), 1, "{delta:?}");
    assert_eq!(delta[0]["role"], "user");
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(stats.connections_created, 1);
    assert_eq!(stats.connections_reused, 1);
    assert_eq!(stats.cached_context_requests, 2);
    assert_eq!(stats.full_context_requests, 1);
    assert_eq!(stats.delta_requests, 1);
    assert_eq!(stats.last_previous_response_id.as_deref(), Some("resp_1"));
}

#[tokio::test]
async fn scopes_cached_sockets_to_the_authenticated_account() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    for account in ["acct-a", "acct-b", "acct-a"] {
        call.account = account;
        let (result, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(result["stopReason"], "stop", "{result}");
    }
    assert_eq!(server.connections(), 2);
    assert_eq!(
        server.header(0, "chatgpt-account-id").as_deref(),
        Some("acct-a")
    );
    assert_eq!(
        server.header(1, "chatgpt-account-id").as_deref(),
        Some("acct-b")
    );
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(stats.connections_created, 2);
    assert_eq!(stats.connections_reused, 1);
}

#[tokio::test]
async fn closes_one_shot_sockets_when_cache_retention_is_none() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.cache_retention = Some(CacheRetention::None);
    for _ in 0..2 {
        let (result, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(result["stopReason"], "stop", "{result}");
    }
    assert_eq!(server.connections(), 2);
    assert!(resources.codex_websocket_stats("session-1").is_none());
}

#[tokio::test]
async fn does_not_cache_sockets_without_a_session_id() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.session = None;
    for _ in 0..2 {
        let (result, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(result["stopReason"], "stop", "{result}");
    }
    assert_eq!(server.connections(), 2);
    let request_ids: Vec<_> = (0..2)
        .map(|index| server.header(index, "x-client-request-id").expect("id"))
        .collect();
    assert_ne!(request_ids[0], request_ids[1]);
    assert_eq!(request_ids[0].len(), 36);
}

#[tokio::test]
async fn forwards_auto_transport_and_raw_provider_events() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let capture = Arc::new(Capture::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.session = Some("session-auto");
    call.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
    let (result, _) = call.run(context(vec![user("Say hello")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let types: Vec<String> = capture
        .events
        .lock()
        .expect("events")
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        types,
        [
            "response.created",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_item.done",
            "response.done",
        ]
    );
    assert_eq!(server.frames().len(), 1);
    assert!(fetch.requests().is_empty());
    let stats = resources
        .codex_websocket_stats("session-auto")
        .expect("stats");
    assert_eq!(stats.cached_context_requests, 1);
    assert_eq!(stats.full_context_requests, 1);
}

#[tokio::test]
async fn falls_back_to_sse_when_the_websocket_cannot_connect_and_stays_there() {
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = closed.local_addr().expect("addr");
    drop(closed);
    let server = Server::start(echo("unused", "unused")).await;
    let fetch = sse_fetch("From SSE");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.base_url = format!("http://{address}/backend-api");
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(text_of(&result), "From SSE");
    let diagnostic = &result["diagnostics"][0];
    assert_eq!(diagnostic["type"], "provider_transport_failure", "{result}");
    assert_eq!(diagnostic["details"]["configuredTransport"], "auto");
    assert_eq!(diagnostic["details"]["fallbackTransport"], "sse");
    assert_eq!(diagnostic["details"]["eventsEmitted"], false);
    assert_eq!(fetch.requests().len(), 1);
    let (again, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(again["stopReason"], "stop", "{again}");
    assert_eq!(fetch.requests().len(), 2);
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(stats.websocket_failures, 1);
    assert_eq!(stats.sse_fallbacks, 2);
    assert!(stats.websocket_fallback_active);
}

#[tokio::test]
async fn falls_back_to_sse_when_the_websocket_does_not_open_before_the_connect_timeout() {
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = silent.local_addr().expect("addr");
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            held.push(stream);
        }
    });
    let server = Server::start(echo("unused", "unused")).await;
    let fetch = sse_fetch("From SSE");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.base_url = format!("http://{address}/backend-api");
    call.connect_timeout_ms = Some(50.0);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(text_of(&result), "From SSE");
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(
        stats.last_websocket_error.as_deref(),
        Some("WebSocket connect timeout after 50ms")
    );
}

#[tokio::test]
async fn falls_back_to_sse_when_the_websocket_is_idle_before_the_first_event() {
    let server = Server::start(Arc::new(|_, _| vec![Action::Hang])).await;
    let fetch = sse_fetch("From SSE");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.timeout_ms = Some(100);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(text_of(&result), "From SSE");
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(
        stats.last_websocket_error.as_deref(),
        Some("WebSocket idle timeout after 100ms")
    );
}

#[tokio::test]
async fn reports_a_websocket_that_closes_after_the_stream_started_without_falling_back() {
    let server = Server::start(Arc::new(|_, _| {
        vec![
            Action::Send(json!({"type": "response.created", "response": {"id": "resp_1"}})),
            Action::Close(1011, "boom"),
        ]
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let call = Call::new(&server, &fetch, &resources);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "error", "{result}");
    assert_eq!(result["errorMessage"], "WebSocket closed 1011 boom");
    assert!(fetch.requests().is_empty());
    assert_eq!(result["diagnostics"][0]["details"]["eventsEmitted"], true);
    assert!(
        result["diagnostics"][0]["details"]
            .get("fallbackTransport")
            .is_none()
    );
}

#[tokio::test]
async fn reconnects_once_when_the_connection_limit_is_reached_before_output_starts() {
    let server = Server::start(Arc::new(|connection, _| {
        if connection == 0 {
            vec![Action::Send(
                json!({"type": "error", "error": {"code": "websocket_connection_limit_reached"}}),
            )]
        } else {
            text_response("resp_1", "Hello")
        }
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let call = Call::new(&server, &fetch, &resources);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(server.connections(), 2);
    assert!(fetch.requests().is_empty());
}

#[tokio::test]
async fn retries_with_the_full_request_when_the_previous_response_is_gone() {
    let server = Server::start(Arc::new(|_, frame: &Value| {
        if frame.get("previous_response_id").is_some() {
            vec![Action::Send(json!({
                "type": "error",
                "error": {"code": "previous_response_not_found", "message": "gone"},
            }))]
        } else {
            text_response("resp_1", "Hello")
        }
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let call = Call::new(&server, &fetch, &resources);
    let (_, assistant) = call.run(context(vec![user("hi")])).await;
    let (result, _) = call
        .run(context(vec![
            user("hi"),
            Message::Assistant(Arc::new(assistant)),
            user("again"),
        ]))
        .await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    let frames = server.frames();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[1].1["previous_response_id"], "resp_1");
    assert!(frames[2].1.get("previous_response_id").is_none());
    assert_eq!(frames[2].1["input"].as_array().map(Vec::len), Some(3));
    assert_eq!(server.connections(), 2);
    assert!(fetch.requests().is_empty());
}

#[tokio::test]
async fn closes_cached_sockets_when_the_session_is_cleaned_up() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let call = Call::new(&server, &fetch, &resources);
    call.run(context(vec![user("hi")])).await;
    resources.cleanup_session("session-1");
    tokio::time::sleep(Duration::from_millis(20)).await;
    call.run(context(vec![user("hi")])).await;
    assert_eq!(server.connections(), 2);
}

#[tokio::test]
async fn retries_a_connection_lifetime_limit_on_a_fresh_websocket() {
    let started: [Vec<Value>; 3] = [
        vec![json!({"type": "response.created", "response": {"id": "resp_expired"}})],
        vec![
            json!({"type": "codex.rate_limits", "rate_limits": {"allowed": true, "limit_reached": false}}),
        ],
        vec![
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            json!({"type": "response.reasoning_summary_part.added", "output_index": 0, "part": {"type": "summary_text", "text": ""}}),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": 0, "delta": "unfinished thinking"}),
        ],
    ];
    for prelude in started {
        let server = Server::start(Arc::new(move |connection, _| {
            if connection == 0 {
                let mut actions: Vec<Action> = prelude.iter().cloned().map(Action::Send).collect();
                actions.push(Action::Send(json!({
                    "type": "error",
                    "error": {
                        "code": "websocket_connection_limit_reached",
                        "message": "Responses websocket connection limit reached (60 minutes). Create a new websocket connection to continue.",
                    },
                })));
                actions
            } else {
                text_response("resp_2", "Recovered")
            }
        }))
        .await;
        let fetch = sse_fetch("unused");
        let resources = Arc::new(SessionResources::default());
        let mut call = Call::new(&server, &fetch, &resources);
        call.transport = "websocket-cached";
        let (first, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(first["stopReason"], "error", "{first}");
        let (second, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(second["stopReason"], "stop", "{second}");
        assert_eq!(text_of(&second), "Recovered");
        assert_eq!(server.connections(), 2);
        let frames = server.frames();
        assert_eq!(frames.len(), 2);
        assert!(frames[1].1.get("previous_response_id").is_none());
        assert!(fetch.requests().is_empty());
    }
}

#[tokio::test]
async fn errors_when_the_websocket_is_idle_after_the_stream_started() {
    let server = Server::start(Arc::new(|_, _| {
        vec![
            Action::Send(json!({
                "type": "response.output_item.added", "output_index": 0,
                "item": {"type": "message", "id": "msg_1", "role": "assistant", "status": "in_progress", "content": []},
            })),
            Action::Hang,
        ]
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.timeout_ms = Some(100);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "error", "{result}");
    assert_eq!(result["errorMessage"], "WebSocket idle timeout after 100ms");
    assert!(fetch.requests().is_empty());
}

#[tokio::test]
async fn recovers_a_missing_cached_continuation_through_websocket_or_sse() {
    for recovery in ["websocket", "sse"] {
        let server = Server::start(Arc::new(move |connection, frame: &Value| {
            if frame.get("previous_response_id").is_some() {
                return vec![
                    Action::Send(json!({
                        "type": "codex.rate_limits", "plan_type": "plus",
                        "rate_limits": {"allowed": true, "limit_reached": false},
                    })),
                    Action::Send(json!({
                        "type": "error", "status": 400,
                        "error": {
                            "code": "previous_response_not_found",
                            "message": "Previous response with id 'resp_1' not found.",
                            "param": "previous_response_id",
                        },
                    })),
                ];
            }
            if connection > 0 && recovery == "sse" {
                return vec![Action::Close(1011, "retry websocket failed")];
            }
            text_response(
                if connection == 0 { "resp_1" } else { "resp_2" },
                if connection == 0 {
                    "Hello"
                } else {
                    "Recovered"
                },
            )
        }))
        .await;
        let fetch = sse_fetch("Recovered");
        let resources = Arc::new(SessionResources::default());
        let mut call = Call::new(&server, &fetch, &resources);
        call.transport = "websocket-cached";
        let (_, first) = call.run(context(vec![user("Say hello")])).await;
        let (result, _) = call
            .run(context(vec![
                user("Say hello"),
                Message::Assistant(Arc::new(first)),
                user("Again"),
            ]))
            .await;
        assert_eq!(result["stopReason"], "stop", "{recovery}: {result}");
        assert_eq!(text_of(&result), "Recovered");
        let frames = server.frames();
        assert_eq!(frames[1].1["previous_response_id"], "resp_1");
        assert!(frames[2].1.get("previous_response_id").is_none());
        assert_eq!(server.connections(), 2);
        assert_eq!(
            fetch.requests().len(),
            usize::from(recovery == "sse"),
            "{recovery}"
        );
    }
}

fn summarize_input(frame: &Value) -> Vec<String> {
    frame["input"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            if item["type"] == "configuration_update" {
                format!(
                    "configuration_update:{}",
                    item["reasoning"]["effort"].as_str().unwrap_or_default()
                )
            } else {
                item["role"]
                    .as_str()
                    .or_else(|| item["type"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            }
        })
        .collect()
}

#[tokio::test]
async fn keeps_sending_input_deltas_when_the_thinking_level_changes() {
    let counter = Arc::new(AtomicUsize::new(0));
    let server = Server::start(Arc::new(move |_, _| {
        let turn = counter.fetch_add(1, Ordering::SeqCst) + 1;
        text_response(&format!("resp_{turn}"), "OK")
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.session = Some("session-effort-deltas");
    call.transport = "websocket-cached";
    call.model = Some(Arc::new(model(json!({
        "id": "gpt-6.2-sol", "api": "openai-codex-responses", "provider": "openai-codex",
        "baseUrl": call.base_url, "reasoning": true, "contextWindow": 400_000, "maxTokens": 128_000,
        "compat": {"supportsMidConvoEffort": true},
    }))));
    let mut messages = Vec::new();
    for (turn, effort) in [ThinkingLevel::Low, ThinkingLevel::High, ThinkingLevel::High]
        .into_iter()
        .enumerate()
    {
        messages.push(user(&format!("Turn {}", turn + 1)));
        call.effort = Some(effort);
        let (result, assistant) = call.run(context(messages.clone())).await;
        assert_eq!(result["stopReason"], "stop", "{result}");
        messages.push(Message::Assistant(Arc::new(assistant)));
    }
    let frames = server.frames();
    let reasoning: Vec<&Value> = frames
        .iter()
        .map(|(_, frame)| &frame["reasoning"])
        .collect();
    assert_eq!(
        reasoning,
        vec![&json!({"effort": "low", "summary": "auto"}); 3]
    );
    let previous: Vec<Option<&str>> = frames
        .iter()
        .map(|(_, frame)| frame["previous_response_id"].as_str())
        .collect();
    assert_eq!(previous, [None, Some("resp_1"), Some("resp_2")]);
    let summaries: Vec<Vec<String>> = frames
        .iter()
        .map(|(_, frame)| summarize_input(frame))
        .collect();
    assert_eq!(
        summaries,
        [
            vec!["user"],
            vec!["user", "configuration_update:high"],
            vec!["user"],
        ]
    );
    let stats = resources
        .codex_websocket_stats("session-effort-deltas")
        .expect("stats");
    assert_eq!(stats.full_context_requests, 1);
    assert_eq!(stats.delta_requests, 2);
}

#[tokio::test]
async fn sends_only_response_input_deltas_across_a_tool_call() {
    let counter = Arc::new(AtomicUsize::new(0));
    let server = Server::start(Arc::new(move |_, _| {
        let turn = counter.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("resp_{turn}");
        let mut actions = vec![Action::Send(json!({"type": "response.created", "response": {"id": id}}))];
        if turn == 1 {
            let item = json!({
                "type": "function_call", "id": "fc_1", "call_id": "call_1",
                "name": "sample_tool", "arguments": "{\"payload\":\"abc\"}",
            });
            actions.push(Action::Send(json!({
                "type": "response.output_item.added", "output_index": 0,
                "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "sample_tool", "arguments": ""},
            })));
            actions.push(Action::Send(json!({
                "type": "response.function_call_arguments.done", "output_index": 0,
                "arguments": "{\"payload\":\"abc\"}",
            })));
            actions.push(Action::Send(json!({
                "type": "response.output_item.done", "output_index": 0, "item": item,
            })));
        }
        actions.push(Action::Send(json!({
            "type": "response.completed",
            "response": {"id": id, "status": "completed",
                "usage": {"input_tokens": 5, "output_tokens": 3, "total_tokens": 8}},
        })));
        actions
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.transport = "websocket-cached";
    let system = message(json!({
        "role": "system", "content": "You are a helpful assistant.",
        "toolsAdded": [{
            "name": "sample_tool", "description": "Sample tool",
            "parameters": {"type": "object", "properties": {"payload": {"type": "string"}}, "required": ["payload"]},
        }],
    }));
    let (first, assistant) = call
        .run(context(vec![system.clone(), user("Use the tool")]))
        .await;
    assert_eq!(first["stopReason"], "toolUse", "{first}");
    let (second, _) = call
        .run(context(vec![
            system,
            user("Use the tool"),
            Message::Assistant(Arc::new(assistant)),
            message(json!({
                "role": "toolResult", "toolCallId": "call_1|fc_1", "toolName": "sample_tool",
                "content": [{"type": "text", "text": "real result"}], "isError": false,
            })),
            user("Now finish"),
        ]))
        .await;
    assert_eq!(second["stopReason"], "stop", "{second}");
    let frames = server.frames();
    assert_eq!(frames[0].1["store"], false);
    assert!(frames[0].1.get("previous_response_id").is_none());
    assert_eq!(frames[1].1["store"], false);
    assert_eq!(frames[1].1["previous_response_id"], "resp_1");
    let delta = frames[1].1["input"].as_array().expect("delta");
    assert_eq!(delta.len(), 2, "{delta:?}");
    assert_eq!(delta[0]["type"], "function_call_output");
    assert_eq!(delta[0]["call_id"], "call_1");
    assert_eq!(delta[0]["output"], "real result");
    assert_eq!(delta[1]["role"], "user");
    let stats = resources.codex_websocket_stats("session-1").expect("stats");
    assert_eq!(stats.last_previous_response_id.as_deref(), Some("resp_1"));
}

#[tokio::test]
async fn opens_a_fresh_cached_websocket_before_the_backend_connection_age_limit() {
    let server = Server::start(Arc::new(|connection, _| {
        text_response(&format!("resp_{}", connection + 1), "Hello")
    }))
    .await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let now = Arc::new(std::sync::atomic::AtomicI64::new(1_783_036_800_000));
    let clock = now.clone();
    resources.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let mut call = Call::new(&server, &fetch, &resources);
    call.session = Some("aged-ws-session");
    call.transport = "websocket-cached";
    let (_, first) = call.run(context(vec![user("Say hello")])).await;
    now.fetch_add(46 * 60 * 1000, Ordering::SeqCst);
    let (second, _) = call
        .run(context(vec![
            user("Say hello"),
            Message::Assistant(Arc::new(first)),
            user("Now finish"),
        ]))
        .await;
    assert_eq!(second["stopReason"], "stop", "{second}");
    assert_eq!(server.connections(), 2);
    let frames = server.frames();
    assert_eq!(
        frames
            .iter()
            .map(|(connection, _)| *connection)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(frames[1].1.get("previous_response_id").is_none());
    let stats = resources
        .codex_websocket_stats("aged-ws-session")
        .expect("stats");
    assert_eq!(stats.connections_created, 2);
    assert_eq!(stats.connections_reused, 0);
}

#[tokio::test]
async fn keeps_cached_sockets_apart_for_different_destinations() {
    let first = Server::start(echo("resp_a", "A")).await;
    let second = Server::start(echo("resp_b", "B")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&first, &fetch, &resources);
    let other_url = format!("http://{}/backend-api", second.addr);
    let first_url = call.base_url.clone();
    for url in [&first_url, &other_url, &first_url] {
        call.base_url.clone_from(url);
        let (result, _) = call.run(context(vec![user("hi")])).await;
        assert_eq!(result["stopReason"], "stop", "{result}");
    }
    assert_eq!(first.connections(), 1);
    assert_eq!(first.frames().len(), 2);
    assert_eq!(second.connections(), 1);
    assert_eq!(second.frames().len(), 1);
}

#[tokio::test]
async fn closes_idle_sockets_without_a_following_request() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let now = Arc::new(std::sync::atomic::AtomicI64::new(1_783_036_800_000));
    let clock = now.clone();
    resources.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    resources.set_codex_websocket_idle_ttl_ms(50);
    let call = Call::new(&server, &fetch, &resources);
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(resources.cached_codex_websocket_count(), 1);
    now.fetch_add(60, Ordering::SeqCst);
    for _ in 0..50 {
        if resources.cached_codex_websocket_count() == 0 && server.closed() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(resources.cached_codex_websocket_count(), 0);
    assert_eq!(server.closed(), 1);
}

async fn tunnel_proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let lines = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let lines = lines.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut byte = [0_u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    if stream.read_exact(&mut byte).await.is_err() {
                        return;
                    }
                    request.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&request).into_owned();
                lines.lock().expect("lines").push(text.clone());
                let Some(target) = text
                    .strip_prefix("CONNECT ")
                    .and_then(|rest| rest.split_whitespace().next())
                else {
                    return;
                };
                let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                let _ = stream
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await;
                let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
            });
        }
    });
    (port, seen)
}

#[tokio::test]
async fn opens_the_websocket_through_the_session_proxy_with_connect() {
    let server = Server::start(echo("resp_1", "Hello")).await;
    let (proxy_port, seen) = tunnel_proxy().await;
    let fetch = sse_fetch("unused");
    let resources = Arc::new(SessionResources::default());
    let mut call = Call::new(&server, &fetch, &resources);
    call.transport = "websocket";
    call.proxy = Some(format!("http://127.0.0.1:{proxy_port}"));
    let (result, _) = call.run(context(vec![user("hi")])).await;
    assert_eq!(result["stopReason"], "stop", "{result}");
    assert_eq!(text_of(&result), "Hello");
    let lines = seen.lock().expect("lines").clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("CONNECT {} HTTP/1.1", server.addr)),
        "{lines:?}"
    );
}
