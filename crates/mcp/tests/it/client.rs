use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use pixy_mcp::abort::AbortController;
use pixy_mcp::client::{
    McpClient, McpClientOptions, McpExtensionAnswer, McpListenOptions, McpRequestOptions, McpRoots,
};
use pixy_mcp::protocol::jsonrpc::{JsonRpcMessage, JsonRpcRequest, McpError, McpFailure};
use pixy_mcp::protocol::types::{
    ClientCapabilities, LATEST_PROTOCOL_VERSION, LoggingLevel, McpProtocolMode, Root,
    SubscriptionFilter,
};
use pixy_mcp::testing::{InMemoryTransport, create_in_memory_transport_pair};
use pixy_mcp::transports::transport::{
    McpTransport, McpTransportCloseListener, McpTransportErrorListener,
    McpTransportMessageListener, McpTransportSendOptions,
};
use serde_json::{Map, Value, json};

use crate::support::{lock, object, settle, values, wait_for};

type ProgressSeen = (Value, f64, Option<f64>);

type Handler =
    Arc<dyn Fn(JsonRpcRequest) -> BoxFuture<'static, Result<Value, McpFailure>> + Send + Sync>;

struct TestServer {
    transport: InMemoryTransport,
    messages: Arc<Mutex<Vec<JsonRpcMessage>>>,
    handlers: Arc<Mutex<HashMap<String, Handler>>>,
}

impl TestServer {
    fn set_handler(
        &self,
        method: &str,
        handler: impl Fn(&JsonRpcRequest) -> Result<Value, McpFailure> + Send + Sync + 'static,
    ) {
        lock(&self.handlers).insert(
            method.to_owned(),
            Arc::new(move |request| {
                let outcome = handler(&request);
                Box::pin(async move { outcome })
            }),
        );
    }

    fn set_async_handler(
        &self,
        method: &str,
        handler: impl Fn(JsonRpcRequest) -> BoxFuture<'static, Result<Value, McpFailure>>
        + Send
        + Sync
        + 'static,
    ) {
        lock(&self.handlers).insert(method.to_owned(), Arc::new(handler));
    }

    fn set_pending(&self, method: &str) {
        self.set_async_handler(method, |_| Box::pin(futures::future::pending()));
    }

    fn messages(&self) -> Vec<Value> {
        values(&self.messages)
    }

    fn requests(&self) -> Vec<JsonRpcRequest> {
        lock(&self.messages)
            .iter()
            .filter_map(|message| match message {
                JsonRpcMessage::Request(request) => Some(request.clone()),
                _ => None,
            })
            .collect()
    }

    fn request_methods(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .map(|request| request.method)
            .collect()
    }

    fn contains(&self, expected: &Value) -> bool {
        self.messages().iter().any(|message| message == expected)
    }

    fn has_cancelled(&self) -> bool {
        lock(&self.messages).iter().any(|message| {
            matches!(message, JsonRpcMessage::Notification(notification) if notification.method == "notifications/cancelled")
        })
    }
}

fn params_of(request: &JsonRpcRequest) -> Value {
    request.params.clone().unwrap_or(Value::Null)
}

fn rpc_error(code: i64, message: &str) -> McpFailure {
    McpFailure::rpc(code, message)
}

fn create_server() -> (InMemoryTransport, TestServer) {
    let pair = create_in_memory_transport_pair();
    let handlers: Arc<Mutex<HashMap<String, Handler>>> = Arc::default();
    let messages: Arc<Mutex<Vec<JsonRpcMessage>>> = Arc::default();
    let server_transport = pair.server.clone();
    let _ = pair.server.on_message({
        let handlers = handlers.clone();
        let messages = messages.clone();
        let transport = server_transport.clone();
        Arc::new(move |message| {
            lock(&messages).push(message.clone());
            let JsonRpcMessage::Request(request) = message else {
                return;
            };
            let handler = lock(&handlers).get(&request.method).cloned();
            let transport = transport.clone();
            tokio::spawn(async move {
                let outcome = match handler {
                    Some(handler) => handler(request.clone()).await,
                    None => Err(rpc_error(
                        -32601,
                        &format!("Method not found: {}", request.method),
                    )),
                };
                let reply = match outcome {
                    Ok(result) => JsonRpcMessage::success(request.id.clone(), result),
                    Err(error) => {
                        let (code, message, data) = match &error {
                            McpFailure::Rpc(error) => {
                                (error.code, error.message.clone(), error.data.clone())
                            }
                            other => (-32603, other.message(), None),
                        };
                        JsonRpcMessage::failure(
                            request.id.clone(),
                            pixy_mcp::protocol::jsonrpc::JsonRpcErrorObject {
                                code,
                                message,
                                data,
                            },
                        )
                    }
                };
                let _ = transport
                    .send(reply, McpTransportSendOptions::default())
                    .await;
            });
        })
    });
    let server = TestServer {
        transport: pair.server,
        messages,
        handlers,
    };
    server.set_handler("initialize", |_| {
        Ok(json!({
            "protocolVersion": LATEST_PROTOCOL_VERSION,
            "capabilities": {"tools": {"listChanged": true}},
            "serverInfo": {"name": "test-server", "version": "1.0.0"},
            "instructions": "Use test tools.",
        }))
    });
    (pair.client, server)
}

async fn start_server(server: &TestServer) {
    server.transport.start().await.expect("server start");
}

async fn connect() -> (McpClient, TestServer) {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    let client = McpClient::new(McpClientOptions::new("test-client", "2.0.0"));
    client
        .connect(Arc::new(client_transport))
        .await
        .expect("connect");
    (client, server)
}

fn defaults() -> McpRequestOptions {
    McpRequestOptions::default()
}

async fn send_from(server: &TestServer, message: JsonRpcMessage) {
    server
        .transport
        .send(message, McpTransportSendOptions::default())
        .await
        .expect("server send");
}

fn error_text(error: &McpFailure) -> String {
    error.message()
}

#[tokio::test]
async fn initializes_the_connection_before_exposing_server_information() {
    let (client, server) = connect().await;
    assert_eq!(client.connection_state().as_str(), "connected");
    assert_eq!(
        client.protocol_version().as_deref(),
        Some(LATEST_PROTOCOL_VERSION)
    );
    assert_eq!(
        serde_json::to_value(client.server_info()).expect("info"),
        json!({"name": "test-server", "version": "1.0.0"})
    );
    assert_eq!(
        serde_json::to_value(client.server_capabilities()).expect("capabilities"),
        json!({"tools": {"listChanged": true}})
    );
    assert_eq!(client.instructions().as_deref(), Some("Use test tools."));
    settle().await;
    assert_eq!(
        server.messages(),
        vec![
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": LATEST_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "2.0.0"},
                },
            }),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        ]
    );
    client.close().await;
}

#[tokio::test]
async fn paginates_tools_and_preserves_protocol_tool_definitions() {
    let (client, server) = connect().await;
    server.set_handler("tools/list", |request| {
        let cursor = params_of(request).get("cursor").cloned();
        Ok(if cursor.is_none() {
            json!({
                "tools": [{"name": "search", "description": "Search", "inputSchema": {"type": "object"}}],
                "nextCursor": "page-2",
            })
        } else {
            json!({
                "tools": [{
                    "name": "read",
                    "inputSchema": {"type": "object"},
                    "outputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": true},
                }],
                "nextCursor": "",
            })
        })
    });
    let tools = client.list_tools(&defaults()).await.expect("tools");
    assert_eq!(
        serde_json::to_value(tools).expect("json"),
        json!([
            {"name": "search", "description": "Search", "inputSchema": {"type": "object"}},
            {
                "name": "read",
                "inputSchema": {"type": "object"},
                "outputSchema": {"type": "object"},
                "annotations": {"readOnlyHint": true},
            },
        ])
    );
    client.close().await;
}

#[tokio::test]
async fn lists_and_reads_resources() {
    let (client, server) = connect().await;
    server.set_handler("resources/list", |request| {
        Ok(if params_of(request).get("cursor").is_none() {
            json!({"resources": [{"uri": "file:///a", "name": "a", "mimeType": "text/plain"}], "nextCursor": "2"})
        } else {
            json!({"resources": [{"uri": "file:///b"}]})
        })
    });
    server.set_handler("resources/templates/list", |_| {
        Ok(json!({"resourceTemplates": [{"uriTemplate": "repo://{owner}/{repo}", "name": "repo"}]}))
    });
    server.set_handler("resources/read", |request| {
        Ok(json!({"contents": [{"uri": params_of(request)["uri"], "text": "hello"}]}))
    });
    let options = defaults();
    assert_eq!(
        serde_json::to_value(client.list_resources(&options).await.expect("resources"))
            .expect("json"),
        json!([
            {"uri": "file:///a", "name": "a", "mimeType": "text/plain"},
            {"uri": "file:///b", "name": "file:///b"},
        ])
    );
    assert_eq!(
        serde_json::to_value(
            client
                .list_resource_templates(&options)
                .await
                .expect("templates")
        )
        .expect("json"),
        json!([{"uriTemplate": "repo://{owner}/{repo}", "name": "repo"}])
    );
    assert_eq!(
        serde_json::to_value(
            client
                .list_resources_page(None, &options)
                .await
                .expect("page")
        )
        .expect("json"),
        json!({"resources": [{"uri": "file:///a", "name": "a", "mimeType": "text/plain"}], "nextCursor": "2"})
    );
    assert_eq!(
        serde_json::to_value(
            client
                .list_resources_page(Some("2"), &options)
                .await
                .expect("page")
        )
        .expect("json"),
        json!({"resources": [{"uri": "file:///b", "name": "file:///b"}]})
    );
    assert_eq!(
        serde_json::to_value(
            client
                .read_resource("file:///a", &options)
                .await
                .expect("read")
        )
        .expect("json"),
        json!({"contents": [{"uri": "file:///a", "text": "hello"}]})
    );

    server.set_handler("resources/read", |_| {
        Ok(json!({"contents": [{"uri": "file:///a"}]}))
    });
    let error = client
        .read_resource("file:///a", &options)
        .await
        .expect_err("invalid contents");
    assert!(error_text(&error).contains("Invalid contents in MCP resources/read result"));
    server.set_handler("resources/list", |_| {
        Ok(json!({"resources": [{"name": "no uri"}]}))
    });
    let error = client
        .list_resources(&options)
        .await
        .expect_err("invalid entry");
    assert!(error_text(&error).contains("Invalid entry in MCP resources/list result"));
    client.close().await;
}

#[tokio::test]
async fn returns_structured_tool_content_and_surfaces_json_rpc_errors() {
    let (client, server) = connect().await;
    server.set_handler("tools/call", |request| {
        let params = params_of(request);
        if params["name"] == "fail" {
            return Err(McpFailure::Rpc(McpError::new(
                1234,
                "tool failed",
                Some(json!({"retryable": false})),
            )));
        }
        Ok(json!({
            "content": [{"type": "text", "text": "ok"}],
            "structuredContent": {"count": params["arguments"]["count"]},
        }))
    });
    let counted = client
        .call_tool("count", Some(object(json!({"count": 3}))), &defaults())
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(counted).expect("json"),
        json!({"content": [{"type": "text", "text": "ok"}], "structuredContent": {"count": 3}})
    );
    let error = client
        .call_tool("fail", None, &defaults())
        .await
        .expect_err("failure");
    let McpFailure::Rpc(error) = error else {
        panic!("expected an McpError");
    };
    assert_eq!(error.code, 1234);
    assert_eq!(error.message, "tool failed");
    assert_eq!(error.data, Some(json!({"retryable": false})));
    client.close().await;
}

#[tokio::test(start_paused = true)]
async fn renews_the_timeout_on_progress() {
    let (client, server) = connect().await;
    let transport = server.transport.clone();
    server.set_async_handler("tools/call", move |request| {
        let token = params_of(&request)["_meta"]["progressToken"].clone();
        let transport = transport.clone();
        Box::pin(async move {
            tokio::spawn({
                let transport = transport.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let _ = transport
                        .send(
                            JsonRpcMessage::notification(
                                "notifications/progress",
                                Some(json!({"progressToken": token, "progress": 1, "total": 2})),
                            ),
                            McpTransportSendOptions::default(),
                        )
                        .await;
                }
            });
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(json!({"content": [{"type": "text", "text": "done"}]}))
        })
    });
    let progress: Arc<Mutex<Vec<ProgressSeen>>> = Arc::default();
    let options = McpRequestOptions {
        timeout_ms: Some(50),
        on_progress: Some({
            let progress = progress.clone();
            Arc::new(move |update| {
                lock(&progress).push((
                    update.progress_token.to_value(),
                    update.progress,
                    update.total,
                ));
            })
        }),
        ..McpRequestOptions::default()
    };
    let result = client
        .call_tool("slow", Some(Map::new()), &options)
        .await
        .expect("call survives past the first timeout window");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": [{"type": "text", "text": "done"}]})
    );
    assert_eq!(*lock(&progress), vec![(json!(2), 1.0, Some(2.0))]);
    client.close().await;
}

#[tokio::test]
async fn cancels_aborted_and_timed_out_requests() {
    let (client, server) = connect().await;
    server.set_pending("tools/call");
    let controller = AbortController::new();
    let call = tokio::spawn({
        let client = client.clone();
        let options = McpRequestOptions {
            signal: Some(controller.signal()),
            ..McpRequestOptions::default()
        };
        async move { client.call_tool("wait", Some(Map::new()), &options).await }
    });
    settle().await;
    controller.abort_with_reason("stop");
    let error = call.await.expect("task").expect_err("aborted");
    assert_eq!(error.name(), "AbortError");
    settle().await;
    assert!(server.contains(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": {"requestId": 2, "reason": "stop"},
    })));

    let options = McpRequestOptions {
        timeout_ms: Some(5),
        ..McpRequestOptions::default()
    };
    let error = client
        .call_tool("wait", Some(Map::new()), &options)
        .await
        .expect_err("timed out");
    assert!(matches!(error, McpFailure::Timeout(5)));
    client.close().await;
}

#[tokio::test]
async fn reports_transport_errors_without_failing_pending_requests() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    client
        .connect(Arc::new(client_transport.clone()))
        .await
        .expect("connect");
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let _ = client.on_error({
        let errors = errors.clone();
        Arc::new(move |error| lock(&errors).push(error.message()))
    });
    let (respond, responded) = tokio::sync::oneshot::channel::<()>();
    let responded = Arc::new(Mutex::new(Some(responded)));
    server.set_async_handler("tools/call", move |_| {
        let receiver = lock(&responded).take();
        Box::pin(async move {
            if let Some(receiver) = receiver {
                let _ = receiver.await;
            }
            Ok(json!({"content": []}))
        })
    });
    let call = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .call_tool("wait", None, &McpRequestOptions::default())
                .await
        }
    });
    settle().await;
    client_transport.emit_error(McpFailure::other("stray log line"));
    let _ = respond.send(());
    let result = call.await.expect("task").expect("call");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": []})
    );
    assert_eq!(*lock(&errors), vec!["stray log line".to_owned()]);
    client.close().await;
}

#[tokio::test]
async fn accepts_servers_that_answer_with_an_older_protocol_version() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    server.set_handler("initialize", |_| {
        Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "serverInfo": {"name": "old-server", "version": "0.1.0"},
        }))
    });
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    client
        .connect(Arc::new(client_transport))
        .await
        .expect("connect");
    assert_eq!(client.protocol_version().as_deref(), Some("2024-11-05"));
    client.close().await;

    let (unsupported_transport, unsupported) = create_server();
    start_server(&unsupported).await;
    unsupported.set_handler("initialize", |_| {
        Ok(json!({
            "protocolVersion": "1999-01-01",
            "capabilities": {},
            "serverInfo": {"name": "ancient-server", "version": "0.1.0"},
        }))
    });
    let rejected = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    let error = rejected
        .connect(Arc::new(unsupported_transport))
        .await
        .expect_err("unsupported version");
    assert!(error.message().contains("unsupported protocol version"));
    assert_eq!(rejected.connection_state().as_str(), "closed");
}

#[tokio::test]
async fn defaults_missing_tool_result_content_to_an_empty_list() {
    let (client, server) = connect().await;
    server.set_handler("tools/call", |_| {
        Ok(json!({"structuredContent": {"ok": true}}))
    });
    let result = client
        .call_tool("structured", None, &defaults())
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": [], "structuredContent": {"ok": true}})
    );
    server.set_handler("tools/call", |_| Ok(json!({"content": "not a list"})));
    let error = client
        .call_tool("broken", None, &defaults())
        .await
        .expect_err("invalid");
    assert!(error.message().contains("Invalid MCP tools/call result"));
    client.close().await;
}

#[tokio::test]
async fn accepts_structured_content_that_is_not_an_object() {
    let (client, server) = connect().await;
    for structured in [
        json!([{"id": 1}, {"id": 2}]),
        Value::Null,
        json!("text"),
        json!(3),
        json!(false),
    ] {
        let expected = structured.clone();
        server.set_handler("tools/call", move |_| {
            Ok(json!({"content": [], "structuredContent": expected.clone()}))
        });
        let result = client
            .call_tool("structured", None, &defaults())
            .await
            .expect("call");
        assert_eq!(
            serde_json::to_value(result).expect("json"),
            json!({"content": [], "structuredContent": structured})
        );
    }
    client.close().await;
}

#[tokio::test]
async fn does_not_send_notifications_cancelled_for_a_timed_out_initialize() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    server.set_pending("initialize");
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.request_timeout_ms = Some(5);
    let client = McpClient::new(options);
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("timeout");
    assert!(matches!(error, McpFailure::Timeout(_)));
    settle().await;
    assert!(!server.has_cancelled());
}

#[tokio::test]
async fn notifies_close_listeners_once_when_the_transport_drops() {
    let (client, server) = connect().await;
    let closed = Arc::new(AtomicUsize::new(0));
    let _ = client.on_close({
        let closed = closed.clone();
        Arc::new(move || {
            closed.fetch_add(1, Ordering::SeqCst);
        })
    });
    server.set_pending("tools/call");
    let pending = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .call_tool("wait", None, &McpRequestOptions::default())
                .await
        }
    });
    settle().await;
    server.transport.close().await;
    let error = pending.await.expect("task").expect_err("closed");
    assert!(error.message().contains("MCP connection closed"));
    assert_eq!(client.connection_state().as_str(), "closed");
    client.close().await;
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn answers_roots_list_and_dispatches_notifications() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.roots = Some(McpRoots::Static(vec![Root {
        uri: "file:///workspace".into(),
        name: Some("workspace".into()),
    }]));
    let client = McpClient::new(options);
    client
        .connect(Arc::new(client_transport))
        .await
        .expect("connect");
    let changed: Arc<Mutex<Vec<Option<Value>>>> = Arc::default();
    let _ = client.on_notification("notifications/tools/list_changed", {
        let changed = changed.clone();
        Arc::new(move |params| lock(&changed).push(params))
    });
    send_from(
        &server,
        JsonRpcMessage::request("roots", "roots/list", None),
    )
    .await;
    send_from(
        &server,
        JsonRpcMessage::notification("notifications/tools/list_changed", None),
    )
    .await;
    settle().await;
    assert!(server.contains(&json!({
        "jsonrpc": "2.0",
        "id": "roots",
        "result": {"roots": [{"uri": "file:///workspace", "name": "workspace"}]},
    })));
    assert_eq!(*lock(&changed), vec![None]);
    client.close().await;
}

fn stateless_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test-client", "version": "1.0.0"},
        "io.modelcontextprotocol/clientCapabilities": {"roots": {}},
    })
}

fn create_stateless_server() -> (InMemoryTransport, TestServer) {
    let (client_transport, server) = create_server();
    server.set_handler("initialize", |_| {
        Err(McpFailure::Rpc(McpError::new(
            -32022,
            "Unsupported protocol version: 2025-11-25",
            Some(json!({"supported": ["2026-07-28"], "requested": "2025-11-25"})),
        )))
    });
    server.set_handler("server/discover", |_| {
        Ok(json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "instructions": "Stateless tools.",
            "resultType": "complete",
            "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "stateless-server", "version": "3.0.0"}},
        }))
    });
    (client_transport, server)
}

type SentLog = Arc<Mutex<Vec<(String, Option<Vec<(String, String)>>)>>>;

struct RecordingTransport {
    inner: InMemoryTransport,
    sends_headers: bool,
    sent: SentLog,
}

impl McpTransport for RecordingTransport {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        self.inner.start()
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        let method = match &message {
            JsonRpcMessage::Request(request) => Some(request.method.clone()),
            JsonRpcMessage::Notification(notification) => Some(notification.method.clone()),
            JsonRpcMessage::Response(_) => None,
        };
        if let Some(method) = method {
            lock(&self.sent).push((
                method,
                options.headers.as_ref().map(|headers| {
                    headers
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect()
                }),
            ));
        }
        self.inner.send(message, McpTransportSendOptions::default())
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        self.inner.close()
    }

    fn on_message(&self, listener: McpTransportMessageListener) -> pixy_mcp::abort::Dispose {
        self.inner.on_message(listener)
    }

    fn on_error(&self, listener: McpTransportErrorListener) -> pixy_mcp::abort::Dispose {
        self.inner.on_error(listener)
    }

    fn on_close(&self, listener: McpTransportCloseListener) -> pixy_mcp::abort::Dispose {
        self.inner.on_close(listener)
    }

    fn sends_headers(&self) -> bool {
        self.sends_headers
    }
}

struct StatelessOptions {
    pinned: bool,
    log_level: Option<LoggingLevel>,
    sends_headers: bool,
    capabilities: Option<ClientCapabilities>,
}

impl Default for StatelessOptions {
    fn default() -> Self {
        Self {
            pinned: false,
            log_level: None,
            sends_headers: true,
            capabilities: None,
        }
    }
}

fn stateless_client_options(options: &StatelessOptions) -> McpClientOptions {
    let mut client_options = McpClientOptions::new("test-client", "1.0.0");
    client_options.roots = Some(McpRoots::Static(vec![Root {
        uri: "file:///workspace".into(),
        name: Some("workspace".into()),
    }]));
    if options.pinned {
        client_options.protocol = McpProtocolMode::Stateless;
    }
    client_options.log_level = options.log_level;
    client_options
        .capabilities
        .clone_from(&options.capabilities);
    client_options
}

async fn connect_stateless(options: StatelessOptions) -> (McpClient, TestServer, SentLog) {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    let sent: SentLog = Arc::default();
    let transport = RecordingTransport {
        inner: client_transport,
        sends_headers: options.sends_headers,
        sent: sent.clone(),
    };
    let client = McpClient::new(stateless_client_options(&options));
    client.connect(Arc::new(transport)).await.expect("connect");
    (client, server, sent)
}

fn tool_call_params(server: &TestServer) -> Vec<Value> {
    server
        .requests()
        .into_iter()
        .filter(|request| request.method == "tools/call")
        .map(|request| params_of(&request))
        .collect()
}

#[tokio::test]
async fn asks_with_server_discover_only_when_the_server_rejects_initialize() {
    let (client, server, _) = connect_stateless(StatelessOptions {
        log_level: Some(LoggingLevel::Info),
        ..StatelessOptions::default()
    })
    .await;
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(
        serde_json::to_value(client.server_info()).expect("info"),
        json!({"name": "stateless-server", "version": "3.0.0"})
    );
    assert_eq!(
        serde_json::to_value(client.server_capabilities()).expect("capabilities"),
        json!({"tools": {}})
    );
    assert_eq!(client.instructions().as_deref(), Some("Stateless tools."));
    server.set_handler("tools/list", |_| Ok(json!({"tools": []})));
    client.list_tools(&defaults()).await.expect("tools");
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.method.as_str())
            .collect::<Vec<_>>(),
        ["initialize", "server/discover", "tools/list"]
    );
    assert_eq!(server.messages().len(), requests.len());
    let mut meta = stateless_meta();
    meta["io.modelcontextprotocol/logLevel"] = json!("info");
    assert_eq!(params_of(&requests[1]), json!({"_meta": meta}));
    assert_eq!(params_of(&requests[2]), json!({"_meta": meta}));
    client.close().await;
}

#[tokio::test]
async fn speaks_only_the_stateless_revision_when_pinned() {
    let (client, server, _) = connect_stateless(StatelessOptions {
        pinned: true,
        ..StatelessOptions::default()
    })
    .await;
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(server.request_methods(), ["server/discover"]);
    client.close().await;

    let (legacy_transport, legacy) = create_server();
    start_server(&legacy).await;
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.protocol = McpProtocolMode::Stateless;
    let pinned = McpClient::new(options);
    let error = pinned
        .connect(Arc::new(legacy_transport))
        .await
        .expect_err("legacy server");
    assert!(
        error
            .message()
            .contains("Method not found: server/discover")
    );
    assert_eq!(legacy.request_methods(), ["server/discover"]);
}

#[tokio::test]
async fn reports_the_initialize_error_when_server_discover_fails_too() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    server.set_handler("initialize", |_| Err(rpc_error(-32600, "bad initialize")));
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("fails");
    assert!(error.message().contains("bad initialize"));
    assert_eq!(server.request_methods(), ["initialize", "server/discover"]);

    let (silent_transport, silent) = create_server();
    start_server(&silent).await;
    silent.set_handler("initialize", |_| Err(rpc_error(-32600, "bad initialize")));
    silent.set_pending("server/discover");
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.request_timeout_ms = Some(20);
    let waiting = McpClient::new(options);
    let error = waiting
        .connect(Arc::new(silent_transport))
        .await
        .expect_err("silent discover");
    assert!(error.message().contains("bad initialize"));
}

#[tokio::test]
async fn asks_with_server_discover_when_initialize_is_answered_with_the_stateless_revision() {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    server.set_handler("initialize", |_| {
        Ok(json!({
            "protocolVersion": "2026-07-28",
            "capabilities": {},
            "serverInfo": {"name": "stateless-server", "version": "3.0.0"},
        }))
    });
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    client
        .connect(Arc::new(client_transport))
        .await
        .expect("connect");
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(server.request_methods(), ["initialize", "server/discover"]);
    assert_eq!(server.messages().len(), 2);
    client.close().await;
}

#[tokio::test]
async fn reports_the_server_discover_error_when_the_rejection_proved_a_stateless_server() {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    server.set_handler("server/discover", |_| {
        Err(rpc_error(
            -32021,
            "Missing required client capability: elicitation",
        ))
    });
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("fails");
    assert!(
        error
            .message()
            .contains("Missing required client capability: elicitation")
    );
}

#[tokio::test]
async fn reports_the_initialize_rejection_when_the_server_is_gone_after_it() {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    let transport = server.transport.clone();
    server.set_async_handler("server/discover", move |_| {
        let transport = transport.clone();
        Box::pin(async move {
            transport.close().await;
            futures::future::pending().await
        })
    });
    let client = McpClient::new(McpClientOptions::new("test-client", "1.0.0"));
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("fails");
    assert_eq!(error.name(), "McpInitializeRejectedError");
    assert_eq!(error.message(), "Unsupported protocol version: 2025-11-25");
    let McpFailure::InitializeRejected(rejected) = error else {
        panic!("expected McpInitializeRejectedError");
    };
    assert_eq!(
        rejected.rejection.as_rpc().map(|error| error.code),
        Some(-32022)
    );
    assert_eq!(rejected.discover_error.name(), "McpConnectionClosedError");
}

#[tokio::test]
async fn bounds_the_request_that_opens_the_connection_with_connect_timeout_ms() {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    server.set_pending("server/discover");
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.protocol = McpProtocolMode::Stateless;
    options.request_timeout_ms = Some(60_000);
    options.connect_timeout_ms = Some(20);
    let client = McpClient::new(options);
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("timeout");
    assert!(error.message().contains("MCP request timed out after 20ms"));
}

#[tokio::test]
async fn does_not_ask_with_server_discover_when_initialize_fails_without_an_answer() {
    let (client_transport, server) = create_server();
    start_server(&server).await;
    server.set_pending("initialize");
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.request_timeout_ms = Some(5);
    let client = McpClient::new(options);
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("timeout");
    assert!(matches!(error, McpFailure::Timeout(_)));
    assert_eq!(server.request_methods(), ["initialize"]);
}

#[tokio::test]
async fn rejects_a_discover_result_without_this_clients_version() {
    let (client_transport, server) = create_stateless_server();
    start_server(&server).await;
    server.set_handler("server/discover", |_| {
        Ok(json!({"supportedVersions": ["2027-01-01"], "capabilities": {}}))
    });
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.protocol = McpProtocolMode::Stateless;
    let client = McpClient::new(options);
    let error = client
        .connect(Arc::new(client_transport))
        .await
        .expect_err("fails");
    assert!(
        error
            .message()
            .contains("MCP server supports none of this client's protocol versions: 2027-01-01")
    );
}

#[tokio::test]
async fn answers_input_requests_and_sends_the_request_again_until_it_completes() {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    server.set_handler("tools/call", |request| {
        let params = params_of(request);
        if params.get("requestState").is_none() {
            return Ok(json!({
                "resultType": "input_required",
                "inputRequests": {"roots": {"method": "roots/list"}},
                "requestState": "state-1",
            }));
        }
        Ok(json!({
            "resultType": "complete",
            "content": [{"type": "text", "text": params["inputResponses"].to_string()}],
        }))
    });
    let result = client
        .call_tool("needs-roots", Some(object(json!({"a": 1}))), &defaults())
        .await
        .expect("call");
    let roots = json!({"roots": [{"uri": "file:///workspace", "name": "workspace"}]});
    assert_eq!(
        serde_json::to_value(&result.content).expect("json"),
        json!([{"type": "text", "text": json!({"roots": roots}).to_string()}])
    );
    let calls = tool_call_params(&server);
    assert_eq!(
        calls,
        vec![
            json!({"name": "needs-roots", "arguments": {"a": 1}, "_meta": stateless_meta()}),
            json!({
                "name": "needs-roots",
                "arguments": {"a": 1},
                "inputResponses": {"roots": roots},
                "requestState": "state-1",
                "_meta": stateless_meta(),
            }),
        ]
    );
    let ids: std::collections::HashSet<String> = server
        .requests()
        .into_iter()
        .filter(|request| request.method == "tools/call")
        .map(|request| request.id.to_value().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    client.close().await;
}

#[tokio::test]
async fn fails_requests_that_ask_for_input_the_client_does_not_provide_or_that_never_complete() {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    server.set_handler("tools/call", |request| {
        Ok(if params_of(request)["name"] == "form" {
            json!({
                "resultType": "input_required",
                "inputRequests": {"form": {"method": "elicitation/create", "params": {}}},
            })
        } else {
            json!({"resultType": "input_required", "requestState": "again"})
        })
    });
    let options = defaults();
    let error = client
        .call_tool("form", None, &options)
        .await
        .expect_err("form");
    assert!(
        error.message().contains(
            "MCP server asked for input this client does not provide: elicitation/create"
        )
    );
    let error = client
        .call_tool("loop", None, &options)
        .await
        .expect_err("loop");
    assert!(
        error
            .message()
            .contains("MCP tools/call still asks for input after 16 rounds")
    );
    server.set_handler("tools/list", |_| {
        Ok(json!({"resultType": "input_required", "requestState": "x"}))
    });
    let error = client.list_tools(&options).await.expect_err("list asks");
    assert!(
        error
            .message()
            .contains("MCP tools/list result asks for input, which it may not")
    );
    server.set_handler("tools/list", |_| {
        Ok(json!({"resultType": "task", "tools": []}))
    });
    let error = client.list_tools(&options).await.expect_err("task");
    assert!(
        error
            .message()
            .contains("Unsupported MCP tools/list result type: task")
    );
    server.set_handler("tools/list", |_| Ok(json!({"resultType": 1, "tools": []})));
    let error = client.list_tools(&options).await.expect_err("numeric");
    assert!(
        error
            .message()
            .contains("Unsupported MCP tools/list result type: 1")
    );
    server.set_handler("tools/call", |_| {
        Ok(json!({"resultType": "upload_required", "uploads": [], "requestState": "s"}))
    });
    let error = client
        .call_tool("upload", None, &options)
        .await
        .expect_err("upload");
    assert!(
        error
            .message()
            .contains("Unsupported MCP tools/call result type: upload_required")
    );
    client.close().await;
}

#[tokio::test]
async fn declares_extensions_and_reads_the_servers() {
    let extensions = object(json!({"io.modelcontextprotocol/files": {"upload": {}}}));
    let (client, server, _) = connect_stateless(StatelessOptions {
        capabilities: Some(ClientCapabilities {
            extensions: Some(extensions.clone()),
            ..ClientCapabilities::default()
        }),
        ..StatelessOptions::default()
    })
    .await;
    server.set_handler("tools/list", |_| Ok(json!({"tools": []})));
    client.list_tools(&defaults()).await.expect("tools");
    let mut meta = stateless_meta();
    meta["io.modelcontextprotocol/clientCapabilities"] =
        json!({"extensions": Value::Object(extensions), "roots": {}});
    assert_eq!(
        params_of(server.requests().last().expect("request")),
        json!({"_meta": meta})
    );
    client.close().await;

    let (client_transport, advertising) = create_stateless_server();
    start_server(&advertising).await;
    advertising.set_handler("server/discover", |_| {
        Ok(json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {
                "tools": {},
                "extensions": {"io.modelcontextprotocol/files": {"maxInlineBytes": 1024}},
            },
        }))
    });
    let mut options = McpClientOptions::new("test-client", "1.0.0");
    options.protocol = McpProtocolMode::Stateless;
    let discovering = McpClient::new(options);
    discovering
        .connect(Arc::new(client_transport))
        .await
        .expect("connect");
    assert_eq!(
        serde_json::to_value(
            discovering
                .server_capabilities()
                .expect("capabilities")
                .extensions
        )
        .expect("json"),
        json!({"io.modelcontextprotocol/files": {"maxInlineBytes": 1024}})
    );
    discovering.close().await;
}

#[tokio::test]
async fn answers_extension_results_with_on_extension_result_and_sends_the_same_request_again() {
    let (client, server, sent) = connect_stateless(StatelessOptions::default()).await;
    server.set_handler("tools/list", |_| {
        Ok(json!({"tools": [{
            "name": "save",
            "inputSchema": {"type": "object", "properties": {"folder": {"type": "string", "x-mcp-header": "Folder"}}},
        }]}))
    });
    client.list_tools(&defaults()).await.expect("tools");
    let upload = json!({"resultType": "upload_required", "uploads": [{"fileId": "f1"}], "requestState": "uploaded"});
    server.set_handler("tools/call", {
        let upload = upload.clone();
        move |request| {
            let params = params_of(request);
            match params.get("requestState").and_then(Value::as_str) {
                None => Ok(upload.clone()),
                Some("uploaded") => Ok(json!({
                    "resultType": "input_required",
                    "inputRequests": {"roots": {"method": "roots/list"}},
                    "requestState": "r",
                })),
                Some(_) => Ok(json!({"content": [{"type": "text", "text": "saved"}]})),
            }
        }
    });
    let args = json!({"folder": "docs", "file": {"id": "f1", "mimeType": "text/plain", "size": 3}});
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let options = McpRequestOptions {
        on_extension_result: Some({
            let seen = seen.clone();
            Arc::new(move |result, _| {
                lock(&seen).push(Value::Object(result));
                Box::pin(async {
                    Ok(McpExtensionAnswer {
                        request_state: "uploaded".into(),
                    })
                })
            })
        }),
        ..McpRequestOptions::default()
    };
    let result = client
        .call_tool("save", Some(object(args.clone())), &options)
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(&result.content).expect("json"),
        json!([{"type": "text", "text": "saved"}])
    );
    assert_eq!(*lock(&seen), vec![upload]);

    let roots = json!({"roots": [{"uri": "file:///workspace", "name": "workspace"}]});
    assert_eq!(
        tool_call_params(&server),
        vec![
            json!({"name": "save", "arguments": args, "_meta": stateless_meta()}),
            json!({"name": "save", "arguments": args, "requestState": "uploaded", "_meta": stateless_meta()}),
            json!({
                "name": "save",
                "arguments": args,
                "inputResponses": {"roots": roots},
                "requestState": "r",
                "_meta": stateless_meta(),
            }),
        ]
    );
    let ids: std::collections::HashSet<String> = server
        .requests()
        .into_iter()
        .filter(|request| request.method == "tools/call")
        .map(|request| request.id.to_value().to_string())
        .collect();
    assert_eq!(ids.len(), 3);
    let folder = Some(vec![("Mcp-Param-Folder".to_owned(), "docs".to_owned())]);
    let tail: Vec<_> = {
        let log = lock(&sent);
        log[log.len() - 3..]
            .iter()
            .map(|(_, headers)| headers.clone())
            .collect()
    };
    assert_eq!(tail, vec![folder.clone(), folder.clone(), folder]);
    client.close().await;
}

#[tokio::test]
async fn does_not_send_the_request_again_when_the_handler_throws_or_the_next_attempt_fails() {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    server.set_async_handler("tools/call", |request| {
        let params = params_of(&request);
        Box::pin(async move {
            if params.get("requestState").is_none() {
                Ok(json!({"resultType": "upload_required", "uploads": [], "requestState": "s"}))
            } else {
                futures::future::pending().await
            }
        })
    });
    let tool_calls = |server: &TestServer| {
        server
            .request_methods()
            .iter()
            .filter(|method| *method == "tools/call")
            .count()
    };
    let failing = McpRequestOptions {
        on_extension_result: Some(Arc::new(|_, _| {
            Box::pin(async { Err(McpFailure::other("upload failed")) })
        })),
        ..McpRequestOptions::default()
    };
    let error = client
        .call_tool("save", Some(Map::new()), &failing)
        .await
        .expect_err("handler fails");
    assert!(error.message().contains("upload failed"));
    assert_eq!(tool_calls(&server), 1);

    let timing = McpRequestOptions {
        timeout_ms: Some(20),
        on_extension_result: Some(Arc::new(|_, _| {
            Box::pin(async {
                Ok(McpExtensionAnswer {
                    request_state: "s".into(),
                })
            })
        })),
        ..McpRequestOptions::default()
    };
    let error = client
        .call_tool("save", Some(Map::new()), &timing)
        .await
        .expect_err("times out");
    assert!(matches!(error, McpFailure::Timeout(_)));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(tool_calls(&server), 3);
    client.close().await;
}

#[tokio::test]
async fn mirrors_x_mcp_header_arguments_into_headers_and_leaves_out_tools_with_invalid_annotations()
{
    let (client, server, sent) = connect_stateless(StatelessOptions::default()).await;
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    let _ = client.on_error({
        let errors = errors.clone();
        Arc::new(move |error| lock(&errors).push(error.message()))
    });
    server.set_handler("tools/list", |_| {
        Ok(json!({"tools": [
            {
                "name": "deploy",
                "inputSchema": {"type": "object", "properties": {"region": {"type": "string", "x-mcp-header": "Region"}}},
            },
            {
                "name": "broken",
                "inputSchema": {"type": "object", "properties": {"data": {"type": "object", "x-mcp-header": "Data"}}},
            },
        ]}))
    });
    let tools = client.list_tools(&defaults()).await.expect("tools");
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["deploy"]
    );
    assert_eq!(
        *lock(&errors),
        vec!["Excluded MCP tool \"broken\": x-mcp-header \"Data\" must be on a string, integer, or boolean property".to_owned()]
    );

    server.set_handler("tools/call", |_| Ok(json!({"content": []})));
    client
        .call_tool(
            "deploy",
            Some(object(json!({"region": "us-west1"}))),
            &defaults(),
        )
        .await
        .expect("call");
    assert_eq!(
        lock(&sent).last().cloned(),
        Some((
            "tools/call".to_owned(),
            Some(vec![("Mcp-Param-Region".to_owned(), "us-west1".to_owned())])
        ))
    );
    client.close().await;
}

#[tokio::test]
async fn keeps_tools_with_invalid_x_mcp_header_annotations_on_transports_without_headers() {
    let (client, server, sent) = connect_stateless(StatelessOptions {
        sends_headers: false,
        ..StatelessOptions::default()
    })
    .await;
    server.set_handler("tools/list", |_| {
        Ok(json!({"tools": [{
            "name": "broken",
            "inputSchema": {"type": "object", "properties": {"data": {"type": "object", "x-mcp-header": "Data"}}},
        }]}))
    });
    let tools = client.list_tools(&defaults()).await.expect("tools");
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["broken"]
    );
    server.set_handler("tools/call", |_| Ok(json!({"content": []})));
    client
        .call_tool("broken", Some(object(json!({"data": {}}))), &defaults())
        .await
        .expect("call");
    assert_eq!(
        lock(&sent).last().cloned(),
        Some(("tools/call".to_owned(), None))
    );
    client.close().await;
}

#[tokio::test]
async fn pings_with_server_discover_as_the_stateless_revision_has_no_ping() {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    client.ping(&defaults()).await.expect("ping");
    assert_eq!(
        server
            .requests()
            .last()
            .map(|request| request.method.clone())
            .as_deref(),
        Some("server/discover")
    );
    client.close().await;
}

#[tokio::test]
async fn lists_the_tools_again_and_retries_once_when_the_server_reports_mismatching_headers() {
    let (client, server, sent) = connect_stateless(StatelessOptions::default()).await;
    server.set_handler("tools/list", |_| {
        Ok(json!({"tools": [{
            "name": "deploy",
            "inputSchema": {"type": "object", "properties": {"region": {"type": "string", "x-mcp-header": "Region"}}},
        }]}))
    });
    let calls = Arc::new(AtomicUsize::new(0));
    server.set_handler("tools/call", {
        let calls = calls.clone();
        move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(rpc_error(-32020, "Header mismatch: Mcp-Param-Region"));
            }
            Ok(json!({"content": [{"type": "text", "text": "ok"}]}))
        }
    });
    let result = client
        .call_tool("deploy", Some(object(json!({"region": "eu"}))), &defaults())
        .await
        .expect("call");
    assert_eq!(
        serde_json::to_value(result).expect("json"),
        json!({"content": [{"type": "text", "text": "ok"}]})
    );
    {
        let log = lock(&sent);
        assert_eq!(
            log[log.len() - 3..].to_vec(),
            vec![
                ("tools/call".to_owned(), None),
                ("tools/list".to_owned(), None),
                (
                    "tools/call".to_owned(),
                    Some(vec![("Mcp-Param-Region".to_owned(), "eu".to_owned())])
                ),
            ]
        );
    }
    server.set_handler("tools/call", |_| Err(rpc_error(-32020, "Header mismatch")));
    let error = client
        .call_tool("deploy", Some(object(json!({"region": "eu"}))), &defaults())
        .await
        .expect_err("still mismatching");
    assert!(error.message().contains("Header mismatch"));
    client.close().await;
}

struct Listening {
    client: McpClient,
    server: TestServer,
    listens: Arc<Mutex<Vec<JsonRpcRequest>>>,
}

async fn listening(agreed: Value) -> Listening {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    let listens: Arc<Mutex<Vec<JsonRpcRequest>>> = Arc::default();
    let transport = server.transport.clone();
    server.set_async_handler("subscriptions/listen", {
        let listens = listens.clone();
        move |request| {
            lock(&listens).push(request.clone());
            let transport = transport.clone();
            let agreed = agreed.clone();
            Box::pin(async move {
                let _ = transport
                    .send(
                        JsonRpcMessage::notification(
                            "notifications/subscriptions/acknowledged",
                            Some(json!({
                                "_meta": {"io.modelcontextprotocol/subscriptionId": request.id.to_value()},
                                "notifications": agreed,
                            })),
                        ),
                        McpTransportSendOptions::default(),
                    )
                    .await;
                futures::future::pending().await
            })
        }
    });
    Listening {
        client,
        server,
        listens,
    }
}

fn filter(value: Value) -> SubscriptionFilter {
    serde_json::from_value(value).expect("filter")
}

#[tokio::test]
async fn opens_a_stream_delivers_its_notifications_and_ends_it_when_closed() {
    let Listening {
        client,
        server,
        listens,
    } = listening(json!({"toolsListChanged": true, "bogus": 1})).await;
    let changed: Arc<Mutex<Vec<Option<Value>>>> = Arc::default();
    let _ = client.on_notification("notifications/tools/list_changed", {
        let changed = changed.clone();
        Arc::new(move |params| lock(&changed).push(params))
    });
    let subscription = client
        .listen(
            &filter(json!({"toolsListChanged": true, "promptsListChanged": true})),
            &McpListenOptions::default(),
        )
        .await
        .expect("listen");
    assert_eq!(
        subscription.notifications,
        filter(json!({"toolsListChanged": true}))
    );
    let first = lock(&listens)[0].clone();
    assert_eq!(
        params_of(&first),
        json!({
            "notifications": {"toolsListChanged": true, "promptsListChanged": true},
            "_meta": stateless_meta(),
        })
    );

    let meta = json!({"io.modelcontextprotocol/subscriptionId": first.id.to_value()});
    send_from(
        &server,
        JsonRpcMessage::notification(
            "notifications/tools/list_changed",
            Some(json!({"_meta": meta})),
        ),
    )
    .await;
    assert!(wait_for(|| *lock(&changed) == vec![Some(json!({"_meta": meta}))]).await);

    subscription.close();
    subscription.closed().await.expect("closed");
    assert!(
        wait_for(|| {
            server.messages().iter().any(|message| {
                message["method"] == "notifications/cancelled"
                    && message["params"]["requestId"] == first.id.to_value()
            })
        })
        .await
    );
    client.close().await;
}

#[tokio::test]
async fn ends_when_the_server_ends_it_with_a_result_or_notifications_cancelled() {
    let Listening {
        client,
        server,
        listens,
    } = listening(json!({"toolsListChanged": true})).await;
    let options = McpListenOptions::default();
    let first = client
        .listen(&filter(json!({"toolsListChanged": true})), &options)
        .await
        .expect("listen");
    let first_id = lock(&listens)[0].id.clone();
    send_from(
        &server,
        JsonRpcMessage::success(
            match &first_id {
                pixy_mcp::protocol::jsonrpc::JsonRpcId::Number(number) => {
                    number.as_u64().unwrap_or(0)
                }
                pixy_mcp::protocol::jsonrpc::JsonRpcId::String(_) => 0,
            },
            json!({"resultType": "complete"}),
        ),
    )
    .await;
    first.closed().await.expect("closed by result");

    let second = client
        .listen(&filter(json!({"toolsListChanged": true})), &options)
        .await
        .expect("listen again");
    let second_id = lock(&listens)[1].id.clone();
    send_from(
        &server,
        JsonRpcMessage::notification(
            "notifications/cancelled",
            Some(json!({"requestId": second_id.to_value(), "reason": "shutdown"})),
        ),
    )
    .await;
    second.closed().await.expect("closed by cancellation");
    assert!(!server.messages().iter().any(|message| {
        message["method"] == "notifications/cancelled"
            && message["params"]["requestId"] == second_id.to_value()
    }));
    client.close().await;
}

#[tokio::test]
async fn fails_when_the_stream_ends_before_it_is_acknowledged_or_the_connection_closes() {
    let (client, server, _) = connect_stateless(StatelessOptions::default()).await;
    server.set_handler("subscriptions/listen", |_| {
        Ok(json!({"resultType": "complete"}))
    });
    let error = client
        .listen(
            &filter(json!({"toolsListChanged": true})),
            &McpListenOptions::default(),
        )
        .await
        .err()
        .expect("ends early");
    assert!(
        error
            .message()
            .contains("MCP subscription ended before the server acknowledged it")
    );

    let open = listening(json!({"toolsListChanged": true})).await;
    let subscription = open
        .client
        .listen(
            &filter(json!({"toolsListChanged": true})),
            &McpListenOptions::default(),
        )
        .await
        .expect("listen");
    open.server.transport.close().await;
    let error = subscription.closed().await.expect_err("connection closed");
    assert!(error.message().contains("MCP connection closed"));
    client.close().await;
}

#[tokio::test]
async fn is_only_for_servers_on_the_stateless_revision() {
    let (client, _server) = connect().await;
    let error = client
        .listen(
            &filter(json!({"toolsListChanged": true})),
            &McpListenOptions::default(),
        )
        .await
        .err()
        .expect("legacy server");
    assert!(
        error
            .message()
            .contains("subscriptions/listen needs a server on the stateless revision")
    );
    client.close().await;
}
