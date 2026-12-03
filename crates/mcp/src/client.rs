use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::sync::{oneshot, watch};

use crate::abort::{AbortController, AbortSignal, Dispose};
use crate::protocol::content::CallToolResult;
use crate::protocol::http_headers::{
    ToolHeaderBinding, ToolHeaderBindings, tool_header_bindings, tool_param_headers,
};
use crate::protocol::jsonrpc::{
    JSON_RPC_ERROR_CODES, JsonRpcErrorObject, JsonRpcId, JsonRpcMessage, JsonRpcRequest,
    JsonRpcResponse, McpError, McpFailure, McpInitializeRejectedError, normalize_own_request_id,
};
use crate::protocol::stateless::{
    HEADER_MISMATCH_ERROR_CODE, STATELESS_ERROR_CODES, StatelessRequestMeta, StatelessResult,
    input_request_of, read_stateless_result, read_subscription_filter, subscription_id_of,
    validate_discover_result, with_stateless_meta,
};
use crate::protocol::types::{
    ClientCapabilities, Implementation, InitializeResult, LATEST_PROTOCOL_VERSION, ListChanged,
    ListResourceTemplatesResult, ListResourcesResult, LoggingLevel, McpProtocolMode,
    ProgressNotification, ReadResourceResult, Resource, ResourceTemplate, Root,
    STATELESS_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, ServerCapabilities,
    SubscriptionFilter, Tool,
};
use crate::transports::streamable_http::json_rpc_error_in;
use crate::transports::transport::{McpTransport, McpTransportSendOptions};

const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
const MAX_LIST_PAGES: usize = 1_000;
const DISCOVER_AFTER_INITIALIZE_TIMEOUT_MS: u64 = 10_000;
const MAX_INPUT_ROUNDS: usize = 16;
const INPUT_METHODS: [&str; 3] = ["tools/call", "resources/read", "prompts/get"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientState {
    Idle,
    Connecting,
    Connected,
    Closed,
}

impl ClientState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Closed => "closed",
        }
    }
}

pub type NotificationListener = Arc<dyn Fn(Option<Value>) + Send + Sync>;
pub type ErrorListener = Arc<dyn Fn(McpFailure) + Send + Sync>;
pub type CloseListener = Arc<dyn Fn() + Send + Sync>;
pub type ProgressCallback = Arc<dyn Fn(ProgressNotification) + Send + Sync>;

/// What a request handler is told about the request it answers.
#[derive(Clone)]
pub struct RequestContext {
    pub signal: AbortSignal,
}

pub type RequestHandler = Arc<
    dyn Fn(Option<Value>, RequestContext) -> BoxFuture<'static, Result<Value, McpFailure>>
        + Send
        + Sync,
>;

pub type RootsProvider = Arc<dyn Fn() -> BoxFuture<'static, Vec<Root>> + Send + Sync>;

#[derive(Clone)]
pub enum McpRoots {
    Static(Vec<Root>),
    Dynamic(RootsProvider),
}

#[derive(Clone)]
pub struct McpClientOptions {
    pub name: String,
    pub version: String,
    pub title: Option<String>,
    pub capabilities: Option<ClientCapabilities>,
    /// Version the `initialize` handshake asks for. Default: {@link LATEST_PROTOCOL_VERSION}.
    pub protocol_version: Option<String>,
    /// How the protocol is picked (see {@link McpProtocolMode}). Default: `Auto`.
    pub protocol: McpProtocolMode,
    /// Servers on the stateless revision send log messages (`notifications/message`) only for requests
    /// that name a level, so every such request names this one. Without it, they send none.
    pub log_level: Option<LoggingLevel>,
    pub request_timeout_ms: Option<u64>,
    /// Timeout of the request that opens the connection (`initialize` or `server/discover`). Default: `request_timeout_ms`.
    pub connect_timeout_ms: Option<u64>,
    pub roots: Option<McpRoots>,
}

impl McpClientOptions {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            title: None,
            capabilities: None,
            protocol_version: None,
            protocol: McpProtocolMode::Auto,
            log_level: None,
            request_timeout_ms: None,
            connect_timeout_ms: None,
            roots: None,
        }
    }
}

/// What an extension result handler answers with: the `requestState` to send the request again with.
#[derive(Clone, Debug)]
pub struct McpExtensionAnswer {
    pub request_state: String,
}

/// Answers a result whose `resultType` an MCP extension defines (`upload_required`, say) and returns the
/// `requestState` to send the request again with. Failing fails the request without sending it again.
pub type McpExtensionResultHandler = Arc<
    dyn Fn(
            Map<String, Value>,
            RequestContext,
        ) -> BoxFuture<'static, Result<McpExtensionAnswer, McpFailure>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct McpRequestOptions {
    pub signal: Option<AbortSignal>,
    pub timeout_ms: Option<u64>,
    pub on_progress: Option<ProgressCallback>,
    pub on_extension_result: Option<McpExtensionResultHandler>,
}

#[derive(Clone, Default)]
pub struct McpListenOptions {
    pub signal: Option<AbortSignal>,
}

/// An open `subscriptions/listen` stream of a server on the stateless revision.
#[derive(Clone)]
pub struct McpSubscription {
    /// The notification types the server agreed to send.
    pub notifications: SubscriptionFilter,
    closed: watch::Receiver<Option<Result<(), McpFailure>>>,
    controller: AbortController,
}

impl McpSubscription {
    /// Settles when the subscription ends: resolves when the server ended it or `close()` was called,
    /// fails when the connection or the stream failed.
    pub async fn closed(&self) -> Result<(), McpFailure> {
        let mut closed = self.closed.clone();
        match closed.wait_for(Option::is_some).await {
            Ok(value) => (*value).clone().unwrap_or(Ok(())),
            Err(_) => Err(McpFailure::closed()),
        }
    }

    pub fn close(&self) {
        self.controller.abort();
    }
}

struct PendingRequest {
    tx: Option<oneshot::Sender<Result<Value, McpFailure>>>,
    timeout_ms: Option<u64>,
    timer: Option<tokio::task::AbortHandle>,
    abort_dispose: Option<Dispose>,
    send_controller: AbortController,
    cancellable: bool,
    on_progress: Option<ProgressCallback>,
    progress_token: Option<JsonRpcId>,
}

type IdCallback = Box<dyn FnOnce(&JsonRpcId) + Send>;
type ResponseReceiver = oneshot::Receiver<Result<Value, McpFailure>>;

struct SubscriptionEntry {
    acknowledge: Arc<Mutex<Option<oneshot::Sender<SubscriptionFilter>>>>,
    ended_by_server: Arc<AtomicBool>,
}

#[derive(Default)]
struct RequestSettings {
    signal: Option<AbortSignal>,
    timeout_ms: Option<Option<u64>>,
    on_progress: Option<ProgressCallback>,
}

impl From<&McpRequestOptions> for RequestSettings {
    fn from(options: &McpRequestOptions) -> Self {
        Self {
            signal: options.signal.clone(),
            timeout_ms: options.timeout_ms.map(Some),
            on_progress: options.on_progress.clone(),
        }
    }
}

#[derive(Default)]
struct SendExtras {
    headers: Option<indexmap::IndexMap<String, String>>,
    on_id: Option<IdCallback>,
}

struct Core {
    state: ClientState,
    transport: Option<Arc<dyn McpTransport>>,
    next_request_id: u64,
    server_info: Option<Implementation>,
    server_capabilities: Option<ServerCapabilities>,
    instructions: Option<String>,
    protocol_version: Option<String>,
    stateless: bool,
    tool_headers: HashMap<String, Vec<ToolHeaderBinding>>,
    subscriptions: HashMap<JsonRpcId, SubscriptionEntry>,
    pending: HashMap<JsonRpcId, PendingRequest>,
    progress_requests: HashMap<JsonRpcId, JsonRpcId>,
    incoming: HashMap<JsonRpcId, AbortController>,
    request_handlers: HashMap<String, RequestHandler>,
    notification_listeners: HashMap<String, Vec<(u64, NotificationListener)>>,
    error_listeners: Vec<(u64, ErrorListener)>,
    close_listeners: Vec<(u64, CloseListener)>,
    disposers: Vec<Dispose>,
    next_listener_id: u64,
}

struct Inner {
    options: McpClientOptions,
    meta: StatelessRequestMeta,
    core: Mutex<Core>,
}

fn lock(core: &Mutex<Core>) -> MutexGuard<'_, Core> {
    core.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn invalid(message: impl Into<String>) -> McpFailure {
    McpFailure::rpc(JSON_RPC_ERROR_CODES.invalid_request, message)
}

fn validate_initialize_result(value: Value) -> Result<InitializeResult, McpFailure> {
    let fail = || invalid("Invalid MCP initialize result");
    let Value::Object(object) = &value else {
        return Err(fail());
    };
    let info_ok = object
        .get("serverInfo")
        .and_then(Value::as_object)
        .is_some_and(|info| {
            info.get("name").is_some_and(Value::is_string)
                && info.get("version").is_some_and(Value::is_string)
        });
    if !object.get("protocolVersion").is_some_and(Value::is_string)
        || !object.get("capabilities").is_some_and(Value::is_object)
        || !info_ok
        || !object.get("instructions").is_none_or(Value::is_string)
    {
        return Err(fail());
    }
    serde_json::from_value(value).map_err(|_| fail())
}

struct ListPage {
    items: Vec<Map<String, Value>>,
    next_cursor: Option<String>,
}

fn validate_list_page(
    method: &str,
    key: &str,
    value: &Value,
    is_item: fn(&Map<String, Value>) -> bool,
) -> Result<ListPage, McpFailure> {
    let Some(items) = value.get(key).and_then(Value::as_array) else {
        return Err(invalid(format!("Invalid MCP {method} result")));
    };
    let mut checked = Vec::with_capacity(items.len());
    for item in items {
        match item.as_object() {
            Some(item) if is_item(item) => checked.push(item.clone()),
            _ => return Err(invalid(format!("Invalid entry in MCP {method} result"))),
        }
    }
    let next_cursor = match value.get("nextCursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(cursor)) if cursor.is_empty() => None,
        Some(Value::String(cursor)) => Some(cursor.clone()),
        Some(_) => return Err(invalid(format!("Invalid MCP {method} cursor"))),
    };
    Ok(ListPage {
        items: checked,
        next_cursor,
    })
}

fn is_tool(tool: &Map<String, Value>) -> bool {
    tool.get("name").is_some_and(Value::is_string)
        && tool.get("inputSchema").is_some_and(Value::is_object)
}

fn is_resource(resource: &Map<String, Value>) -> bool {
    resource.get("uri").is_some_and(Value::is_string)
        && resource.get("name").is_none_or(Value::is_string)
}

fn is_resource_template(template: &Map<String, Value>) -> bool {
    template.get("uriTemplate").is_some_and(Value::is_string)
        && template.get("name").is_none_or(Value::is_string)
}

fn to_resource(mut item: Map<String, Value>) -> Result<Resource, McpFailure> {
    if !item.contains_key("name") {
        let uri = item.get("uri").cloned().unwrap_or(Value::Null);
        item.insert("name".into(), uri);
    }
    serde_json::from_value(Value::Object(item))
        .map_err(|_| invalid("Invalid entry in MCP resources/list result"))
}

fn to_resource_template(mut item: Map<String, Value>) -> Result<ResourceTemplate, McpFailure> {
    if !item.contains_key("name") {
        let template = item.get("uriTemplate").cloned().unwrap_or(Value::Null);
        item.insert("name".into(), template);
    }
    serde_json::from_value(Value::Object(item))
        .map_err(|_| invalid("Invalid entry in MCP resources/templates/list result"))
}

fn validate_read_resource_result(value: Value) -> Result<ReadResourceResult, McpFailure> {
    let Some(contents) = value.get("contents").and_then(Value::as_array) else {
        return Err(invalid("Invalid MCP resources/read result"));
    };
    for entry in contents {
        let ok = entry.as_object().is_some_and(|entry| {
            entry.get("uri").is_some_and(Value::is_string)
                && (entry.get("text").is_some_and(Value::is_string)
                    || entry.get("blob").is_some_and(Value::is_string))
        });
        if !ok {
            return Err(invalid("Invalid contents in MCP resources/read result"));
        }
    }
    serde_json::from_value(value).map_err(|_| invalid("Invalid MCP resources/read result"))
}

/// `content` is required by the spec, but servers that only return `structuredContent` omit it.
/// `structuredContent` may be any JSON value, as MCP 2026-07-28 allows.
fn validate_call_tool_result(value: Value) -> Result<CallToolResult, McpFailure> {
    let fail = || invalid("Invalid MCP tools/call result");
    let Value::Object(object) = &value else {
        return Err(fail());
    };
    if object
        .get("content")
        .is_some_and(|content| !content.is_array())
    {
        return Err(fail());
    }
    serde_json::from_value(value).map_err(|_| fail())
}

enum InitializeFailure {
    Stateless(McpFailure),
    Failed(McpFailure),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Rejection {
    Stateless,
    Unknown,
}

fn initialize_rejection(error: &McpFailure) -> Option<Rejection> {
    let code: Option<i64> = match error {
        McpFailure::Rpc(error) => Some(error.code),
        McpFailure::Http(error) if error.status == 400 => {
            json_rpc_error_in(&error.body).map(|error| error.code)
        }
        _ => return None,
    };
    Some(match code {
        Some(code) if STATELESS_ERROR_CODES.contains(&code) => Rejection::Stateless,
        _ => Rejection::Unknown,
    })
}

fn is_connection_lost(error: &McpFailure) -> bool {
    matches!(
        error,
        McpFailure::ConnectionClosed(_)
            | McpFailure::Io {
                broken_pipe: true,
                ..
            }
    )
}

fn object_of(value: Value) -> Option<Map<String, Value>> {
    match value {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

#[derive(Clone)]
pub struct McpClient {
    inner: Arc<Inner>,
}

impl McpClient {
    pub fn new(options: McpClientOptions) -> Self {
        let mut capabilities = options.capabilities.clone().unwrap_or_default();
        if options.roots.is_some() && capabilities.roots.is_none() {
            capabilities.roots = Some(ListChanged::default());
        }
        let meta = StatelessRequestMeta {
            client_info: Implementation {
                name: options.name.clone(),
                version: options.version.clone(),
                title: options.title.clone(),
            },
            client_capabilities: capabilities,
            log_level: options.log_level,
        };
        let mut request_handlers: HashMap<String, RequestHandler> = HashMap::new();
        request_handlers.insert(
            "ping".into(),
            Arc::new(|_, _| Box::pin(async { Ok(json!({})) })),
        );
        if let Some(roots) = options.roots.clone() {
            request_handlers.insert(
                "roots/list".into(),
                Arc::new(move |_, _| {
                    let roots = roots.clone();
                    Box::pin(async move {
                        let list = match roots {
                            McpRoots::Static(list) => list,
                            McpRoots::Dynamic(provider) => provider().await,
                        };
                        Ok(json!({ "roots": list }))
                    })
                }),
            );
        }
        Self {
            inner: Arc::new(Inner {
                options,
                meta,
                core: Mutex::new(Core {
                    state: ClientState::Idle,
                    transport: None,
                    next_request_id: 1,
                    server_info: None,
                    server_capabilities: None,
                    instructions: None,
                    protocol_version: None,
                    stateless: false,
                    tool_headers: HashMap::new(),
                    subscriptions: HashMap::new(),
                    pending: HashMap::new(),
                    progress_requests: HashMap::new(),
                    incoming: HashMap::new(),
                    request_handlers,
                    notification_listeners: HashMap::new(),
                    error_listeners: Vec::new(),
                    close_listeners: Vec::new(),
                    disposers: Vec::new(),
                    next_listener_id: 0,
                }),
            }),
        }
    }

    pub fn options(&self) -> &McpClientOptions {
        &self.inner.options
    }

    pub fn connection_state(&self) -> ClientState {
        lock(&self.inner.core).state
    }

    pub fn server_info(&self) -> Option<Implementation> {
        lock(&self.inner.core).server_info.clone()
    }

    pub fn server_capabilities(&self) -> Option<ServerCapabilities> {
        lock(&self.inner.core).server_capabilities.clone()
    }

    pub fn instructions(&self) -> Option<String> {
        lock(&self.inner.core).instructions.clone()
    }

    pub fn protocol_version(&self) -> Option<String> {
        lock(&self.inner.core).protocol_version.clone()
    }

    /// Connect over `transport`. Resolves to what the server reported about itself; for servers on the
    /// stateless revision, a result in the shape of `initialize` built from `server/discover`.
    pub async fn connect(
        &self,
        transport: Arc<dyn McpTransport>,
    ) -> Result<InitializeResult, McpFailure> {
        let inner = &self.inner;
        {
            let mut core = lock(&inner.core);
            if core.state != ClientState::Idle {
                return Err(McpFailure::other(format!(
                    "Cannot connect MCP client in {} state",
                    core.state.as_str()
                )));
            }
            core.state = ClientState::Connecting;
            core.transport = Some(transport.clone());
        }
        let weak: Weak<Inner> = Arc::downgrade(inner);
        let disposers = vec![
            transport.on_message({
                let weak = weak.clone();
                Arc::new(move |message| {
                    if let Some(inner) = weak.upgrade() {
                        inner.handle_message(message);
                    }
                })
            }),
            transport.on_error({
                let weak = weak.clone();
                Arc::new(move |error| {
                    if let Some(inner) = weak.upgrade() {
                        inner.emit_error(error);
                    }
                })
            }),
            transport.on_close({
                let weak = weak.clone();
                Arc::new(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.mark_closed(McpFailure::closed());
                    }
                })
            }),
        ];
        lock(&inner.core).disposers = disposers;

        let outcome = async {
            transport.start().await?;
            if inner.options.protocol == McpProtocolMode::Stateless {
                inner.discover(&transport, inner.connect_timeout_ms()).await
            } else {
                inner.initialize_or_discover(&transport).await
            }
        }
        .await;
        match outcome {
            Ok(result) => {
                lock(&inner.core).state = ClientState::Connected;
                Ok(result)
            }
            Err(error) => {
                self.close().await;
                Err(error)
            }
        }
    }

    pub async fn request(
        &self,
        method: &str,
        params: Option<Map<String, Value>>,
        options: &McpRequestOptions,
    ) -> Result<Value, McpFailure> {
        self.inner
            .request_connected(method, params, options, None)
            .await
    }

    pub async fn notify(
        &self,
        method: &str,
        params: Option<Map<String, Value>>,
    ) -> Result<(), McpFailure> {
        self.inner.notify_internal(method, params, false).await
    }

    /// Answer requests of `method` from the server: requests a legacy server sends, and the input requests
    /// of the same method that results of the stateless revision ask for (`roots/list`, say).
    pub fn set_request_handler(&self, method: &str, handler: RequestHandler) -> Dispose {
        lock(&self.inner.core)
            .request_handlers
            .insert(method.to_owned(), handler.clone());
        let weak = Arc::downgrade(&self.inner);
        let method = method.to_owned();
        Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                let mut core = lock(&inner.core);
                if core
                    .request_handlers
                    .get(&method)
                    .is_some_and(|current| Arc::ptr_eq(current, &handler))
                {
                    core.request_handlers.remove(&method);
                }
            }
        })
    }

    pub fn on_notification(&self, method: &str, listener: NotificationListener) -> Dispose {
        let id = {
            let mut core = lock(&self.inner.core);
            let id = core.next_listener_id;
            core.next_listener_id += 1;
            core.notification_listeners
                .entry(method.to_owned())
                .or_default()
                .push((id, listener));
            id
        };
        let weak = Arc::downgrade(&self.inner);
        let method = method.to_owned();
        Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                let mut core = lock(&inner.core);
                if let Some(listeners) = core.notification_listeners.get_mut(&method) {
                    listeners.retain(|(entry, _)| *entry != id);
                    if listeners.is_empty() {
                        core.notification_listeners.remove(&method);
                    }
                }
            }
        })
    }

    pub fn on_error(&self, listener: ErrorListener) -> Dispose {
        let id = {
            let mut core = lock(&self.inner.core);
            let id = core.next_listener_id;
            core.next_listener_id += 1;
            core.error_listeners.push((id, listener));
            id
        };
        let weak = Arc::downgrade(&self.inner);
        Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                lock(&inner.core)
                    .error_listeners
                    .retain(|(entry, _)| *entry != id);
            }
        })
    }

    /// Called once when the connection closes, whether the transport dropped or `close()` was called.
    pub fn on_close(&self, listener: CloseListener) -> Dispose {
        let id = {
            let mut core = lock(&self.inner.core);
            let id = core.next_listener_id;
            core.next_listener_id += 1;
            core.close_listeners.push((id, listener));
            id
        };
        let weak = Arc::downgrade(&self.inner);
        Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                lock(&inner.core)
                    .close_listeners
                    .retain(|(entry, _)| *entry != id);
            }
        })
    }

    /// Check that the server answers: `ping`, or `server/discover` on the stateless revision, which has no `ping`.
    pub async fn ping(&self, options: &McpRequestOptions) -> Result<(), McpFailure> {
        let stateless = lock(&self.inner.core).stateless;
        self.request(
            if stateless { "server/discover" } else { "ping" },
            None,
            options,
        )
        .await
        .map(|_| ())
    }

    /// Every tool, following `nextCursor` through all pages. On the stateless revision over HTTP, tools
    /// whose `x-mcp-header` annotations are invalid are left out and reported through `on_error`.
    pub async fn list_tools(&self, options: &McpRequestOptions) -> Result<Vec<Tool>, McpFailure> {
        let items = self
            .inner
            .list_all("tools/list", "tools", is_tool, options)
            .await?;
        let mut tools = Vec::with_capacity(items.len());
        for item in items {
            tools.push(
                serde_json::from_value::<Tool>(Value::Object(item))
                    .map_err(|_| invalid("Invalid entry in MCP tools/list result"))?,
            );
        }
        let (stateless, sends_headers) = {
            let core = lock(&self.inner.core);
            (
                core.stateless,
                core.transport
                    .as_ref()
                    .is_some_and(|transport| transport.sends_headers()),
            )
        };
        if !stateless || !sends_headers {
            return Ok(tools);
        }
        let mut kept = Vec::new();
        let mut headers = HashMap::new();
        for tool in tools {
            match tool_header_bindings(&tool.input_schema) {
                ToolHeaderBindings::Invalid { reason } => {
                    self.inner.emit_error(McpFailure::other(format!(
                        "Excluded MCP tool \"{}\": {reason}",
                        tool.name
                    )));
                }
                ToolHeaderBindings::Valid { bindings } => {
                    if !bindings.is_empty() {
                        headers.insert(tool.name.clone(), bindings);
                    }
                    kept.push(tool);
                }
            }
        }
        lock(&self.inner.core).tool_headers = headers;
        Ok(kept)
    }

    /// Every resource, following `nextCursor` through all pages.
    pub async fn list_resources(
        &self,
        options: &McpRequestOptions,
    ) -> Result<Vec<Resource>, McpFailure> {
        self.inner
            .list_all("resources/list", "resources", is_resource, options)
            .await?
            .into_iter()
            .map(to_resource)
            .collect()
    }

    /// One page of resources, starting at `cursor`.
    pub async fn list_resources_page(
        &self,
        cursor: Option<&str>,
        options: &McpRequestOptions,
    ) -> Result<ListResourcesResult, McpFailure> {
        let page = self
            .inner
            .list_page("resources/list", "resources", is_resource, cursor, options)
            .await?;
        Ok(ListResourcesResult {
            resources: page
                .items
                .into_iter()
                .map(to_resource)
                .collect::<Result<_, _>>()?,
            next_cursor: page.next_cursor,
            meta: None,
        })
    }

    /// Every resource template, following `nextCursor` through all pages.
    pub async fn list_resource_templates(
        &self,
        options: &McpRequestOptions,
    ) -> Result<Vec<ResourceTemplate>, McpFailure> {
        self.inner
            .list_all(
                "resources/templates/list",
                "resourceTemplates",
                is_resource_template,
                options,
            )
            .await?
            .into_iter()
            .map(to_resource_template)
            .collect()
    }

    /// One page of resource templates, starting at `cursor`.
    pub async fn list_resource_templates_page(
        &self,
        cursor: Option<&str>,
        options: &McpRequestOptions,
    ) -> Result<ListResourceTemplatesResult, McpFailure> {
        let page = self
            .inner
            .list_page(
                "resources/templates/list",
                "resourceTemplates",
                is_resource_template,
                cursor,
                options,
            )
            .await?;
        Ok(ListResourceTemplatesResult {
            resource_templates: page
                .items
                .into_iter()
                .map(to_resource_template)
                .collect::<Result<_, _>>()?,
            next_cursor: page.next_cursor,
            meta: None,
        })
    }

    pub async fn read_resource(
        &self,
        uri: &str,
        options: &McpRequestOptions,
    ) -> Result<ReadResourceResult, McpFailure> {
        let mut params = Map::new();
        params.insert("uri".into(), Value::from(uri));
        validate_read_resource_result(
            self.request("resources/read", Some(params), options)
                .await?,
        )
    }

    /// Call a tool. On the stateless revision, arguments the tool marks with `x-mcp-header` go into
    /// `Mcp-Param-*` headers too; when the server reports that they do not match, the tools are listed
    /// again for their current annotations and the call is sent once more.
    pub async fn call_tool(
        &self,
        name: &str,
        args: Option<Map<String, Value>>,
        options: &McpRequestOptions,
    ) -> Result<CallToolResult, McpFailure> {
        let mut params = Map::new();
        params.insert("name".into(), Value::from(name));
        if let Some(args) = &args {
            params.insert("arguments".into(), Value::Object(args.clone()));
        }
        let call = || async {
            let headers = lock(&self.inner.core)
                .tool_headers
                .get(name)
                .map(|bindings| tool_param_headers(bindings, args.as_ref()));
            validate_call_tool_result(
                self.inner
                    .request_connected("tools/call", Some(params.clone()), options, headers)
                    .await?,
            )
        };
        match call().await {
            Err(McpFailure::Rpc(error))
                if error.code == HEADER_MISMATCH_ERROR_CODE && lock(&self.inner.core).stateless =>
            {
                let relist = McpRequestOptions {
                    signal: options.signal.clone(),
                    ..McpRequestOptions::default()
                };
                self.list_tools(&relist).await?;
                call().await
            }
            outcome => outcome,
        }
    }

    /// Open a `subscriptions/listen` stream of a server on the stateless revision, which delivers the
    /// notifications `filter` names to `on_notification` listeners. Resolves once the server acknowledged
    /// it; servers of earlier revisions send their notifications without one.
    pub async fn listen(
        &self,
        filter: &SubscriptionFilter,
        options: &McpListenOptions,
    ) -> Result<McpSubscription, McpFailure> {
        let inner = &self.inner;
        if !lock(&inner.core).stateless {
            return Err(McpFailure::other(
                "subscriptions/listen needs a server on the stateless revision",
            ));
        }
        let controller = AbortController::new();
        let outer_dispose = options.signal.as_ref().map(|signal| {
            let controller = controller.clone();
            signal.on_abort(move |_| controller.abort())
        });
        let (ack_tx, ack_rx) = oneshot::channel::<SubscriptionFilter>();
        let acknowledge = Arc::new(Mutex::new(Some(ack_tx)));
        let ended_by_server = Arc::new(AtomicBool::new(false));
        let id_cell: Arc<Mutex<Option<JsonRpcId>>> = Arc::new(Mutex::new(None));
        let on_id = {
            let weak = Arc::downgrade(inner);
            let acknowledge = acknowledge.clone();
            let ended_by_server = ended_by_server.clone();
            let id_cell = id_cell.clone();
            Box::new(move |id: &JsonRpcId| {
                *id_cell
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id.clone());
                if let Some(inner) = weak.upgrade() {
                    lock(&inner.core).subscriptions.insert(
                        id.clone(),
                        SubscriptionEntry {
                            acknowledge,
                            ended_by_server,
                        },
                    );
                }
            }) as IdCallback
        };
        let mut params = Map::new();
        params.insert(
            "notifications".into(),
            serde_json::to_value(filter).unwrap_or(Value::Null),
        );
        let settings = RequestSettings {
            signal: Some(controller.signal()),
            timeout_ms: Some(None),
            on_progress: None,
        };
        let (_, response) = inner.start_request(
            "subscriptions/listen",
            Some(params),
            settings,
            false,
            SendExtras {
                headers: None,
                on_id: Some(on_id),
            },
        )?;
        let (closed_tx, closed_rx) = watch::channel::<Option<Result<(), McpFailure>>>(None);
        {
            let weak = Arc::downgrade(inner);
            let controller = controller.clone();
            let ended_by_server = ended_by_server.clone();
            tokio::spawn(async move {
                let outcome = response.await.unwrap_or_else(|_| Err(McpFailure::closed()));
                let result = match outcome {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        if !ended_by_server.load(Ordering::SeqCst)
                            && !controller.signal().is_aborted()
                        {
                            Err(error)
                        } else {
                            Ok(())
                        }
                    }
                };
                let id = id_cell
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let (Some(inner), Some(id)) = (weak.upgrade(), id) {
                    lock(&inner.core).subscriptions.remove(&id);
                }
                if let Some(dispose) = outer_dispose {
                    dispose();
                }
                closed_tx.send_replace(Some(result));
            });
        }
        let mut watcher = closed_rx.clone();
        let notifications = tokio::select! {
            filter = ack_rx => filter.map_err(|_| McpFailure::other("MCP subscription ended before the server acknowledged it"))?,
            closed = watcher.wait_for(Option::is_some) => {
                let outcome = closed
                    .map(|value| (*value).clone().unwrap_or(Ok(())))
                    .unwrap_or_else(|_| Err(McpFailure::closed()));
                return Err(match outcome {
                    Ok(()) => McpFailure::other("MCP subscription ended before the server acknowledged it"),
                    Err(error) => error,
                });
            }
        };
        Ok(McpSubscription {
            notifications,
            closed: closed_rx,
            controller,
        })
    }

    pub async fn close(&self) {
        let (transport, disposers) = {
            let mut core = lock(&self.inner.core);
            (core.transport.take(), std::mem::take(&mut core.disposers))
        };
        for dispose in disposers {
            dispose();
        }
        self.inner.mark_closed(McpFailure::closed());
        if let Some(transport) = transport {
            transport.close().await;
        }
    }
}

impl Inner {
    fn request_timeout_ms(&self) -> u64 {
        self.options
            .request_timeout_ms
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS)
    }

    fn connect_timeout_ms(&self) -> u64 {
        self.options
            .connect_timeout_ms
            .unwrap_or_else(|| self.request_timeout_ms())
    }

    fn emit_error(&self, error: McpFailure) {
        let listeners: Vec<ErrorListener> = lock(&self.core)
            .error_listeners
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(error.clone());
        }
    }

    async fn initialize_or_discover(
        self: &Arc<Self>,
        transport: &Arc<dyn McpTransport>,
    ) -> Result<InitializeResult, McpFailure> {
        let (error, rejection) = match self.initialize(transport).await {
            Ok(result) => return Ok(result),
            Err(InitializeFailure::Stateless(error)) => (error, Some(Rejection::Stateless)),
            Err(InitializeFailure::Failed(error)) => {
                let rejection = initialize_rejection(&error);
                (error, rejection)
            }
        };
        let Some(rejection) = rejection else {
            return Err(error);
        };
        let timeout_ms = if rejection == Rejection::Stateless {
            self.connect_timeout_ms()
        } else {
            self.connect_timeout_ms()
                .min(DISCOVER_AFTER_INITIALIZE_TIMEOUT_MS)
        };
        match self.discover(transport, timeout_ms).await {
            Ok(result) => Ok(result),
            Err(discover_error) => {
                let answered = matches!(discover_error, McpFailure::Rpc(_));
                if rejection == Rejection::Stateless
                    && !answered
                    && !is_connection_lost(&discover_error)
                {
                    return Err(discover_error);
                }
                let message = if rejection == Rejection::Stateless && answered {
                    discover_error.message()
                } else {
                    error.message()
                };
                Err(McpFailure::InitializeRejected(Box::new(
                    McpInitializeRejectedError {
                        message,
                        rejection: error,
                        discover_error,
                    },
                )))
            }
        }
    }

    async fn initialize(
        self: &Arc<Self>,
        transport: &Arc<dyn McpTransport>,
    ) -> Result<InitializeResult, InitializeFailure> {
        let params = json!({
            "protocolVersion": self
                .options
                .protocol_version
                .as_deref()
                .unwrap_or(LATEST_PROTOCOL_VERSION),
            "capabilities": self.meta.client_capabilities,
            "clientInfo": self.meta.client_info,
        });
        let raw = self
            .request_value(
                "initialize",
                object_of(params),
                RequestSettings {
                    timeout_ms: Some(Some(self.connect_timeout_ms())),
                    ..RequestSettings::default()
                },
                true,
                SendExtras::default(),
            )
            .await
            .map_err(InitializeFailure::Failed)?;
        let result = validate_initialize_result(raw).map_err(InitializeFailure::Failed)?;
        if result.protocol_version == STATELESS_PROTOCOL_VERSION {
            return Err(InitializeFailure::Stateless(McpFailure::other(
                "MCP server answered initialize with the stateless protocol revision",
            )));
        }
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&result.protocol_version.as_str()) {
            return Err(InitializeFailure::Failed(McpFailure::other(format!(
                "MCP server selected unsupported protocol version {}",
                result.protocol_version
            ))));
        }
        {
            let mut core = lock(&self.core);
            core.protocol_version = Some(result.protocol_version.clone());
            core.server_info = Some(result.server_info.clone());
            core.server_capabilities = Some(result.capabilities.clone());
            core.instructions.clone_from(&result.instructions);
        }
        transport.set_protocol_version(&result.protocol_version);
        self.notify_internal("notifications/initialized", None, true)
            .await
            .map_err(InitializeFailure::Failed)?;
        Ok(result)
    }

    async fn discover(
        self: &Arc<Self>,
        transport: &Arc<dyn McpTransport>,
        timeout_ms: u64,
    ) -> Result<InitializeResult, McpFailure> {
        lock(&self.core).stateless = true;
        transport.set_protocol_version(STATELESS_PROTOCOL_VERSION);
        let raw = self
            .request_value(
                "server/discover",
                None,
                RequestSettings {
                    timeout_ms: Some(Some(timeout_ms)),
                    ..RequestSettings::default()
                },
                true,
                SendExtras::default(),
            )
            .await?;
        let (result, server_info) = validate_discover_result(raw)?;
        if !result
            .supported_versions
            .iter()
            .any(|version| version == STATELESS_PROTOCOL_VERSION)
        {
            return Err(McpFailure::other(format!(
                "MCP server supports none of this client's protocol versions: {}",
                result.supported_versions.join(",")
            )));
        }
        {
            let mut core = lock(&self.core);
            core.protocol_version = Some(STATELESS_PROTOCOL_VERSION.into());
            core.server_info.clone_from(&server_info);
            core.server_capabilities = Some(result.capabilities.clone());
            core.instructions.clone_from(&result.instructions);
        }
        Ok(InitializeResult {
            protocol_version: STATELESS_PROTOCOL_VERSION.into(),
            capabilities: result.capabilities,
            server_info: server_info.unwrap_or_default(),
            instructions: result.instructions,
        })
    }

    async fn list_page(
        self: &Arc<Self>,
        method: &str,
        key: &str,
        is_item: fn(&Map<String, Value>) -> bool,
        cursor: Option<&str>,
        options: &McpRequestOptions,
    ) -> Result<ListPage, McpFailure> {
        let params = cursor.map(|cursor| {
            let mut params = Map::new();
            params.insert("cursor".into(), Value::from(cursor));
            params
        });
        let value = self
            .request_connected(method, params, options, None)
            .await?;
        validate_list_page(method, key, &value, is_item)
    }

    async fn list_all(
        self: &Arc<Self>,
        method: &str,
        key: &str,
        is_item: fn(&Map<String, Value>) -> bool,
        options: &McpRequestOptions,
    ) -> Result<Vec<Map<String, Value>>, McpFailure> {
        let mut items = Vec::new();
        let mut cursors: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let page = self
                .list_page(method, key, is_item, cursor.as_deref(), options)
                .await?;
            items.extend(page.items);
            let Some(next) = page.next_cursor else {
                return Ok(items);
            };
            if !cursors.insert(next.clone()) {
                return Err(McpFailure::other(format!(
                    "MCP {method} returned duplicate cursor: {next}"
                )));
            }
            cursor = Some(next);
        }
        Err(McpFailure::other(format!(
            "MCP {method} exceeded {MAX_LIST_PAGES} pages"
        )))
    }

    /// A request on the connection. On the stateless revision, a result that asks for input is answered
    /// with the handlers of the input requests' methods, and one of an extension result type with
    /// `on_extension_result`; the request is sent again with the answers until it completes. Every attempt
    /// is a new JSON-RPC request.
    async fn request_connected(
        self: &Arc<Self>,
        method: &str,
        params: Option<Map<String, Value>>,
        options: &McpRequestOptions,
        headers: Option<indexmap::IndexMap<String, String>>,
    ) -> Result<Value, McpFailure> {
        let stateless = lock(&self.core).stateless;
        if !stateless {
            return self
                .request_value(
                    method,
                    params,
                    RequestSettings::from(options),
                    false,
                    SendExtras {
                        headers,
                        on_id: None,
                    },
                )
                .await;
        }
        let mut input: Map<String, Value> = Map::new();
        let mut round = 0;
        loop {
            let mut merged = params.clone().unwrap_or_default();
            for (key, value) in &input {
                merged.insert(key.clone(), value.clone());
            }
            let raw = self
                .request_value(
                    method,
                    Some(merged),
                    RequestSettings::from(options),
                    false,
                    SendExtras {
                        headers: headers.clone(),
                        on_id: None,
                    },
                )
                .await?;
            let result = read_stateless_result(method, raw)?;
            if let StatelessResult::Complete(value) = result {
                return Ok(value);
            }
            if round + 1 >= MAX_INPUT_ROUNDS {
                return Err(McpFailure::other(format!(
                    "MCP {method} still asks for input after {MAX_INPUT_ROUNDS} rounds"
                )));
            }
            input = self.answer_result(method, result, options).await?;
            round += 1;
        }
    }

    async fn answer_result(
        self: &Arc<Self>,
        method: &str,
        result: StatelessResult,
        options: &McpRequestOptions,
    ) -> Result<Map<String, Value>, McpFailure> {
        let signal = options
            .signal
            .clone()
            .unwrap_or_else(|| AbortController::new().signal());
        match result {
            StatelessResult::Extension {
                result_type,
                result,
            } => {
                let Some(handler) = &options.on_extension_result else {
                    return Err(invalid(format!(
                        "Unsupported MCP {method} result type: {result_type}"
                    )));
                };
                let answer = handler(result, RequestContext { signal }).await?;
                let mut params = Map::new();
                params.insert("requestState".into(), Value::from(answer.request_state));
                Ok(params)
            }
            StatelessResult::InputRequired {
                input_requests,
                request_state,
            } => {
                if !INPUT_METHODS.contains(&method) {
                    return Err(McpFailure::other(format!(
                        "MCP {method} result asks for input, which it may not"
                    )));
                }
                let responses = self.answer_input_requests(&input_requests, signal).await?;
                let mut params = Map::new();
                params.insert("inputResponses".into(), Value::Object(responses));
                if let Some(state) = request_state {
                    params.insert("requestState".into(), Value::from(state));
                }
                Ok(params)
            }
            StatelessResult::Complete(_) => Ok(Map::new()),
        }
    }

    async fn answer_input_requests(
        &self,
        requests: &Map<String, Value>,
        signal: AbortSignal,
    ) -> Result<Map<String, Value>, McpFailure> {
        let mut responses = Map::new();
        for (key, request) in requests {
            let Some(request) = input_request_of(request) else {
                return Err(invalid("Invalid input requests"));
            };
            let handler = lock(&self.core)
                .request_handlers
                .get(&request.method)
                .cloned();
            let Some(handler) = handler else {
                return Err(McpFailure::other(format!(
                    "MCP server asked for input this client does not provide: {}",
                    request.method
                )));
            };
            let response = handler(
                request.params,
                RequestContext {
                    signal: signal.clone(),
                },
            )
            .await?;
            responses.insert(
                key.clone(),
                if response.is_null() {
                    json!({})
                } else {
                    response
                },
            );
        }
        Ok(responses)
    }

    async fn request_value(
        self: &Arc<Self>,
        method: &str,
        params: Option<Map<String, Value>>,
        settings: RequestSettings,
        allow_connecting: bool,
        send: SendExtras,
    ) -> Result<Value, McpFailure> {
        let (_, receiver) = self.start_request(method, params, settings, allow_connecting, send)?;
        receiver.await.unwrap_or_else(|_| Err(McpFailure::closed()))
    }

    fn require_transport(
        &self,
        allow_connecting: bool,
    ) -> Result<Arc<dyn McpTransport>, McpFailure> {
        let core = lock(&self.core);
        if let Some(transport) = &core.transport
            && (core.state == ClientState::Connected
                || (allow_connecting && core.state == ClientState::Connecting))
        {
            return Ok(transport.clone());
        }
        Err(McpFailure::ConnectionClosed(format!(
            "MCP client is {}",
            core.state.as_str()
        )))
    }

    fn start_request(
        self: &Arc<Self>,
        method: &str,
        params: Option<Map<String, Value>>,
        settings: RequestSettings,
        allow_connecting: bool,
        send: SendExtras,
    ) -> Result<(JsonRpcId, ResponseReceiver), McpFailure> {
        let transport = self.require_transport(allow_connecting)?;
        if settings
            .signal
            .as_ref()
            .is_some_and(AbortSignal::is_aborted)
        {
            return Err(McpFailure::aborted());
        }
        let (id, stateless) = {
            let mut core = lock(&self.core);
            let id = JsonRpcId::from(core.next_request_id);
            core.next_request_id += 1;
            (id, core.stateless)
        };
        if let Some(on_id) = send.on_id {
            on_id(&id);
        }
        let progress_token = settings.on_progress.as_ref().map(|_| id.clone());
        let meta_params = if stateless {
            Some(with_stateless_meta(params.as_ref(), &self.meta))
        } else {
            params
        };
        let request_params = match &progress_token {
            None => meta_params,
            Some(token) => {
                let mut merged = meta_params.unwrap_or_default();
                let mut meta = match merged.get("_meta") {
                    Some(Value::Object(existing)) => existing.clone(),
                    _ => Map::new(),
                };
                meta.insert("progressToken".into(), token.to_value());
                merged.insert("_meta".into(), Value::Object(meta));
                Some(merged)
            }
        };
        let message = JsonRpcMessage::Request(JsonRpcRequest {
            id: id.clone(),
            method: method.to_owned(),
            params: request_params.map(Value::Object),
        });
        let cancellable = method != "initialize";
        let (tx, rx) = oneshot::channel();
        let send_controller = AbortController::new();
        let send_signal = send_controller.signal();
        let timeout_ms = match settings.timeout_ms {
            Some(timeout) => timeout,
            None => Some(self.request_timeout_ms()),
        };
        let abort_dispose = settings.signal.as_ref().map(|signal| {
            let weak = Arc::downgrade(self);
            let id = id.clone();
            signal.on_abort(move |reason| {
                if let Some(inner) = weak.upgrade() {
                    inner.cancel_pending(&id, McpFailure::aborted(), cancellable, Some(reason));
                }
            })
        });
        {
            let mut core = lock(&self.core);
            core.pending.insert(
                id.clone(),
                PendingRequest {
                    tx: Some(tx),
                    timeout_ms,
                    timer: None,
                    abort_dispose,
                    send_controller,
                    cancellable,
                    on_progress: settings.on_progress.clone(),
                    progress_token: progress_token.clone(),
                },
            );
            if let Some(token) = &progress_token {
                core.progress_requests.insert(token.clone(), id.clone());
            }
        }
        if settings
            .signal
            .as_ref()
            .is_some_and(AbortSignal::is_aborted)
        {
            self.cancel_pending(&id, McpFailure::aborted(), false, None);
            return Err(McpFailure::aborted());
        }
        self.arm_timeout(&id);
        let weak = Arc::downgrade(self);
        let send_id = id.clone();
        let guard_signal = send_signal.clone();
        let options = McpTransportSendOptions {
            signal: Some(send_signal),
            headers: send.headers,
        };
        tokio::spawn(async move {
            if guard_signal.is_aborted() {
                return;
            }
            if let Err(error) = transport.send(message, options).await
                && let Some(inner) = weak.upgrade()
            {
                inner.cancel_pending(&send_id, error, false, None);
            }
        });
        Ok((id, rx))
    }

    async fn notify_internal(
        &self,
        method: &str,
        params: Option<Map<String, Value>>,
        allow_connecting: bool,
    ) -> Result<(), McpFailure> {
        let transport = self.require_transport(allow_connecting)?;
        transport
            .send(
                JsonRpcMessage::notification(method, params.map(Value::Object)),
                McpTransportSendOptions::default(),
            )
            .await
    }

    fn handle_message(self: &Arc<Self>, message: JsonRpcMessage) {
        match message {
            JsonRpcMessage::Response(response) => self.handle_response(&response),
            JsonRpcMessage::Request(request) => {
                let inner = self.clone();
                tokio::spawn(async move { inner.handle_request(request).await });
            }
            JsonRpcMessage::Notification(notification) => {
                self.handle_notification(&notification.method, notification.params);
            }
        }
    }

    fn handle_response(&self, response: &JsonRpcResponse) {
        let id = normalize_own_request_id(response.id());
        let entry = {
            let mut core = lock(&self.core);
            Self::remove_pending(&mut core, &id)
        };
        let Some(mut entry) = entry else {
            self.emit_error(McpFailure::other(format!(
                "Received response for unknown MCP request {}",
                crate::js::js_string(&response.id().to_value())
            )));
            return;
        };
        entry.finish();
        let outcome = match response {
            JsonRpcResponse::Error { error, .. } => Err(McpFailure::Rpc(McpError::new(
                error.code,
                error.message.clone(),
                error.data.clone(),
            ))),
            JsonRpcResponse::Success { result, .. } => Ok(result.clone()),
        };
        if let Some(tx) = entry.tx.take() {
            let _ = tx.send(outcome);
        }
    }

    async fn handle_request(self: Arc<Self>, request: JsonRpcRequest) {
        let (transport, handler) = {
            let core = lock(&self.core);
            (
                core.transport.clone(),
                core.request_handlers.get(&request.method).cloned(),
            )
        };
        let Some(transport) = transport else {
            return;
        };
        let reply = |message: JsonRpcMessage| {
            let transport = transport.clone();
            let inner = self.clone();
            async move {
                if let Err(error) = transport
                    .send(message, McpTransportSendOptions::default())
                    .await
                {
                    inner.emit_error(error);
                }
            }
        };
        let Some(handler) = handler else {
            reply(JsonRpcMessage::failure(
                request.id.clone(),
                JsonRpcErrorObject {
                    code: JSON_RPC_ERROR_CODES.method_not_found,
                    message: format!("Method not found: {}", request.method),
                    data: None,
                },
            ))
            .await;
            return;
        };
        let controller = AbortController::new();
        lock(&self.core)
            .incoming
            .insert(request.id.clone(), controller.clone());
        let outcome = handler(
            request.params.clone(),
            RequestContext {
                signal: controller.signal(),
            },
        )
        .await;
        let message = match outcome {
            Ok(result) => JsonRpcMessage::success(
                request.id.clone(),
                if result.is_null() { json!({}) } else { result },
            ),
            Err(error) => {
                let object = match &error {
                    McpFailure::Rpc(error) => JsonRpcErrorObject {
                        code: error.code,
                        message: error.message.clone(),
                        data: error.data.clone(),
                    },
                    other => JsonRpcErrorObject {
                        code: JSON_RPC_ERROR_CODES.internal_error,
                        message: other.message(),
                        data: None,
                    },
                };
                JsonRpcMessage::failure(request.id.clone(), object)
            }
        };
        reply(message).await;
        lock(&self.core).incoming.remove(&request.id);
    }

    fn handle_notification(self: &Arc<Self>, method: &str, params: Option<Value>) {
        match method {
            "notifications/progress" => self.handle_progress(params.as_ref()),
            "notifications/cancelled" => self.handle_cancelled(params.as_ref()),
            "notifications/subscriptions/acknowledged" => {
                let entry = subscription_id_of(params.as_ref())
                    .and_then(JsonRpcId::from_value)
                    .map(|id| normalize_own_request_id(&id));
                let acknowledge = entry.and_then(|id| {
                    lock(&self.core)
                        .subscriptions
                        .get(&id)
                        .map(|entry| entry.acknowledge.clone())
                });
                if let Some(acknowledge) = acknowledge
                    && let Some(tx) = acknowledge
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                {
                    let _ = tx.send(read_subscription_filter(params.as_ref()));
                }
            }
            _ => {}
        }
        let listeners: Vec<NotificationListener> = lock(&self.core)
            .notification_listeners
            .get(method)
            .map(|listeners| {
                listeners
                    .iter()
                    .map(|(_, listener)| listener.clone())
                    .collect()
            })
            .unwrap_or_default();
        for listener in listeners {
            listener(params.clone());
        }
    }

    fn handle_progress(self: &Arc<Self>, params: Option<&Value>) {
        let Some(params) = params.and_then(Value::as_object) else {
            return;
        };
        let Some(token) = params.get("progressToken").and_then(JsonRpcId::from_value) else {
            return;
        };
        if !params.get("progress").is_some_and(Value::is_number) {
            return;
        }
        let callback = {
            let core = lock(&self.core);
            let Some(request_id) = core
                .progress_requests
                .get(&normalize_own_request_id(&token))
                .cloned()
            else {
                return;
            };
            let Some(entry) = core.pending.get(&request_id) else {
                return;
            };
            (request_id, entry.on_progress.clone())
        };
        self.arm_timeout(&callback.0);
        if let Some(on_progress) = callback.1
            && let Ok(progress) =
                serde_json::from_value::<ProgressNotification>(Value::Object(params.clone()))
        {
            on_progress(progress);
        }
    }

    fn handle_cancelled(self: &Arc<Self>, params: Option<&Value>) {
        let Some(params) = params.and_then(Value::as_object) else {
            return;
        };
        let Some(request_id) = params.get("requestId").and_then(JsonRpcId::from_value) else {
            return;
        };
        let reason = params
            .get("reason")
            .map(crate::js::js_string)
            .unwrap_or_default();
        let controller = lock(&self.core).incoming.get(&request_id).cloned();
        if let Some(controller) = controller {
            controller.abort_with_reason(reason);
        }
        let normalized = normalize_own_request_id(&request_id);
        let ended = lock(&self.core)
            .subscriptions
            .get(&normalized)
            .map(|entry| entry.ended_by_server.clone());
        if let Some(ended) = ended {
            ended.store(true, Ordering::SeqCst);
            self.cancel_pending(
                &normalized,
                McpFailure::ConnectionClosed("MCP subscription ended".into()),
                false,
                None,
            );
        }
    }

    fn arm_timeout(self: &Arc<Self>, id: &JsonRpcId) {
        let mut core = lock(&self.core);
        let Some(entry) = core.pending.get_mut(id) else {
            return;
        };
        if let Some(timer) = entry.timer.take() {
            timer.abort();
        }
        let Some(timeout_ms) = entry.timeout_ms.filter(|timeout| *timeout > 0) else {
            return;
        };
        let cancellable = entry.cancellable;
        let weak = Arc::downgrade(self);
        let id = id.clone();
        let handle = tokio::spawn({
            let id = id.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
                if let Some(inner) = weak.upgrade() {
                    inner.cancel_pending(
                        &id,
                        McpFailure::Timeout(timeout_ms),
                        cancellable,
                        Some("Request timed out".into()),
                    );
                }
            }
        });
        entry.timer = Some(handle.abort_handle());
    }

    fn cancel_pending(
        self: &Arc<Self>,
        id: &JsonRpcId,
        error: McpFailure,
        notify_server: bool,
        reason: Option<String>,
    ) {
        let (entry, transport) = {
            let mut core = lock(&self.core);
            let Some(entry) = Self::remove_pending(&mut core, id) else {
                return;
            };
            (entry, core.transport.clone())
        };
        let mut entry = entry;
        entry.finish();
        if let Some(tx) = entry.tx.take() {
            let _ = tx.send(Err(error));
        }
        if notify_server && let Some(transport) = transport {
            let mut params = Map::new();
            params.insert("requestId".into(), id.to_value());
            if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
                params.insert("reason".into(), Value::from(reason));
            }
            let message = JsonRpcMessage::notification(
                "notifications/cancelled",
                Some(Value::Object(params)),
            );
            let inner = self.clone();
            tokio::spawn(async move {
                if let Err(error) = transport
                    .send(message, McpTransportSendOptions::default())
                    .await
                {
                    inner.emit_error(error);
                }
            });
        }
    }

    fn remove_pending(core: &mut Core, id: &JsonRpcId) -> Option<PendingRequest> {
        let entry = core.pending.remove(id)?;
        if let Some(token) = &entry.progress_token {
            core.progress_requests.remove(token);
        }
        Some(entry)
    }

    /// Idempotent: rejects in-flight requests, aborts server requests we are serving, and flips the state.
    fn mark_closed(&self, error: McpFailure) {
        let (entries, controllers, listeners, was_closed) = {
            let mut core = lock(&self.core);
            let was_closed = core.state == ClientState::Closed;
            core.state = ClientState::Closed;
            let ids: Vec<JsonRpcId> = core.pending.keys().cloned().collect();
            let entries: Vec<PendingRequest> = ids
                .iter()
                .filter_map(|id| Self::remove_pending(&mut core, id))
                .collect();
            let controllers: Vec<AbortController> = core
                .incoming
                .drain()
                .map(|(_, controller)| controller)
                .collect();
            let listeners: Vec<CloseListener> = if was_closed {
                Vec::new()
            } else {
                core.close_listeners
                    .iter()
                    .map(|(_, listener)| listener.clone())
                    .collect()
            };
            (entries, controllers, listeners, was_closed)
        };
        for mut entry in entries {
            entry.finish();
            if let Some(tx) = entry.tx.take() {
                let _ = tx.send(Err(error.clone()));
            }
        }
        for controller in controllers {
            controller.abort_with_reason(error.message());
        }
        if was_closed {
            return;
        }
        for listener in listeners {
            listener();
        }
    }
}

impl PendingRequest {
    fn finish(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
        if let Some(dispose) = self.abort_dispose.take() {
            dispose();
        }
        self.send_controller.abort();
    }
}
