use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{Stream, StreamExt, stream};
use indexmap::IndexMap;
use pixy_mcp::abort::AbortController;
use pixy_mcp::auth_provider::{
    AuthProvider, McpBodyStream, McpFetch, McpHttpRequest, McpHttpResponse, UnauthorizedContext,
};
use pixy_mcp::client::{McpClient, McpClientOptions, McpListenOptions, McpRequestOptions};
use pixy_mcp::protocol::jsonrpc::{JsonRpcMessage, McpFailure};
use pixy_mcp::protocol::types::{LATEST_PROTOCOL_VERSION, SubscriptionFilter};
use pixy_mcp::transports::streamable_http::{
    McpHttpErrorKind, SseEvent, SseOutput, StreamableHttpReconnectOptions, StreamableHttpTransport,
    StreamableHttpTransportOptions, consume_sse_stream,
};
use pixy_mcp::transports::transport::{McpTransport, McpTransportSendOptions};
use serde_json::{Value, json};
use tokio::sync::watch;
use url::Url;

use crate::support::{lock, object, settle, wait_for};

struct DropFlag<S> {
    inner: Pin<Box<S>>,
    dropped: Arc<AtomicBool>,
}

impl<S> Drop for DropFlag<S> {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl<S: Stream> Stream for DropFlag<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(context)
    }
}

fn byte_stream(chunks: Vec<Vec<u8>>) -> McpBodyStream {
    Box::pin(stream::iter(
        chunks.into_iter().map(|chunk| Ok(Bytes::from(chunk))),
    ))
}

fn text_chunks(chunks: &[&str]) -> McpBodyStream {
    byte_stream(
        chunks
            .iter()
            .map(|chunk| chunk.as_bytes().to_vec())
            .collect(),
    )
}

async fn parse_sse(chunks: &[&str]) -> Vec<SseEvent> {
    let mut events = Vec::new();
    let mut handler = |output: SseOutput| {
        if let SseOutput::Event(event) = output {
            events.push(event);
        }
    };
    consume_sse_stream(text_chunks(chunks), None, &mut handler)
        .await
        .expect("stream parses");
    events
}

fn event(id: Option<&str>, data: &str) -> SseEvent {
    SseEvent {
        event: None,
        data: data.to_owned(),
        id: id.map(str::to_owned),
    }
}

#[tokio::test]
async fn parses_chunked_crlf_events_comments_ids_and_multiline_data() {
    let events = parse_sse(&[
        ": keepalive\r\nid: 7\r\ndata: {\"one\":\r\n",
        "data: 1}\r\n\r\n",
    ])
    .await;
    assert_eq!(events, vec![event(Some("7"), "{\"one\":\n1}")]);
}

#[tokio::test]
async fn recognizes_cr_lf_and_crlf_line_endings_including_crlf_split_across_chunks() {
    let expected = vec![event(Some("1"), "a\nb"), event(None, "c")];
    for separator in ["\n", "\r\n", "\r"] {
        let text = ["id: 1", "data: a", "data: b", "", "data: c", "", ""].join(separator);
        assert_eq!(parse_sse(&[&text]).await, expected, "{separator:?}");
        let singles: Vec<String> = text.chars().map(String::from).collect();
        let refs: Vec<&str> = singles.iter().map(String::as_str).collect();
        assert_eq!(
            parse_sse(&refs).await,
            expected,
            "{separator:?} one character per chunk"
        );
    }
    assert_eq!(
        parse_sse(&["id: 1\rdata: a\r\ndata: b\n\r", "\ndata: c\r\r"]).await,
        expected
    );
}

#[tokio::test]
async fn reads_a_large_event_split_across_many_chunks() {
    let text = format!("data: {}\n\n", "x".repeat(1024 * 1024));
    let chunks: Vec<Vec<u8>> = text.as_bytes().chunks(4096).map(<[u8]>::to_vec).collect();
    let mut events = Vec::new();
    let mut handler = |output: SseOutput| {
        if let SseOutput::Event(event) = output {
            events.push(event);
        }
    };
    consume_sse_stream(byte_stream(chunks), None, &mut handler)
        .await
        .expect("stream parses");
    assert_eq!(events, vec![event(None, &"x".repeat(1024 * 1024))]);
}

#[tokio::test]
async fn dispatches_cr_terminated_events_while_the_stream_stays_open() {
    let (feed, receiver) = futures::channel::mpsc::unbounded::<Result<Bytes, McpFailure>>();
    let (found, mut received) = tokio::sync::mpsc::unbounded_channel::<SseEvent>();
    let task = tokio::spawn(async move {
        let mut handler = |output: SseOutput| {
            if let SseOutput::Event(event) = output {
                let _ = found.send(event);
            }
        };
        let stream: McpBodyStream = Box::pin(receiver);
        let _ = consume_sse_stream(stream, None, &mut handler).await;
    });
    feed.unbounded_send(Ok(Bytes::from("data: first\r\r")))
        .expect("feed");
    assert_eq!(received.recv().await, Some(event(None, "first")));
    feed.close_channel();
    task.await.expect("task");
}

#[tokio::test]
async fn rejects_events_whose_data_lines_exceed_the_limit_without_a_blank_line() {
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let body: McpBodyStream = Box::pin(stream::unfold((), move |()| {
        let counter = counter.clone();
        async move {
            if counter.fetch_add(1, Ordering::SeqCst) > 1000 {
                None
            } else {
                Some((Ok(Bytes::from("data: xxxxxxxxxxxxxxxx\n")), ()))
            }
        }
    }));
    let mut handler = |_: SseOutput| {};
    let error = consume_sse_stream(body, Some(256), &mut handler)
        .await
        .expect_err("limit");
    assert_eq!(error.message(), "MCP SSE event exceeds 256 bytes");
    assert!(sent.load(Ordering::SeqCst) < 100);
}

#[tokio::test]
async fn rejects_a_line_that_exceeds_the_limit_before_its_line_ending_arrives() {
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let body: McpBodyStream = Box::pin(stream::unfold((), move |()| {
        let counter = counter.clone();
        async move {
            let count = counter.fetch_add(1, Ordering::SeqCst) + 1;
            if count > 1001 {
                None
            } else {
                Some((
                    Ok(Bytes::from(if count == 1 {
                        "data: "
                    } else {
                        "xxxxxxxxxxxxxxxx"
                    })),
                    (),
                ))
            }
        }
    }));
    let mut handler = |_: SseOutput| {};
    let error = consume_sse_stream(body, Some(256), &mut handler)
        .await
        .expect_err("limit");
    assert_eq!(error.message(), "MCP SSE event exceeds 256 bytes");
    assert!(sent.load(Ordering::SeqCst) < 100);
}

#[tokio::test]
async fn cancels_the_stream_when_an_event_exceeds_the_limit() {
    let dropped = Arc::new(AtomicBool::new(false));
    let open = stream::iter(vec![Ok(Bytes::from(format!(
        "data: {}\n\n",
        "x".repeat(512)
    )))])
    .chain(stream::pending());
    let body: McpBodyStream = Box::pin(DropFlag {
        inner: Box::pin(open),
        dropped: dropped.clone(),
    });
    let mut handler = |_: SseOutput| {};
    let error = consume_sse_stream(body, Some(128), &mut handler)
        .await
        .expect_err("limit");
    assert_eq!(error.message(), "MCP SSE event exceeds 128 bytes");
    assert!(dropped.load(Ordering::SeqCst));
}

#[derive(Clone)]
struct HandlerInput {
    request: McpHttpRequest,
    message: Option<Value>,
}

impl HandlerInput {
    fn method(&self) -> &str {
        self.message
            .as_ref()
            .and_then(|message| message.get("method"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.request.headers.get(name).map(String::as_str)
    }

    fn id(&self) -> Value {
        self.message
            .as_ref()
            .and_then(|message| message.get("id"))
            .cloned()
            .unwrap_or(Value::Null)
    }
}

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    headers: IndexMap<String, String>,
    message: Option<Value>,
}

impl Recorded {
    fn rpc_method(&self) -> String {
        self.message
            .as_ref()
            .and_then(|message| message.get("method"))
            .and_then(Value::as_str)
            .map_or_else(|| self.method.clone(), str::to_owned)
    }
}

type FakeHandler = Box<dyn Fn(HandlerInput) -> BoxFuture<'static, McpHttpResponse> + Send + Sync>;

struct FakeFetch {
    handler: FakeHandler,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl McpFetch for FakeFetch {
    fn fetch(
        &self,
        request: McpHttpRequest,
    ) -> BoxFuture<'static, Result<McpHttpResponse, McpFailure>> {
        let message = request
            .body
            .as_deref()
            .and_then(|body| serde_json::from_str::<Value>(body).ok());
        lock(&self.requests).push(Recorded {
            method: request.method.clone(),
            headers: request.headers.clone(),
            message: message.clone(),
        });
        let signal = request.signal.clone();
        let response = (self.handler)(HandlerInput { request, message });
        Box::pin(async move {
            let mut response = response.await;
            if let (Some(signal), Some(body)) = (signal, response.body.take()) {
                response.body = Some(Box::pin(body.take_until(signal.cancelled())));
            }
            Ok(response)
        })
    }
}

fn fake(
    handler: impl Fn(HandlerInput) -> BoxFuture<'static, McpHttpResponse> + Send + Sync + 'static,
) -> (Arc<FakeFetch>, Arc<Mutex<Vec<Recorded>>>) {
    let requests: Arc<Mutex<Vec<Recorded>>> = Arc::default();
    (
        Arc::new(FakeFetch {
            handler: Box::new(handler),
            requests: requests.clone(),
        }),
        requests,
    )
}

fn sync_fake(
    handler: impl Fn(&HandlerInput) -> McpHttpResponse + Send + Sync + 'static,
) -> (Arc<FakeFetch>, Arc<Mutex<Vec<Recorded>>>) {
    fake(move |input| {
        let response = handler(&input);
        Box::pin(async move { response })
    })
}

fn response(status: u16, headers: &[(&str, &str)], body: Option<McpBodyStream>) -> McpHttpResponse {
    McpHttpResponse {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        body,
    }
}

fn empty(status: u16) -> McpHttpResponse {
    response(status, &[], Some(text_chunks(&[])))
}

fn text(status: u16, headers: &[(&str, &str)], body: &str) -> McpHttpResponse {
    response(status, headers, Some(text_chunks(&[body])))
}

fn json_response(status: u16, extra: &[(&str, &str)], body: &Value) -> McpHttpResponse {
    let mut headers = vec![("content-type", "application/json")];
    headers.extend_from_slice(extra);
    text(status, &headers, &body.to_string())
}

fn sse(body: &str) -> McpHttpResponse {
    text(200, &[("content-type", "text/event-stream")], body)
}

fn open_sse(body: &str, dropped: &Arc<AtomicBool>) -> McpHttpResponse {
    let open = stream::iter(vec![Ok(Bytes::from(body.to_owned()))]).chain(stream::pending());
    response(
        200,
        &[("content-type", "text/event-stream")],
        Some(Box::pin(DropFlag {
            inner: Box::pin(open),
            dropped: dropped.clone(),
        })),
    )
}

fn tool_result(id: &Value, text: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}})
}

fn protocol_response(input: &HandlerInput) -> McpHttpResponse {
    match input.request.method.as_str() {
        "GET" => return empty(405),
        "DELETE" => return empty(200),
        _ => {}
    }
    let Some(message) = &input.message else {
        return empty(400);
    };
    if message.get("id").is_none() {
        return empty(202);
    }
    match input.method() {
        "initialize" => json_response(
            200,
            &[("mcp-session-id", "session-1")],
            &json!({
                "jsonrpc": "2.0",
                "id": input.id(),
                "result": {
                    "protocolVersion": LATEST_PROTOCOL_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "http-fixture", "version": "1.0.0"},
                },
            }),
        ),
        "tools/list" => json_response(
            200,
            &[],
            &json!({
                "jsonrpc": "2.0",
                "id": input.id(),
                "result": {"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]},
            }),
        ),
        _ => sse(&format!(
            "id: tool-result\ndata: {}\n\n",
            tool_result(&input.id(), "hello")
        )),
    }
}

fn url() -> Url {
    Url::parse("http://127.0.0.1/mcp").expect("url")
}

fn http_transport(fetch: Arc<FakeFetch>, get_stream: bool) -> StreamableHttpTransport {
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.open_get_stream = Some(get_stream);
    StreamableHttpTransport::new(options).expect("transport")
}

fn new_client() -> McpClient {
    McpClient::new(McpClientOptions::new("http-test", "1.0.0"))
}

fn echo_tools() -> Value {
    json!([{"name": "echo", "inputSchema": {"type": "object"}}])
}

fn hello() -> Value {
    json!({"content": [{"type": "text", "text": "hello"}]})
}

fn defaults() -> McpRequestOptions {
    McpRequestOptions::default()
}

fn error_log(client: &McpClient) -> Arc<Mutex<Vec<String>>> {
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let _ = client.on_error({
        let errors = errors.clone();
        Arc::new(move |error| lock(&errors).push(error.message()))
    });
    errors
}

fn count(requests: &Arc<Mutex<Vec<Recorded>>>, method: &str) -> usize {
    lock(requests)
        .iter()
        .filter(|entry| entry.method == method)
        .count()
}

#[tokio::test]
async fn handles_json_and_sse_responses_with_session_and_protocol_headers() {
    let (fetch, requests) = sync_fake(protocol_response);
    let transport = http_transport(fetch, true);
    let client = new_client();
    client
        .connect(Arc::new(transport.clone()))
        .await
        .expect("connect");
    assert_eq!(transport.session_id().as_deref(), Some("session-1"));
    assert_eq!(
        serde_json::to_value(client.list_tools(&defaults()).await.expect("tools")).expect("json"),
        echo_tools()
    );
    let called = client
        .call_tool("echo", Some(object(json!({"text": "hello"}))), &defaults())
        .await
        .expect("call");
    assert_eq!(serde_json::to_value(called).expect("json"), hello());
    assert!(wait_for(|| count(&requests, "GET") > 0).await);
    client.close().await;

    let recorded = lock(&requests).clone();
    let list = recorded
        .iter()
        .find(|entry| entry.rpc_method() == "tools/list")
        .expect("tools/list request");
    assert_eq!(
        list.headers.get("mcp-session-id").map(String::as_str),
        Some("session-1")
    );
    assert_eq!(
        list.headers.get("mcp-protocol-version").map(String::as_str),
        Some(LATEST_PROTOCOL_VERSION)
    );
    assert!(recorded.iter().any(|entry| entry.method == "GET"));
    assert!(recorded.iter().any(|entry| entry.method == "DELETE"));
}

#[tokio::test]
async fn classifies_authentication_failures() {
    let challenge = "Bearer resource_metadata=\"https://example.com/meta\"";
    let (fetch, _) =
        sync_fake(move |_| text(401, &[("www-authenticate", challenge)], "login required"));
    let client = new_client();
    let error = client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect_err("auth required");
    assert_eq!(error.name(), "McpAuthRequiredError");
    let McpFailure::Http(error) = error else {
        panic!("expected an HTTP error");
    };
    assert_eq!(error.status, 401);
    assert_eq!(error.body, "login required");
    assert_eq!(
        error.kind,
        McpHttpErrorKind::AuthRequired {
            www_authenticate: Some(challenge.to_owned())
        }
    );
}

#[tokio::test]
async fn fails_only_the_request_whose_sse_stream_breaks() {
    let (release, gate) = watch::channel(false);
    let (fetch, _) = fake(move |input| {
        let mut gate = gate.clone();
        Box::pin(async move {
            if input.request.method != "POST" {
                return protocol_response(&input);
            }
            let name = input
                .message
                .as_ref()
                .and_then(|message| message["params"]["name"].as_str())
                .map(str::to_owned);
            match name.as_deref() {
                Some("broken") => return sse("data: not json\n\n"),
                Some("slow") => {
                    let _ = gate.wait_for(|released| *released).await;
                }
                _ => {}
            }
            protocol_response(&input)
        })
    });
    let client = new_client();
    let errors = error_log(&client);
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let slow = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .call_tool("slow", None, &McpRequestOptions::default())
                .await
        }
    });
    let error = client
        .call_tool("broken", None, &defaults())
        .await
        .expect_err("broken stream");
    assert!(error.message().contains("MCP response stream failed"));
    release.send_replace(true);
    let result = slow.await.expect("task").expect("slow call");
    assert_eq!(serde_json::to_value(result).expect("json"), hello());
    assert_eq!(lock(&errors).len(), 1);
    client.close().await;
}

#[tokio::test]
async fn opens_the_get_stream_after_initialization_and_sends_last_event_id_only_when_resuming() {
    let (fetch, requests) = sync_fake(protocol_response);
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect("connect");
    client
        .call_tool("echo", None, &defaults())
        .await
        .expect("call");
    client.list_tools(&defaults()).await.expect("tools");
    assert!(wait_for(|| count(&requests, "GET") > 0).await);
    client.close().await;
    let recorded = lock(&requests).clone();
    let order: Vec<String> = recorded.iter().map(Recorded::rpc_method).collect();
    let get = order
        .iter()
        .position(|method| method == "GET")
        .expect("GET");
    let initialized = order
        .iter()
        .position(|method| method == "notifications/initialized")
        .expect("initialized");
    assert!(get > initialized);
    assert!(
        recorded
            .iter()
            .all(|entry| !entry.headers.contains_key("last-event-id"))
    );
}

#[tokio::test]
async fn resumes_a_response_stream_the_server_closed_before_answering() {
    let resume_headers: Arc<Mutex<Vec<String>>> = Arc::default();
    let (fetch, _) = sync_fake({
        let resume_headers = resume_headers.clone();
        move |input| {
            if input.request.method == "GET"
                && let Some(last) = input.header("last-event-id")
            {
                lock(&resume_headers).push(last.to_owned());
                return sse(&format!(
                    "id: 2\ndata: {}\n\n",
                    tool_result(&json!(2), "resumed")
                ));
            }
            if input.request.method != "POST" || input.method() != "tools/call" {
                return protocol_response(input);
            }
            sse("id: 1\nretry: 5\ndata:\n\n")
        }
    });
    let client = new_client();
    let errors = error_log(&client);
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let result = client
        .call_tool("echo", None, &defaults())
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": [{"type": "text", "text": "resumed"}]})
    );
    assert_eq!(*lock(&resume_headers), vec!["1".to_owned()]);
    assert!(lock(&errors).is_empty());
    client.close().await;
}

#[tokio::test]
async fn matches_a_streamed_response_that_echoes_the_request_id_as_a_string() {
    let (fetch, requests) = sync_fake(|input| {
        if input.request.method != "POST" || input.method() != "tools/call" {
            return protocol_response(input);
        }
        let id = Value::String(input.id().to_string());
        sse(&format!(
            "id: e1\nretry: 5\ndata: {}\n\n",
            tool_result(&id, "hello")
        ))
    });
    let client = new_client();
    let errors = error_log(&client);
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let options = McpRequestOptions {
        timeout_ms: Some(2_000),
        ..McpRequestOptions::default()
    };
    let result = client
        .call_tool("echo", Some(serde_json::Map::new()), &options)
        .await
        .expect("call");
    assert_eq!(serde_json::to_value(result).expect("json"), hello());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(lock(&errors).is_empty());
    assert_eq!(count(&requests, "GET"), 0);
    client.close().await;
}

#[tokio::test]
async fn fails_a_request_whose_response_stream_ends_without_an_answer() {
    let (fetch, _) = sync_fake(|input| {
        if input.request.method != "POST" || input.method() != "tools/call" {
            return protocol_response(input);
        }
        sse(": nothing here\n\n")
    });
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let options = McpRequestOptions {
        timeout_ms: Some(5_000),
        ..McpRequestOptions::default()
    };
    let error = client
        .call_tool("echo", Some(serde_json::Map::new()), &options)
        .await
        .expect_err("ends without answer");
    assert!(
        error
            .message()
            .contains("MCP response stream failed: stream ended without a response")
    );
    client.close().await;
}

#[tokio::test]
async fn reconnects_the_get_stream_after_it_drops() {
    let gets = Arc::new(AtomicUsize::new(0));
    let last_event_ids: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let hold = Arc::new(AtomicBool::new(false));
    let (fetch, _) = sync_fake({
        let gets = gets.clone();
        let last_event_ids = last_event_ids.clone();
        let hold = hold.clone();
        move |input| {
            if input.request.method != "GET" {
                return protocol_response(input);
            }
            let attempt = gets.fetch_add(1, Ordering::SeqCst) + 1;
            lock(&last_event_ids).push(input.header("last-event-id").map(str::to_owned));
            let notification =
                json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
            if attempt == 1 {
                return sse(&format!("id: g1\ndata: {notification}\n\n"));
            }
            open_sse(&format!("id: g2\ndata: {notification}\n\n"), &hold)
        }
    });
    let client = new_client();
    let changes = Arc::new(AtomicUsize::new(0));
    let _ = client.on_notification("notifications/tools/list_changed", {
        let changes = changes.clone();
        Arc::new(move |_| {
            changes.fetch_add(1, Ordering::SeqCst);
        })
    });
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.reconnect = Some(StreamableHttpReconnectOptions {
        initial_delay_ms: Some(1),
        ..StreamableHttpReconnectOptions::default()
    });
    client
        .connect(Arc::new(
            StreamableHttpTransport::new(options).expect("transport"),
        ))
        .await
        .expect("connect");
    assert!(wait_for(|| changes.load(Ordering::SeqCst) >= 2).await);
    assert_eq!(*lock(&last_event_ids), vec![None, Some("g1".to_owned())]);
    client.close().await;
}

#[tokio::test]
async fn rejects_a_request_the_server_accepts_without_a_response() {
    let (fetch, _) = sync_fake(|input| {
        if input.request.method != "POST" || input.method() != "tools/call" {
            return protocol_response(input);
        }
        empty(202)
    });
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let error = client
        .call_tool("echo", None, &defaults())
        .await
        .expect_err("accepted");
    assert!(error.message().contains("without a response"));
    client.close().await;
}

async fn send_sized_json(description_bytes: usize) -> Result<usize, McpFailure> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"tools": [{"name": "echo", "description": "x".repeat(description_bytes), "inputSchema": {}}]},
    });
    let (fetch, _) = sync_fake(move |_| json_response(200, &[], &body));
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.max_message_bytes = Some(512);
    options.open_get_stream = Some(false);
    let transport = StreamableHttpTransport::new(options).expect("transport");
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let _ = transport.on_message({
        let messages = messages.clone();
        Arc::new(move |message| lock(&messages).push(message))
    });
    transport.start().await.expect("start");
    let outcome = transport
        .send(
            JsonRpcMessage::request(1, "tools/list", None),
            McpTransportSendOptions::default(),
        )
        .await;
    transport.close().await;
    outcome.map(|()| lock(&messages).len())
}

#[tokio::test]
async fn applies_max_message_bytes_to_json_responses() {
    assert_eq!(send_sized_json(32).await.expect("small response"), 1);
    let error = send_sized_json(2048).await.expect_err("large response");
    assert!(
        error
            .message()
            .contains("MCP JSON response exceeds 512 bytes")
    );
}

#[tokio::test]
async fn decodes_json_responses_split_inside_a_bom_and_a_multi_byte_character() {
    let text = format!(
        "\u{FEFF}{}",
        json!({"jsonrpc": "2.0", "id": 1, "result": {"text": "é€"}})
    );
    let chunks: Vec<Vec<u8>> = text.as_bytes().iter().map(|byte| vec![*byte]).collect();
    let chunks = Arc::new(chunks);
    let (fetch, _) = sync_fake(move |_| {
        response(
            200,
            &[("content-type", "application/json")],
            Some(byte_stream((*chunks).clone())),
        )
    });
    let transport = http_transport(fetch, false);
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let _ = transport.on_message({
        let messages = messages.clone();
        Arc::new(move |message| lock(&messages).push(message))
    });
    transport.start().await.expect("start");
    transport
        .send(
            JsonRpcMessage::request(1, "tools/list", None),
            McpTransportSendOptions::default(),
        )
        .await
        .expect("send");
    transport.close().await;
    let received: Vec<Value> = lock(&messages)
        .iter()
        .map(JsonRpcMessage::to_value)
        .collect();
    assert_eq!(
        received,
        vec![json!({"jsonrpc": "2.0", "id": 1, "result": {"text": "é€"}})]
    );
}

#[tokio::test]
async fn reads_only_an_excerpt_of_http_error_bodies_and_cancels_the_rest() {
    let dropped = Arc::new(AtomicBool::new(false));
    let (fetch, _) = sync_fake({
        let dropped = dropped.clone();
        move |_| {
            let endless = stream::repeat_with(|| Ok(Bytes::from("x".repeat(1024))));
            response(
                500,
                &[],
                Some(Box::pin(DropFlag {
                    inner: Box::pin(endless),
                    dropped: dropped.clone(),
                })),
            )
        }
    });
    let transport = http_transport(fetch, false);
    transport.start().await.expect("start");
    let error = transport
        .send(
            JsonRpcMessage::request(1, "tools/list", None),
            McpTransportSendOptions::default(),
        )
        .await
        .expect_err("server error");
    transport.close().await;
    let McpFailure::Http(error) = error else {
        panic!("expected an HTTP error");
    };
    assert_eq!(error.body.len(), 8 * 1024);
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn includes_the_response_body_in_http_errors() {
    let (fetch, _) = sync_fake(|_| text(400, &[], "Invalid Accept header"));
    let client = new_client();
    let error = client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect_err("bad request");
    assert!(
        error
            .message()
            .contains("MCP HTTP request failed with status 400: Invalid Accept header")
    );
}

struct SwitchingAuth {
    token: Mutex<String>,
    seen: Mutex<Vec<(u16, Option<String>)>>,
}

impl AuthProvider for SwitchingAuth {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { Some(lock(&self.token).clone()) })
    }

    fn on_unauthorized(
        &self,
        context: UnauthorizedContext,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            lock(&self.seen).push((context.status, context.token.clone()));
            *lock(&self.token) = if context.status == 401 {
                "new"
            } else {
                "admin"
            }
            .to_owned();
            Ok(())
        })
    }

    fn handles_unauthorized(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn hands_401_and_insufficient_scope_403_responses_to_the_auth_provider_with_the_rejected_token()
 {
    let (fetch, _) = sync_fake(|input| {
        if input.request.method != "POST" {
            return protocol_response(input);
        }
        if input.header("authorization") == Some("Bearer old") {
            return response(
                401,
                &[("www-authenticate", "Bearer")],
                Some(text_chunks(&[])),
            );
        }
        if input.method() == "tools/call" && input.header("authorization") == Some("Bearer new") {
            return response(
                403,
                &[(
                    "www-authenticate",
                    "Bearer error=\"insufficient_scope\", scope=\"admin\"",
                )],
                Some(text_chunks(&[])),
            );
        }
        protocol_response(input)
    });
    let auth = Arc::new(SwitchingAuth {
        token: Mutex::new("old".into()),
        seen: Mutex::default(),
    });
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.open_get_stream = Some(false);
    options.auth_provider = Some(auth.clone());
    let client = new_client();
    client
        .connect(Arc::new(
            StreamableHttpTransport::new(options).expect("transport"),
        ))
        .await
        .expect("connect");
    let result = client
        .call_tool("echo", None, &defaults())
        .await
        .expect("call");
    assert_eq!(serde_json::to_value(result).expect("json"), hello());
    assert_eq!(
        *lock(&auth.seen),
        vec![(401, Some("old".to_owned())), (403, Some("new".to_owned()))]
    );
    client.close().await;
}

struct GatedAuth {
    token: Mutex<String>,
    release: watch::Sender<bool>,
    waiting: AtomicUsize,
    refreshes: AtomicUsize,
}

impl AuthProvider for GatedAuth {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { Some(lock(&self.token).clone()) })
    }

    fn on_unauthorized(
        &self,
        _context: UnauthorizedContext,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            if self.waiting.fetch_add(1, Ordering::SeqCst) == 0 {
                self.refreshes.fetch_add(1, Ordering::SeqCst);
            }
            let mut released = self.release.subscribe();
            let _ = released.wait_for(|released| *released).await;
            *lock(&self.token) = "new".to_owned();
            Ok(())
        })
    }

    fn handles_unauthorized(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn does_not_retry_requests_that_were_cancelled_while_authorization_was_recovering() {
    let executed: Arc<Mutex<Vec<String>>> = Arc::default();
    let (fetch, _) = sync_fake({
        let executed = executed.clone();
        move |input| {
            if input.request.method != "POST" {
                return protocol_response(input);
            }
            if input.method() == "tools/call" && input.header("authorization") == Some("Bearer old")
            {
                return response(
                    401,
                    &[("www-authenticate", "Bearer")],
                    Some(text_chunks(&[])),
                );
            }
            if input.method() == "tools/call" {
                let name = input
                    .message
                    .as_ref()
                    .and_then(|message| message["params"]["name"].as_str())
                    .unwrap_or("")
                    .to_owned();
                lock(&executed).push(name);
            }
            protocol_response(input)
        }
    });
    let (release, _) = watch::channel(false);
    let auth = Arc::new(GatedAuth {
        token: Mutex::new("old".into()),
        release,
        waiting: AtomicUsize::new(0),
        refreshes: AtomicUsize::new(0),
    });
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.open_get_stream = Some(false);
    options.auth_provider = Some(auth.clone());
    let client = new_client();
    client
        .connect(Arc::new(
            StreamableHttpTransport::new(options).expect("transport"),
        ))
        .await
        .expect("connect");
    let controller = AbortController::new();
    let aborted = tokio::spawn({
        let client = client.clone();
        let options = McpRequestOptions {
            signal: Some(controller.signal()),
            ..McpRequestOptions::default()
        };
        async move {
            client
                .call_tool("aborted", Some(serde_json::Map::new()), &options)
                .await
        }
    });
    let timed_out = tokio::spawn({
        let client = client.clone();
        let options = McpRequestOptions {
            timeout_ms: Some(200),
            ..McpRequestOptions::default()
        };
        async move {
            client
                .call_tool("timed-out", Some(serde_json::Map::new()), &options)
                .await
        }
    });
    let kept = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .call_tool("kept", None, &McpRequestOptions::default())
                .await
        }
    });
    assert!(wait_for(|| auth.waiting.load(Ordering::SeqCst) == 3).await);
    controller.abort();
    let aborted = aborted.await.expect("task").expect_err("aborted");
    assert_eq!(aborted.name(), "AbortError");
    let timed_out = timed_out.await.expect("task").expect_err("timed out");
    assert!(matches!(timed_out, McpFailure::Timeout(_)));
    auth.release.send_replace(true);
    let kept = kept.await.expect("task").expect("kept");
    assert_eq!(serde_json::to_value(kept).expect("json"), hello());
    settle().await;
    assert_eq!(*lock(&executed), vec!["kept".to_owned()]);
    assert_eq!(auth.refreshes.load(Ordering::SeqCst), 1);
    client.close().await;
}

struct CountingAuth {
    calls: AtomicUsize,
}

impl AuthProvider for CountingAuth {
    fn token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            Some(format!(
                "token-{}",
                self.calls.fetch_add(1, Ordering::SeqCst) + 1
            ))
        })
    }
}

#[tokio::test]
async fn closes_the_session_with_the_last_requests_token_without_asking_the_auth_provider() {
    let (fetch, requests) = sync_fake(protocol_response);
    let auth = Arc::new(CountingAuth {
        calls: AtomicUsize::new(0),
    });
    let mut options = StreamableHttpTransportOptions::new(url());
    options.fetch = Some(fetch);
    options.open_get_stream = Some(false);
    options.auth_provider = Some(auth.clone());
    let client = new_client();
    client
        .connect(Arc::new(
            StreamableHttpTransport::new(options).expect("transport"),
        ))
        .await
        .expect("connect");
    let before = auth.calls.load(Ordering::SeqCst);
    client.close().await;
    assert_eq!(auth.calls.load(Ordering::SeqCst), before);
    let recorded = lock(&requests).clone();
    let deletes: Vec<&Recorded> = recorded
        .iter()
        .filter(|entry| entry.method == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 1);
    assert_eq!(
        deletes[0].headers.get("authorization").map(String::as_str),
        Some(format!("Bearer token-{before}").as_str())
    );
    assert_eq!(
        deletes[0].headers.get("mcp-session-id").map(String::as_str),
        Some("session-1")
    );
}

#[tokio::test]
async fn classifies_an_expired_established_session() {
    let posts = Arc::new(AtomicUsize::new(0));
    let (fetch, _) = sync_fake({
        let posts = posts.clone();
        move |input| {
            if input.request.method == "POST" && posts.fetch_add(1, Ordering::SeqCst) >= 2 {
                return text(404, &[], "gone");
            }
            protocol_response(input)
        }
    });
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, false)))
        .await
        .expect("connect");
    let error = client.list_tools(&defaults()).await.expect_err("expired");
    assert_eq!(error.name(), "McpSessionExpiredError");
    client.close().await;
}

fn stateless_response(input: &HandlerInput) -> McpHttpResponse {
    if input.request.method != "POST" {
        return empty(405);
    }
    let reply = |status: u16, payload: Value| {
        let mut body = json!({"jsonrpc": "2.0", "id": input.id()});
        if let (Some(target), Some(fields)) = (body.as_object_mut(), payload.as_object()) {
            target.extend(fields.clone());
        }
        json_response(status, &[("mcp-session-id", "ignored")], &body)
    };
    match input.method() {
        "initialize" => reply(
            400,
            json!({"error": {"code": -32022, "message": "Unsupported protocol version", "data": {"supported": ["2026-07-28"]}}}),
        ),
        "server/discover" => reply(
            200,
            json!({"result": {"supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}}),
        ),
        "tools/list" => reply(
            200,
            json!({"result": {"tools": [{
                "name": "deploy",
                "inputSchema": {"type": "object", "properties": {"region": {"type": "string", "x-mcp-header": "Region"}}},
            }]}}),
        ),
        "resources/read" => reply(
            404,
            json!({"error": {"code": -32602, "message": "Unknown resource"}}),
        ),
        _ => sse(&format!(
            "id: 1\ndata: {}\n\n",
            tool_result(&input.id(), "done")
        )),
    }
}

#[tokio::test]
async fn falls_back_from_a_rejected_initialize_and_sends_requests_without_a_session() {
    let (fetch, requests) = sync_fake(stateless_response);
    let transport = http_transport(fetch, true);
    let client = new_client();
    client
        .connect(Arc::new(transport.clone()))
        .await
        .expect("connect");
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    client.list_tools(&defaults()).await.expect("tools");
    let result = client
        .call_tool(
            "deploy",
            Some(object(json!({"region": "Zürich"}))),
            &defaults(),
        )
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": [{"type": "text", "text": "done"}]})
    );
    let error = client
        .read_resource("file:///missing", &defaults())
        .await
        .expect_err("unknown resource");
    let McpFailure::Rpc(error) = error else {
        panic!("expected an McpError");
    };
    assert_eq!(error.code, -32602);
    assert_eq!(error.message, "Unknown resource");
    client.close().await;
    assert_eq!(transport.session_id(), None);

    let recorded = lock(&requests).clone();
    let methods: Vec<String> = recorded.iter().map(Recorded::rpc_method).collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "server/discover",
            "tools/list",
            "tools/call",
            "resources/read"
        ]
    );
    assert!(!recorded[0].headers.contains_key("mcp-method"));
    for entry in &recorded[1..] {
        assert_eq!(
            entry
                .headers
                .get("mcp-protocol-version")
                .map(String::as_str),
            Some("2026-07-28")
        );
        assert_eq!(entry.headers.get("mcp-method"), Some(&entry.rpc_method()));
        assert!(!entry.headers.contains_key("mcp-session-id"));
    }
    let call = recorded
        .iter()
        .find(|entry| entry.rpc_method() == "tools/call")
        .expect("tools/call");
    assert_eq!(
        call.headers.get("mcp-name").map(String::as_str),
        Some("deploy")
    );
    assert_eq!(
        call.headers.get("mcp-param-region").map(String::as_str),
        Some("=?base64?WsO8cmljaA==?=")
    );
    let read = recorded
        .iter()
        .find(|entry| entry.rpc_method() == "resources/read")
        .expect("resources/read");
    assert_eq!(
        read.headers.get("mcp-name").map(String::as_str),
        Some("file:///missing")
    );
}

#[tokio::test]
async fn drops_the_session_of_an_initialize_answered_with_the_stateless_revision() {
    let (fetch, requests) = sync_fake(|input| {
        if input.request.method != "POST" || input.method() != "initialize" {
            return stateless_response(input);
        }
        json_response(
            200,
            &[("mcp-session-id", "session-1")],
            &json!({
                "jsonrpc": "2.0",
                "id": input.id(),
                "result": {"protocolVersion": "2026-07-28", "capabilities": {}, "serverInfo": {"name": "s", "version": "1"}},
            }),
        )
    });
    let transport = http_transport(fetch, true);
    let client = new_client();
    client.connect(Arc::new(transport)).await.expect("connect");
    client.list_tools(&defaults()).await.expect("tools");
    client.close().await;
    let recorded = lock(&requests).clone();
    let methods: Vec<String> = recorded.iter().map(Recorded::rpc_method).collect();
    assert_eq!(methods, ["initialize", "server/discover", "tools/list"]);
    assert!(
        recorded[1..]
            .iter()
            .all(|entry| !entry.headers.contains_key("mcp-session-id"))
    );
}

#[tokio::test]
async fn reports_a_sign_in_a_stateless_server_requires_after_rejecting_initialize() {
    let (fetch, _) = sync_fake(|input| {
        if input.method() == "initialize" {
            return json_response(
                400,
                &[],
                &json!({
                    "jsonrpc": "2.0",
                    "id": input.id(),
                    "error": {"code": -32020, "message": "Missing MCP-Protocol-Version header"},
                }),
            );
        }
        response(
            401,
            &[(
                "www-authenticate",
                "Bearer resource_metadata=\"https://example.com/meta\"",
            )],
            Some(text_chunks(&[])),
        )
    });
    let client = new_client();
    let error = client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect_err("sign-in required");
    assert_eq!(error.name(), "McpAuthRequiredError");
    let McpFailure::Http(error) = error else {
        panic!("expected an HTTP error");
    };
    assert_eq!(error.status, 401);
}

#[tokio::test]
async fn keeps_a_subscription_on_its_response_stream_and_ends_it_by_closing_the_stream() {
    let stream_closed = Arc::new(AtomicBool::new(false));
    let (fetch, requests) = sync_fake({
        let stream_closed = stream_closed.clone();
        move |input| {
            if input.request.method != "POST" || input.method() != "subscriptions/listen" {
                return stateless_response(input);
            }
            let meta = json!({"io.modelcontextprotocol/subscriptionId": input.id()});
            let ack = json!({
                "jsonrpc": "2.0",
                "method": "notifications/subscriptions/acknowledged",
                "params": {"_meta": meta, "notifications": {"toolsListChanged": true}},
            });
            let changed = json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed",
                "params": {"_meta": meta},
            });
            open_sse(
                &format!("data: {ack}\n\ndata: {changed}\n\n"),
                &stream_closed,
            )
        }
    });
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect("connect");
    let changes = Arc::new(AtomicUsize::new(0));
    let _ = client.on_notification("notifications/tools/list_changed", {
        let changes = changes.clone();
        Arc::new(move |_| {
            changes.fetch_add(1, Ordering::SeqCst);
        })
    });
    let filter: SubscriptionFilter =
        serde_json::from_value(json!({"toolsListChanged": true})).expect("filter");
    let subscription = client
        .listen(&filter, &McpListenOptions::default())
        .await
        .expect("listen");
    assert!(wait_for(|| changes.load(Ordering::SeqCst) == 1).await);
    subscription.close();
    subscription.closed().await.expect("closed");
    assert!(wait_for(|| stream_closed.load(Ordering::SeqCst)).await);
    client.close().await;
    let recorded = lock(&requests).clone();
    let listen = recorded
        .iter()
        .find(|entry| entry.rpc_method() == "subscriptions/listen")
        .expect("listen request");
    assert_eq!(
        listen.headers.get("mcp-method").map(String::as_str),
        Some("subscriptions/listen")
    );
    assert!(
        !recorded
            .iter()
            .any(|entry| entry.rpc_method() == "notifications/cancelled")
    );
}

#[tokio::test]
async fn cancels_a_request_by_closing_its_response_stream_and_does_not_resume_streams() {
    let wait_dropped = Arc::new(AtomicBool::new(false));
    let (fetch, requests) = sync_fake({
        let wait_dropped = wait_dropped.clone();
        move |input| {
            if input.request.method != "POST" || input.method() != "tools/call" {
                return stateless_response(input);
            }
            let name = input
                .message
                .as_ref()
                .and_then(|message| message["params"]["name"].as_str())
                .unwrap_or("")
                .to_owned();
            if name == "dropped" {
                return sse("id: 1\nretry: 5\ndata:\n\n");
            }
            open_sse(": waiting\n\n", &wait_dropped)
        }
    });
    let client = new_client();
    client
        .connect(Arc::new(http_transport(fetch, true)))
        .await
        .expect("connect");
    let controller = AbortController::new();
    let waiting = tokio::spawn({
        let client = client.clone();
        let options = McpRequestOptions {
            signal: Some(controller.signal()),
            ..McpRequestOptions::default()
        };
        async move {
            client
                .call_tool("wait", Some(serde_json::Map::new()), &options)
                .await
        }
    });
    assert!(
        wait_for(|| lock(&requests)
            .iter()
            .any(|entry| entry.rpc_method() == "tools/call"))
        .await
    );
    controller.abort_with_reason("stop");
    let error = waiting.await.expect("task").expect_err("aborted");
    assert!(error.message().contains("MCP request aborted"));
    assert!(wait_for(|| wait_dropped.load(Ordering::SeqCst)).await);

    let error = client
        .call_tool("dropped", None, &defaults())
        .await
        .expect_err("stream ends");
    assert!(
        error
            .message()
            .contains("MCP response stream failed: stream ended without a response")
    );
    client.close().await;
    let recorded = lock(&requests).clone();
    assert!(!recorded.iter().any(|entry| entry.method == "GET"));
    assert!(
        !recorded
            .iter()
            .any(|entry| entry.rpc_method() == "notifications/cancelled")
    );
}

#[tokio::test]
async fn reaches_the_server_with_a_default_client_when_no_fetch_is_configured() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let sent = sent.clone();
            tokio::spawn(async move {
                let mut buffer = [0_u8; 4096];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let _ = sent.send(text.lines().next().unwrap_or("").to_owned());
                let body = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
            });
        }
    });
    let mut options = StreamableHttpTransportOptions::new(
        Url::parse(&format!("http://127.0.0.1:{port}/mcp")).unwrap(),
    );
    options.open_get_stream = Some(false);
    let transport = StreamableHttpTransport::new(options).expect("transport");
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let _ = transport.on_message({
        let messages = messages.clone();
        Arc::new(move |message| lock(&messages).push(message))
    });
    transport.start().await.expect("start");

    transport
        .send(
            JsonRpcMessage::request(1, "tools/list", None),
            McpTransportSendOptions::default(),
        )
        .await
        .expect("send");
    transport.close().await;

    assert_eq!(received.recv().await.unwrap(), "POST /mcp HTTP/1.1");
    assert_eq!(lock(&messages).len(), 1);
}
