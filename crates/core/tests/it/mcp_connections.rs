use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::{FutureExt, future::BoxFuture};
use parking_lot::Mutex;
use pixy_core::{
    core::{mcp_servers::validate_mcp_server_config, session_environment::SessionEnvironment},
    extensions::mcp::{
        config::McpServerEntry,
        log::McpServerLog,
        oauth::McpOAuthCredentialStore,
        runtime::{
            CreatedTransport, McpServerConnection, McpServerConnectionOptions, McpTransportFactory,
            ProviderToken, ServerState, create_default_transport,
        },
    },
};
use pixy_mcp::{
    abort::Dispose,
    client::McpRequestOptions,
    protocol::{
        jsonrpc::{JsonRpcErrorObject, JsonRpcMessage, McpFailure},
        types::LATEST_PROTOCOL_VERSION,
    },
    testing::{InMemoryTransport, create_in_memory_transport_pair},
    transports::{
        streamable_http::McpHttpError,
        transport::{
            McpTransport, McpTransportCloseListener, McpTransportErrorListener,
            McpTransportMessageListener, McpTransportSendOptions,
        },
    },
};
use serde_json::{Value, json};

type SendHook = Arc<dyn Fn(&JsonRpcMessage) -> Option<McpFailure> + Send + Sync>;

struct Hooked {
    inner: InMemoryTransport,
    hook: SendHook,
}

impl McpTransport for Hooked {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        self.inner.start()
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        if let Some(error) = (self.hook)(&message) {
            return async move { Err(error) }.boxed();
        }
        self.inner.send(message, options)
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        self.inner.close()
    }

    fn on_message(&self, listener: McpTransportMessageListener) -> Dispose {
        self.inner.on_message(listener)
    }

    fn on_error(&self, listener: McpTransportErrorListener) -> Dispose {
        self.inner.on_error(listener)
    }

    fn on_close(&self, listener: McpTransportCloseListener) -> Dispose {
        self.inner.on_close(listener)
    }
}

#[derive(Clone, Default)]
struct Servers(Arc<Mutex<Vec<InMemoryTransport>>>);

impl Servers {
    fn last(&self) -> InMemoryTransport {
        self.0.lock().last().cloned().expect("a server was created")
    }
}

#[derive(Default, Clone)]
struct FakeOptions {
    expire_first_call: bool,
    methods: Option<Arc<Mutex<Vec<String>>>>,
    no_tools: bool,
    resources: bool,
    send_hook: Option<SendHook>,
}

fn reply(transport: &InMemoryTransport, message: JsonRpcMessage) {
    let transport = transport.clone();
    tokio::spawn(async move {
        let _ = transport
            .send(message, McpTransportSendOptions::default())
            .await;
    });
}

fn fake_transport(servers: &Servers, options: FakeOptions) -> Arc<dyn McpTransport> {
    let pair = create_in_memory_transport_pair();
    servers.0.lock().push(pair.server.clone());
    let server = pair.server.clone();
    let methods = options.methods.clone();
    let (no_tools, resources) = (options.no_tools, options.resources);
    let _ = pair.server.on_message(Arc::new(move |message| {
        let JsonRpcMessage::Request(request) = message else {
            return;
        };
        if let Some(methods) = &methods {
            methods.lock().push(request.method.clone());
        }
        let response = match request.method.as_str() {
            "initialize" => {
                let mut capabilities = if no_tools {
                    json!({ "prompts": {} })
                } else {
                    json!({ "tools": {} })
                };
                if resources {
                    capabilities["resources"] = json!({});
                }
                JsonRpcMessage::success(
                    request.id.clone(),
                    json!({
                        "protocolVersion": LATEST_PROTOCOL_VERSION,
                        "capabilities": capabilities,
                        "serverInfo": { "name": "fake", "version": "1.0.0" },
                    }),
                )
            }
            "tools/list" if no_tools => JsonRpcMessage::failure(
                request.id.clone(),
                JsonRpcErrorObject {
                    code: -32601,
                    message: "Method not found".into(),
                    data: None,
                },
            ),
            "tools/list" => JsonRpcMessage::success(request.id.clone(), json!({ "tools": [] })),
            "resources/read" => JsonRpcMessage::success(
                request.id.clone(),
                json!({ "contents": [{ "uri": "docs://a", "text": "ok" }] }),
            ),
            _ => JsonRpcMessage::success(
                request.id.clone(),
                json!({ "content": [{ "type": "text", "text": "ok" }] }),
            ),
        };
        reply(&server, response);
    }));
    let start = pair.server.clone();
    tokio::spawn(async move {
        let _ = start.start().await;
    });
    let mut hook = options.send_hook.clone();
    if options.expire_first_call {
        hook = Some(Arc::new(|message: &JsonRpcMessage| match message {
            JsonRpcMessage::Request(request) if request.method == "tools/call" => {
                Some(McpFailure::Http(McpHttpError::session_expired("gone")))
            }
            _ => None,
        }));
    }
    match hook {
        Some(hook) => Arc::new(Hooked {
            inner: pair.client,
            hook,
        }),
        None => Arc::new(pair.client),
    }
}

type Make = Box<dyn Fn() -> Arc<dyn McpTransport> + Send + Sync>;

fn entry(name: &str, config: Value) -> McpServerEntry {
    McpServerEntry {
        name: name.to_owned(),
        config: validate_mcp_server_config(name, &config).unwrap(),
        source: "test".to_owned(),
        scope: None,
        override_path: None,
    }
}

fn environment() -> SessionEnvironment {
    SessionEnvironment::new(tempfile::env::temp_dir(), tempfile::env::temp_dir(), |_| {
        None
    })
}

fn factory(transports: Vec<Make>, opened: Arc<AtomicUsize>) -> McpTransportFactory {
    let transports = Arc::new(transports);
    Arc::new(move |_entry, _cwd, _auth| {
        let index = opened.fetch_add(1, Ordering::SeqCst);
        let made = transports[index]();
        async move { Ok(CreatedTransport::new(made)) }.boxed()
    })
}

fn connect(
    entry: McpServerEntry,
    transports: Vec<Make>,
    log: Option<Arc<McpServerLog>>,
) -> (McpServerConnection, Arc<AtomicUsize>) {
    let opened = Arc::new(AtomicUsize::new(0));
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry,
        cwd: tempfile::env::temp_dir(),
        create_transport: factory(transports, opened.clone()),
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: None,
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log,
        environment: environment(),
        fetch: None,
    });
    (connection, opened)
}

fn fake_entry() -> McpServerEntry {
    entry("fake", json!({ "command": "unused" }))
}

fn http_entry(extra: Value) -> McpServerEntry {
    let mut config = json!({ "url": "http://unused.invalid", "headers": { "Authorization": "x" } });
    for (key, value) in extra.as_object().into_iter().flatten() {
        config[key] = value.clone();
    }
    entry("fake", config)
}

fn make(servers: &Servers, options: FakeOptions) -> Make {
    let servers = servers.clone();
    Box::new(move || fake_transport(&servers, options.clone()))
}

fn ok_result() -> Value {
    json!({ "content": [{ "type": "text", "text": "ok" }] })
}

async fn call(connection: &McpServerConnection, name: &str) -> Result<Value, McpFailure> {
    connection
        .call_tool_with(
            name.to_owned(),
            Default::default(),
            McpRequestOptions::default(),
        )
        .await
        .map(|result| serde_json::to_value(result).unwrap())
}

async fn wait_for(mut condition: impl FnMut() -> bool) -> bool {
    for _ in 0..400 {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    condition()
}

#[tokio::test]
async fn starts_a_new_session_and_retries_once_when_the_session_expired() {
    let servers = Servers::default();
    let (connection, opened) = connect(
        fake_entry(),
        vec![
            make(
                &servers,
                FakeOptions {
                    expire_first_call: true,
                    ..Default::default()
                },
            ),
            make(&servers, FakeOptions::default()),
        ],
        None,
    );
    let (first, second) = futures::join!(call(&connection, "echo"), call(&connection, "echo"));
    assert_eq!(first.unwrap(), ok_result());
    assert_eq!(second.unwrap(), ok_result());
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    connection.close().await;
}

#[cfg(unix)]
async fn reported_cwd_of_a_stdio_server(
    arg: &str,
    cwd: &str,
) -> (std::path::PathBuf, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("work")).unwrap();
    std::fs::write(
        home.path().join("server.mjs"),
        r#"import { createInterface } from "node:readline";
for await (const line of createInterface({ input: process.stdin })) {
	const message = JSON.parse(line);
	if (!("id" in message)) continue;
	const result = message.method === "initialize"
		? { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "cwd", version: "1" } }
		: message.method === "tools/list"
			? { tools: [{ name: "cwd", inputSchema: { type: "object" } }] }
			: { content: [{ type: "text", text: process.cwd() }] };
	process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }) + "\n");
}"#,
    )
    .unwrap();
    let environment = SessionEnvironment::new(tempfile::env::temp_dir(), home.path(), |_| None);
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry: entry(
            "home",
            json!({ "command": node_path(), "args": [arg], "cwd": cwd }),
        ),
        cwd: tempfile::env::temp_dir(),
        create_transport: create_default_transport(environment.clone()),
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: None,
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: None,
        environment,
        fetch: None,
    });
    let result = call(&connection, "cwd").await.unwrap();
    let reported = result["content"][0]["text"].as_str().unwrap().to_owned();
    connection.close().await;
    (std::fs::canonicalize(reported).unwrap(), home)
}

#[cfg(unix)]
#[tokio::test]
async fn expands_tilde_in_the_command_arguments_and_cwd_of_stdio_servers() {
    let (reported, home) = reported_cwd_of_a_stdio_server("~/server.mjs", "~/work").await;
    assert_eq!(
        reported,
        std::fs::canonicalize(home.path().join("work")).unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_the_home_directory_when_a_tilde_path_has_repeated_separators() {
    let (reported, home) = reported_cwd_of_a_stdio_server("~//server.mjs", "~//work").await;
    assert_eq!(
        reported,
        std::fs::canonicalize(home.path().join("work")).unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn starts_a_stdio_server_whose_cwd_goes_through_a_missing_directory() {
    let (reported, home) =
        reported_cwd_of_a_stdio_server("~/server.mjs", "~/missing/../work").await;
    assert_eq!(
        reported,
        std::fs::canonicalize(home.path().join("work")).unwrap()
    );
}

#[cfg(unix)]
fn node_path() -> String {
    let output = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[cfg(unix)]
#[tokio::test]
async fn gives_stdio_servers_only_the_session_environment_and_their_own_env() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("server.mjs"),
        r#"import { createInterface } from "node:readline";
for await (const line of createInterface({ input: process.stdin })) {
	const message = JSON.parse(line);
	if (!("id" in message)) continue;
	const result = message.method === "initialize"
		? { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "env", version: "1" } }
		: message.method === "tools/list"
			? { tools: [{ name: "env", inputSchema: { type: "object" } }] }
			: { content: [{ type: "text", text: JSON.stringify(process.env) }] };
	process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }) + "\n");
}"#,
    )
    .unwrap();
    let environment =
        SessionEnvironment::new(tempfile::env::temp_dir(), home.path(), |name| match name {
            "PATH" => Some("/session/bin".to_owned()),
            "SESSION_ONLY" => Some("hidden".to_owned()),
            _ => None,
        });
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry: entry(
            "env",
            json!({
                "command": node_path(),
                "args": [home.path().join("server.mjs")],
                "env": { "EXTRA": "1" }
            }),
        ),
        cwd: tempfile::env::temp_dir(),
        create_transport: create_default_transport(environment.clone()),
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: None,
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: None,
        environment,
        fetch: None,
    });
    let result = call(&connection, "env").await.unwrap();
    let received: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    let mut keys: Vec<&str> = received
        .keys()
        .map(String::as_str)
        .filter(|key| !key.starts_with("__"))
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["EXTRA", "PATH"]);
    assert_eq!(received["PATH"], "/session/bin");
    connection.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn gives_stdio_servers_the_whole_session_environment_snapshot() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("server.mjs"),
        r#"import { createInterface } from "node:readline";
for await (const line of createInterface({ input: process.stdin })) {
	const message = JSON.parse(line);
	if (!("id" in message)) continue;
	const result = message.method === "initialize"
		? { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "env", version: "1" } }
		: message.method === "tools/list"
			? { tools: [{ name: "env", inputSchema: { type: "object" } }] }
			: { content: [{ type: "text", text: JSON.stringify(process.env) }] };
	process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, result }) + "\n");
}"#,
    )
    .unwrap();
    let environment =
        SessionEnvironment::new(tempfile::env::temp_dir(), home.path(), |name| match name {
            "PATH" => Some("/session/bin".to_owned()),
            "SESSION_ONLY" => Some("hidden".to_owned()),
            _ => None,
        })
        .with_env_snapshot([
            ("PATH".to_owned(), "/session/bin".to_owned()),
            ("SESSION_ONLY".to_owned(), "shown".to_owned()),
        ]);
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry: entry(
            "env",
            json!({
                "command": node_path(),
                "args": [home.path().join("server.mjs")],
                "env": { "EXTRA": "1" }
            }),
        ),
        cwd: tempfile::env::temp_dir(),
        create_transport: create_default_transport(environment.clone()),
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: None,
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: None,
        environment,
        fetch: None,
    });
    let result = call(&connection, "env").await.unwrap();
    let received: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    let mut keys: Vec<&str> = received
        .keys()
        .map(String::as_str)
        .filter(|key| !key.starts_with("__"))
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["EXTRA", "PATH", "SESSION_ONLY"]);
    assert_eq!(received["SESSION_ONLY"], "shown");
    connection.close().await;
}

#[tokio::test]
async fn connects_to_servers_without_the_tools_capability_without_listing_tools() {
    let servers = Servers::default();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let (connection, _) = connect(
        fake_entry(),
        vec![make(
            &servers,
            FakeOptions {
                no_tools: true,
                methods: Some(methods.clone()),
                ..Default::default()
            },
        )],
        None,
    );
    connection.get_client().await.unwrap();
    assert_eq!(connection.state(), ServerState::Connected);
    assert!(connection.tools().is_empty());
    assert_eq!(*methods.lock(), ["initialize"]);
    connection.close().await;
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Stay,
    Exit,
    Refuse,
    Ignore,
}

type Requests = Arc<Mutex<Vec<(String, Value)>>>;

fn stateless_transport(
    servers: &Servers,
    requests: &Requests,
    kind: Kind,
    list_changed: bool,
) -> Arc<dyn McpTransport> {
    let pair = create_in_memory_transport_pair();
    servers.0.lock().push(pair.server.clone());
    let server = pair.server.clone();
    let requests = requests.clone();
    let rejected = Arc::new(Mutex::new(false));
    let _ = pair.server.on_message(Arc::new(move |message| {
        let JsonRpcMessage::Request(request) = message else {
            return;
        };
        requests
            .lock()
            .push((request.method.clone(), request.params.clone().unwrap_or(Value::Null)));
        let id = request.id.clone();
        let is_rejected = *rejected.lock();
        if is_rejected && kind == Kind::Exit {
            let server = server.clone();
            tokio::spawn(async move { server.close().await });
        } else if is_rejected && kind == Kind::Refuse {
            reply(
                &server,
                JsonRpcMessage::failure(
                    id,
                    JsonRpcErrorObject {
                        code: -32600,
                        message: "This connection serves the handshake protocol era".into(),
                        data: None,
                    },
                ),
            );
        } else if is_rejected && kind == Kind::Ignore {
        } else if request.method == "initialize" {
            reply(
                &server,
                JsonRpcMessage::failure(
                    id,
                    JsonRpcErrorObject {
                        code: -32022,
                        message: "Unsupported protocol version".into(),
                        data: Some(json!({ "supported": ["2026-07-28"] })),
                    },
                ),
            );
            *rejected.lock() = true;
        } else if request.method == "server/discover" {
            reply(
                &server,
                JsonRpcMessage::success(
                    id,
                    json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": { "listChanged": list_changed } } }),
                ),
            );
        } else if request.method == "subscriptions/listen" {
            let meta = json!({ "io.modelcontextprotocol/subscriptionId": request.id.to_value() });
            reply(
                &server,
                JsonRpcMessage::notification(
                    "notifications/subscriptions/acknowledged",
                    Some(json!({ "_meta": meta, "notifications": { "toolsListChanged": true } })),
                ),
            );
        } else if request.method == "tools/list" {
            reply(
                &server,
                JsonRpcMessage::success(id, json!({ "tools": [{ "name": "echo", "inputSchema": { "type": "object" } }] })),
            );
        } else {
            reply(
                &server,
                JsonRpcMessage::success(id, json!({ "resultType": "complete", "content": [{ "type": "text", "text": "ok" }] })),
            );
        }
    }));
    let start = pair.server.clone();
    tokio::spawn(async move {
        let _ = start.start().await;
    });
    Arc::new(pair.client)
}

fn stateless(servers: &Servers, requests: &Requests, kind: Kind, list_changed: bool) -> Make {
    let (servers, requests) = (servers.clone(), requests.clone());
    Box::new(move || stateless_transport(&servers, &requests, kind, list_changed))
}

fn methods_of(requests: &Requests) -> Vec<String> {
    requests
        .lock()
        .iter()
        .map(|(method, _)| method.clone())
        .collect()
}

#[tokio::test]
async fn connects_to_servers_that_only_speak_mcp_2026_07_28_asking_for_log_messages() {
    let servers = Servers::default();
    let requests: Requests = Arc::default();
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(McpServerLog::new(dir.path().join("unused-mcp.log")));
    let (connection, _) = connect(
        fake_entry(),
        vec![stateless(&servers, &requests, Kind::Stay, false)],
        Some(log),
    );
    let client = connection.get_client().await.unwrap();
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(
        connection
            .tools()
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["echo"]
    );
    assert_eq!(
        call(&connection, "echo").await.unwrap(),
        json!({ "resultType": "complete", "content": [{ "type": "text", "text": "ok" }] })
    );
    assert_eq!(
        methods_of(&requests),
        ["initialize", "server/discover", "tools/list", "tools/call"]
    );
    let initialize = requests.lock()[0].1.clone();
    assert_eq!(
        initialize["clientInfo"]["name"],
        pixy_identity::MCP_CLIENT_NAME
    );
    let discover = requests.lock()[1].1.clone();
    assert_eq!(
        discover["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(
        discover["_meta"]["io.modelcontextprotocol/clientInfo"]["name"],
        pixy_identity::MCP_CLIENT_NAME
    );
    assert_eq!(
        discover["_meta"]["io.modelcontextprotocol/clientCapabilities"]["roots"],
        json!({})
    );
    assert_eq!(
        discover["_meta"]["io.modelcontextprotocol/logLevel"],
        "info"
    );
    connection.close().await;

    requests.lock().clear();
    let (pinned, _) = connect(
        entry(
            "fake",
            json!({ "command": "unused", "protocol": "2026-07-28" }),
        ),
        vec![stateless(&servers, &requests, Kind::Stay, false)],
        None,
    );
    pinned.get_client().await.unwrap();
    assert_eq!(methods_of(&requests), ["server/discover", "tools/list"]);
    pinned.close().await;
}

#[tokio::test]
async fn starts_a_stdio_server_again_with_mcp_2026_07_28_when_it_is_gone_after_rejecting_initialize()
 {
    let servers = Servers::default();
    let requests: Requests = Arc::default();
    let (connection, opened) = connect(
        fake_entry(),
        vec![
            stateless(&servers, &requests, Kind::Exit, false),
            stateless(&servers, &requests, Kind::Exit, false),
        ],
        None,
    );
    let client = connection.get_client().await.unwrap();
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert_eq!(
        methods_of(&requests),
        [
            "initialize",
            "server/discover",
            "server/discover",
            "tools/list"
        ]
    );
    connection.close().await;

    let (legacy, opened) = connect(
        fake_entry(),
        vec![make(&servers, FakeOptions::default())],
        None,
    );
    legacy.get_client().await.unwrap();
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    legacy.close().await;
}

#[tokio::test]
async fn starts_a_stdio_server_again_with_mcp_2026_07_28_when_it_refuses_it_after_rejecting_initialize()
 {
    let servers = Servers::default();
    let requests: Requests = Arc::default();
    let (connection, opened) = connect(
        fake_entry(),
        vec![
            stateless(&servers, &requests, Kind::Refuse, false),
            stateless(&servers, &requests, Kind::Refuse, false),
        ],
        None,
    );
    let client = connection.get_client().await.unwrap();
    assert_eq!(client.protocol_version().as_deref(), Some("2026-07-28"));
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert_eq!(
        methods_of(&requests),
        [
            "initialize",
            "server/discover",
            "server/discover",
            "tools/list"
        ]
    );
    connection.close().await;
}

#[tokio::test]
async fn reports_the_first_failure_when_starting_the_server_again_does_not_help_and_not_after_a_timeout()
 {
    let servers = Servers::default();
    let requests: Requests = Arc::default();
    let (refusing, opened) = connect(
        fake_entry(),
        vec![
            stateless(&servers, &requests, Kind::Refuse, false),
            make(
                &servers,
                FakeOptions {
                    no_tools: true,
                    ..Default::default()
                },
            ),
        ],
        None,
    );
    let error = refusing.get_client().await.err().unwrap();
    assert_eq!(
        error.message(),
        "MCP server \"fake\" failed to connect: This connection serves the handshake protocol era"
    );
    assert_eq!(opened.load(Ordering::SeqCst), 2);

    let (ignoring, opened) = connect(
        entry("fake", json!({ "command": "unused", "timeout": 0.05 })),
        vec![stateless(&servers, &requests, Kind::Ignore, false)],
        None,
    );
    let error = ignoring.get_client().await.err().unwrap();
    assert!(
        error.message().contains("MCP request timed out after 50ms"),
        "{}",
        error.message()
    );
    assert_eq!(opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn follows_tool_changes_of_mcp_2026_07_28_servers_through_a_subscription() {
    let servers = Servers::default();
    let requests: Requests = Arc::default();
    let (connection, _) = connect(
        entry(
            "fake",
            json!({ "command": "unused", "protocol": "2026-07-28" }),
        ),
        vec![stateless(&servers, &requests, Kind::Stay, true)],
        None,
    );
    connection.get_client().await.unwrap();
    assert!(wait_for(|| methods_of(&requests).contains(&"subscriptions/listen".to_owned())).await);
    let listen = requests
        .lock()
        .iter()
        .find(|(method, _)| method == "subscriptions/listen")
        .map(|(_, params)| params.clone())
        .unwrap();
    assert_eq!(listen["notifications"]["toolsListChanged"], true);

    servers
        .last()
        .send(
            JsonRpcMessage::notification("notifications/tools/list_changed", Some(json!({}))),
            McpTransportSendOptions::default(),
        )
        .await
        .unwrap();
    assert!(
        wait_for(|| methods_of(&requests)
            .iter()
            .filter(|method| *method == "tools/list")
            .count()
            == 2)
        .await
    );
    connection.close().await;
}

#[tokio::test]
async fn marks_a_dropped_connection_and_reconnects_on_the_next_call() {
    let servers = Servers::default();
    let (connection, opened) = connect(
        fake_entry(),
        vec![
            make(&servers, FakeOptions::default()),
            make(&servers, FakeOptions::default()),
        ],
        None,
    );
    connection.get_client().await.unwrap();
    servers.last().close().await;
    assert!(wait_for(|| connection.state() == ServerState::Disconnected).await);
    assert_eq!(connection.error().as_deref(), Some("Connection closed"));
    assert_eq!(call(&connection, "echo").await.unwrap(), ok_result());
    assert_eq!(connection.state(), ServerState::Connected);
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    connection.close().await;
}

fn failing_with(status: u16, message: &'static str, servers: &Servers) -> Make {
    let servers = servers.clone();
    Box::new(move || {
        fake_transport(
            &servers,
            FakeOptions {
                send_hook: Some(Arc::new(move |_| {
                    Some(McpFailure::Http(McpHttpError::new(status, message, "")))
                })),
                ..Default::default()
            },
        )
    })
}

#[tokio::test]
async fn retries_http_connections_that_fail_with_a_transient_error() {
    let servers = Servers::default();
    let (connection, opened) = connect(
        http_entry(json!({})),
        vec![
            failing_with(503, "MCP HTTP request failed with status 503", &servers),
            make(&servers, FakeOptions::default()),
        ],
        None,
    );
    connection.get_client().await.unwrap();
    assert_eq!(connection.state(), ServerState::Connected);
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    connection.close().await;

    let (failing, opened) = connect(
        http_entry(json!({})),
        vec![failing_with(
            400,
            "MCP HTTP request failed with status 400: bad",
            &servers,
        )],
        None,
    );
    let error = failing.get_client().await.err().unwrap();
    assert!(error.message().contains("status 400: bad"));
    assert_eq!(failing.state(), ServerState::Failed);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn closes_a_connection_that_is_still_initializing_before_close_returns() {
    let pair = create_in_memory_transport_pair();
    let (initializing_tx, initializing) = tokio::sync::oneshot::channel::<()>();
    let initializing_tx = Mutex::new(Some(initializing_tx));
    let _ = pair.server.on_message(Arc::new(move |_| {
        if let Some(sender) = initializing_tx.lock().take() {
            let _ = sender.send(());
        }
    }));
    pair.server.start().await.unwrap();
    let closed = Arc::new(AtomicUsize::new(0));
    let seen = closed.clone();
    let _ = pair.client.on_close(Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    }));
    let client: Arc<dyn McpTransport> = Arc::new(pair.client.clone());
    let (connection, _) = connect(fake_entry(), vec![Box::new(move || client.clone())], None);
    let failure = Arc::new(Mutex::new(None));
    let seen = failure.clone();
    let waiting = connection.clone();
    tokio::spawn(async move {
        *seen.lock() = waiting
            .get_client()
            .await
            .err()
            .map(|error| error.message());
    });
    initializing.await.unwrap();
    connection.close().await;
    assert!(closed.load(Ordering::SeqCst) >= 1);
    assert!(wait_for(|| failure.lock().is_some()).await);
    assert!(
        failure
            .lock()
            .clone()
            .unwrap()
            .contains("failed to connect")
    );
}

#[tokio::test]
async fn stops_waiting_to_retry_a_connection_when_closed() {
    let servers = Servers::default();
    let (connection, _) = connect(
        http_entry(json!({})),
        vec![failing_with(
            503,
            "MCP HTTP request failed with status 503",
            &servers,
        )],
        None,
    );
    let failure = Arc::new(Mutex::new(None));
    let seen = failure.clone();
    let waiting = connection.clone();
    tokio::spawn(async move {
        *seen.lock() = waiting
            .get_client()
            .await
            .err()
            .map(|error| error.message());
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    connection.close().await;
    assert!(wait_for(|| failure.lock().is_some()).await);
    assert!(failure.lock().clone().unwrap().contains("status 503"));
}

#[tokio::test]
async fn retries_resource_reads_but_not_tool_calls_after_a_transient_http_error() {
    use pixy_core::extensions::mcp::resources::McpResourceServer;

    let servers = Servers::default();
    let failed: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = failed.clone();
    let hook: SendHook = Arc::new(move |message| {
        let JsonRpcMessage::Request(request) = message else {
            return None;
        };
        let method = request.method.clone();
        if (method == "resources/read" || method == "tools/call") && !seen.lock().contains(&method)
        {
            seen.lock().push(method);
            return Some(McpFailure::Http(McpHttpError::new(
                502,
                "MCP HTTP request failed with status 502",
                "",
            )));
        }
        None
    });
    let (connection, _) = connect(
        fake_entry(),
        vec![make(
            &servers,
            FakeOptions {
                send_hook: Some(hook),
                ..Default::default()
            },
        )],
        None,
    );
    let read = connection
        .read_resource("docs://a".to_owned(), McpRequestOptions::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&read).unwrap(),
        json!({ "contents": [{ "uri": "docs://a", "text": "ok" }] })
    );
    let error = call(&connection, "echo").await.err().unwrap();
    assert!(error.message().contains("status 502"));
    connection.close().await;
}

#[tokio::test]
async fn asks_oauth_servers_that_keep_rejecting_requests_for_a_new_sign_in() {
    let servers = Servers::default();
    let hook: SendHook =
        Arc::new(|_| Some(McpFailure::Http(McpHttpError::auth_required(None, ""))));
    let (connection, _) = connect(
        entry("fake", json!({ "url": "http://unused.invalid" })),
        vec![make(
            &servers,
            FakeOptions {
                send_hook: Some(hook),
                ..Default::default()
            },
        )],
        None,
    );
    let error = connection.get_client().await.err().unwrap();
    assert_eq!(
        error.message(),
        "MCP server \"fake\" requires sign-in. Run /mcp to sign in."
    );
    assert_eq!(connection.state(), ServerState::NeedsAuth);
    connection.close().await;
}

#[tokio::test]
async fn sends_the_provider_token_and_asks_for_the_provider_login_when_the_server_rejects_it() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let authorizations: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen = authorizations.clone();
    let accept = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                }
                let text = String::from_utf8_lossy(&buffer).into_owned();
                let authorization = text.lines().find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("authorization: ")
                        .map(|_| line[15..].to_owned())
                });
                seen.lock().push(authorization);
                let _ = stream
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    let provider_token: ProviderToken = Arc::new(|provider| {
        async move { (provider == "radius").then(|| "tok".to_owned()) }.boxed()
    });
    let environment = environment();
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry: entry(
            "radius",
            json!({ "url": format!("http://127.0.0.1:{port}/mcp"), "auth": { "provider": "radius" } }),
        ),
        cwd: tempfile::env::temp_dir(),
        create_transport: create_default_transport(environment.clone()),
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: Some(provider_token),
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: None,
        environment,
        fetch: None,
    });
    assert_eq!(connection.oauth_url(), None);
    let error = connection.get_client().await.err().unwrap();
    assert_eq!(
        error.message(),
        "MCP server \"radius\" requires sign-in. Run /login radius to sign in."
    );
    assert_eq!(connection.state(), ServerState::NeedsAuth);
    assert_eq!(*authorizations.lock(), [Some("Bearer tok".to_owned())]);
    connection.close().await;
    accept.abort();
}

#[tokio::test]
async fn appends_server_log_messages_to_the_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let path: PathBuf = dir.path().join("mcp.log");
    let servers = Servers::default();
    let (connection, _) = connect(
        fake_entry(),
        vec![make(&servers, FakeOptions::default())],
        Some(Arc::new(McpServerLog::new(path.clone()))),
    );
    connection.get_client().await.unwrap();
    let server = servers.last();
    server
        .send(
            JsonRpcMessage::notification(
                "notifications/message",
                Some(json!({ "level": "warning", "logger": "db", "data": "slow\nquery" })),
            ),
            McpTransportSendOptions::default(),
        )
        .await
        .unwrap();
    server
        .send(
            JsonRpcMessage::notification(
                "notifications/message",
                Some(json!({ "level": "error", "data": { "code": 7 } })),
            ),
            McpTransportSendOptions::default(),
        )
        .await
        .unwrap();
    assert!(
        wait_for(|| std::fs::read_to_string(&path).is_ok_and(|text| text.lines().count() >= 3))
            .await
    );
    let text = std::fs::read_to_string(&path).unwrap();
    let stripped: Vec<&str> = text
        .lines()
        .map(|line| {
            if line.starts_with(' ') {
                line
            } else {
                line.split_once(' ').map_or(line, |(_, rest)| rest)
            }
        })
        .collect();
    assert_eq!(
        stripped.join("\n"),
        "[fake] warning db: slow\n    query\n[fake] error {\"code\":7}"
    );
    connection.close().await;
}

#[tokio::test]
async fn resolves_the_oauth_client_secret_lazily() {
    let servers = Servers::default();
    let (connection, _) = connect(
        entry(
            "fake",
            json!({ "url": "http://unused.invalid", "oauth": { "clientSecret": "!exit 1" } }),
        ),
        vec![make(&servers, FakeOptions::default())],
        None,
    );
    assert_eq!(call(&connection, "echo").await.unwrap(), ok_result());
    let error = connection.oauth_settings().err().unwrap();
    assert!(
        error.message().contains("oauth.clientSecret"),
        "{}",
        error.message()
    );
    connection.close().await;
}

#[tokio::test]
async fn connects_to_servers_with_resources_without_listing_them() {
    let servers = Servers::default();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let (connection, _) = connect(
        fake_entry(),
        vec![make(
            &servers,
            FakeOptions {
                resources: true,
                methods: Some(methods.clone()),
                ..Default::default()
            },
        )],
        None,
    );
    connection.get_client().await.unwrap();
    assert_eq!(connection.state(), ServerState::Connected);
    assert!(connection.has_resources());
    assert_eq!(*methods.lock(), ["initialize", "tools/list"]);
    connection.close().await;
}

#[tokio::test]
async fn sends_nothing_to_a_server_whose_connection_was_closed_while_its_transport_was_created() {
    let servers = Servers::default();
    let methods = Arc::new(Mutex::new(Vec::new()));
    let (entered, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release, release_rx) = tokio::sync::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some((entered, release_rx))));
    let transport = make(
        &servers,
        FakeOptions {
            methods: Some(methods.clone()),
            ..Default::default()
        },
    );
    let create: McpTransportFactory = Arc::new(move |_entry, _cwd, _auth| {
        let gate = gate.lock().take();
        let transport = transport();
        async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            Ok(CreatedTransport::new(transport))
        }
        .boxed()
    });
    let connection = McpServerConnection::new(McpServerConnectionOptions {
        entry: fake_entry(),
        cwd: tempfile::env::temp_dir(),
        create_transport: create,
        credentials: Arc::new(McpOAuthCredentialStore::in_memory()),
        provider_token: None,
        on_tools: Arc::new(|_| {}),
        on_change: None,
        log: None,
        environment: environment(),
        fetch: None,
    });
    let opening = {
        let connection = connection.clone();
        tokio::spawn(async move { connection.get_client().await })
    };
    entered_rx.await.unwrap();
    let closing = {
        let connection = connection.clone();
        tokio::spawn(async move { connection.close().await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = release.send(());
    assert!(opening.await.unwrap().is_err());
    closing.await.unwrap();
    assert!(methods.lock().is_empty());
    assert_eq!(connection.state(), ServerState::Closed);
}

#[tokio::test]
async fn aborts_the_mcp_signal_at_once_when_the_tool_call_was_already_cancelled() {
    let token = tokio_util::sync::CancellationToken::new();
    token.cancel();
    let abort = pixy_core::extensions::mcp::tools::McpAbort::new(Some(token));
    assert!(abort.signal().is_aborted());
}
