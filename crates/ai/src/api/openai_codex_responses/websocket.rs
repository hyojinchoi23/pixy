use std::{
    collections::HashMap,
    sync::{Arc, MutexGuard},
    time::Duration,
};

use futures::{FutureExt, SinkExt, StreamExt};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{
        Error as WsError, Message,
        client::IntoClientRequest,
        http::{HeaderName, HeaderValue},
    },
};

use crate::{
    api::openai_responses_shared::{ResponsesCompat, ResponsesStream, prepare_responses_prompt},
    session_resources::SessionResources,
    types::{
        AssistantMessageEvent, Message as ChatMessage, Model, SharedAssistantMessage, StreamError,
        StreamErrorKind, StreamOptions, TranscriptContext,
    },
    utils::{
        event_stream::EventSender,
        http::{HttpHeaders, proxy_basic_authorization, tunnel_tls_config, websocket_http_config},
    },
};

use super::{Step, classify};

const SESSION_MAX_AGE_MS: i64 = 45 * 60 * 1000;
const MESSAGE_TOO_BIG_CLOSE_CODE: u16 = 1009;
const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 15_000;
const MAX_TRACKED_SESSIONS: usize = 10_000;
pub(super) const BETA_HEADER: &str = "responses_websockets=2026-02-06";
pub(super) const CONNECTION_LIMIT_CODE: &str = "websocket_connection_limit_reached";
pub(super) const PREVIOUS_RESPONSE_NOT_FOUND_CODE: &str = "previous_response_not_found";

type Socket = WebSocketStream<MaybeTlsStream<Io>>;

trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

struct Io(Box<dyn Duplex>);

impl AsyncRead for Io {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Io {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;

async fn open_stream(
    target: &reqwest::Url,
    config: &crate::utils::http::HttpConfig,
) -> Result<Io, StreamError> {
    let failure = |message: String| StreamError::new(message);
    let host = target
        .host_str()
        .ok_or_else(|| failure("Invalid URL".into()))?
        .to_owned();
    let secure = matches!(target.scheme(), "wss" | "https");
    let port = target
        .port_or_known_default()
        .unwrap_or(if secure { 443 } else { 80 });
    let lookup = {
        let mut url = target.clone();
        let _ = url.set_scheme(if secure { "https" } else { "http" });
        url
    };
    let Some(proxy) = config.proxy.proxy_for(&lookup) else {
        let stream = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|error| failure(error.to_string()))?;
        return Ok(Io(Box::new(stream)));
    };
    let proxy_host = proxy
        .host_str()
        .ok_or_else(|| failure("Invalid proxy URL".into()))?
        .to_owned();
    let proxy_port = proxy.port_or_known_default().unwrap_or(80);
    let tcp = TcpStream::connect((proxy_host.as_str(), proxy_port))
        .await
        .map_err(|error| failure(error.to_string()))?;
    let mut stream: Io = if proxy.scheme() == "https" {
        let tls = tokio_rustls::TlsConnector::from(tunnel_tls_config(&config.extra_ca_der)?);
        let name = rustls::pki_types::ServerName::try_from(proxy_host.clone())
            .map_err(|_| failure("Invalid proxy URL".into()))?;
        let wrapped = tls
            .connect(name, tcp)
            .await
            .map_err(|error| failure(error.to_string()))?;
        Io(Box::new(wrapped))
    } else {
        Io(Box::new(tcp))
    };
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut head = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy_basic_authorization(proxy) {
        head.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|error| failure(error.to_string()))?;
    let mut response = Vec::new();
    let mut byte = [0_u8; 1];
    while !response.ends_with(b"\r\n\r\n") {
        if response.len() >= MAX_CONNECT_RESPONSE_BYTES {
            return Err(failure("Proxy CONNECT response too large".into()));
        }
        if stream
            .read_exact(&mut byte)
            .await
            .map_err(|error| failure(error.to_string()))?
            == 0
        {
            return Err(failure("Proxy closed the connection".into()));
        }
        response.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&response);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(failure(format!(
            "Proxy CONNECT failed with status {status}"
        )));
    }
    Ok(stream)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexWebSocketStats {
    pub requests: u64,
    pub connections_created: u64,
    pub connections_reused: u64,
    pub cached_context_requests: u64,
    pub full_context_requests: u64,
    pub delta_requests: u64,
    pub store_true_requests: u64,
    pub last_input_items: usize,
    pub last_delta_input_items: Option<usize>,
    pub last_previous_response_id: Option<String>,
    pub websocket_failures: u64,
    pub sse_fallbacks: u64,
    pub websocket_fallback_active: bool,
    pub last_websocket_error: Option<String>,
}

struct Continuation {
    last_request: Value,
    last_response_id: String,
    last_items: Vec<Value>,
}

struct CachedSocket {
    socket: Option<Socket>,
    created_ms: i64,
    last_used_ms: i64,
    continuation: Option<Continuation>,
}

#[derive(Default)]
pub(crate) struct WebSocketCache {
    sockets: IndexMap<String, IndexMap<String, CachedSocket>>,
    fallback: IndexSet<String>,
    stats: IndexMap<String, CodexWebSocketStats>,
}

impl WebSocketCache {
    fn stats_mut(&mut self, session: &str) -> &mut CodexWebSocketStats {
        if !self.stats.contains_key(session) && self.stats.len() >= MAX_TRACKED_SESSIONS {
            self.stats.shift_remove_index(0);
        }
        self.stats.entry(session.to_owned()).or_default()
    }

    pub(crate) fn close_session(&mut self, session: &str) {
        self.sockets.shift_remove(session);
    }
}

impl SessionResources {
    pub(crate) fn websockets(&self) -> MutexGuard<'_, WebSocketCache> {
        self.codex_websockets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn codex_websocket_stats(&self, session_id: &str) -> Option<CodexWebSocketStats> {
        self.websockets().stats.get(session_id).cloned()
    }

    pub fn cached_codex_websocket_count(&self) -> usize {
        self.websockets()
            .sockets
            .values()
            .flat_map(IndexMap::values)
            .filter(|entry| entry.socket.is_some())
            .count()
    }

    pub fn close_codex_websockets(&self) {
        self.websockets().sockets.clear();
    }

    pub fn reset_codex_websocket_stats(&self, session_id: Option<&str>) {
        let mut cache = self.websockets();
        match session_id {
            Some(session) => {
                cache.stats.shift_remove(session);
                cache.fallback.shift_remove(session);
            }
            None => {
                cache.stats.clear();
                cache.fallback.clear();
            }
        }
    }
}

pub(super) fn fallback_active(resources: &SessionResources, session: Option<&str>) -> bool {
    session.is_some_and(|session| resources.websockets().fallback.contains(session))
}

pub(super) fn record_sse_fallback(resources: &SessionResources, session: Option<&str>) {
    let Some(session) = session else { return };
    let mut cache = resources.websockets();
    let active = cache.fallback.contains(session);
    let stats = cache.stats_mut(session);
    stats.sse_fallbacks += 1;
    stats.websocket_fallback_active = active;
}

pub(super) fn record_failure(
    resources: &SessionResources,
    session: Option<&str>,
    error: &StreamError,
) {
    let Some(session) = session else { return };
    let mut cache = resources.websockets();
    if cache.fallback.len() >= MAX_TRACKED_SESSIONS {
        cache.fallback.shift_remove_index(0);
    }
    cache.fallback.insert(session.to_owned());
    let stats = cache.stats_mut(session);
    stats.websocket_failures += 1;
    stats.last_websocket_error = Some(error.message.clone());
    stats.websocket_fallback_active = true;
}

pub(super) enum Failure {
    Api {
        code: Option<String>,
        error: StreamError,
    },
    Transport(StreamError),
    Aborted,
}

impl Failure {
    fn api(error: StreamError) -> Self {
        Self::Api { code: None, error }
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    pub fn into_error(self) -> StreamError {
        match self {
            Self::Api { error, .. } | Self::Transport(error) => error,
            Self::Aborted => StreamError::new("Request was aborted"),
        }
    }
}

pub(super) struct Attempt<'a> {
    pub model: &'a Model,
    pub base: &'a StreamOptions,
    pub resources: &'a Arc<SessionResources>,
    pub output: &'a SharedAssistantMessage,
    pub events: &'a EventSender,
    pub grammar: &'a HashMap<String, String>,
    pub url: &'a str,
    pub headers: &'a HttpHeaders,
    pub body: &'a Value,
    pub account_id: &'a str,
    pub cache_session: Option<&'a str>,
    pub transport: &'a str,
    pub service_tier: Option<&'a str>,
}

impl Attempt<'_> {
    fn cache_key(&self) -> String {
        format!("{}\n{}", self.account_id, self.url)
    }
}

#[derive(Default)]
pub(super) struct Progress {
    pub start_emitted: bool,
    pub started: bool,
}

pub(super) fn websocket_url(http_url: &str) -> Result<String, StreamError> {
    let mut url = reqwest::Url::parse(http_url).map_err(|_| StreamError::new("Invalid URL"))?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return Ok(url.to_string()),
    };
    url.set_scheme(scheme)
        .map_err(|()| StreamError::new("Invalid URL"))?;
    Ok(url.to_string())
}

pub(super) fn websocket_headers(sse: &HttpHeaders, request_id: &str) -> HttpHeaders {
    let mut headers = sse.clone();
    for name in ["accept", "content-type", "openai-beta", "content-encoding"] {
        headers.remove(name);
    }
    headers.insert("openai-beta".into(), BETA_HEADER.into());
    headers.insert("x-client-request-id".into(), request_id.into());
    headers.insert("session-id".into(), request_id.into());
    headers
}

fn socket_error(error: &WsError) -> StreamError {
    StreamError::new(error.to_string())
}

async fn cancelled(base: &StreamOptions) {
    match &base.signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

async fn connect(attempt: &Attempt<'_>) -> Result<Socket, Failure> {
    let mut request = attempt
        .url
        .into_client_request()
        .map_err(|error| Failure::Transport(socket_error(&error)))?;
    for (name, value) in attempt.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| Failure::Transport(StreamError::new(error.to_string())))?;
        let value = HeaderValue::from_str(value)
            .map_err(|error| Failure::Transport(StreamError::new(error.to_string())))?;
        request.headers_mut().insert(name, value);
    }
    let timeout_ms = match attempt.base.websocket_connect_timeout_ms {
        Some(timeout) => timeout.floor() as u64,
        None => DEFAULT_CONNECT_TIMEOUT_MS,
    };
    let connecting = async {
        let config = websocket_http_config(attempt.base)?;
        let target =
            reqwest::Url::parse(attempt.url).map_err(|_| StreamError::new("Invalid URL"))?;
        let io = open_stream(&target, &config).await?;
        let tls = tunnel_tls_config(&config.extra_ca_der)?;
        client_async_tls_with_config(request, io, None, Some(Connector::Rustls(tls)))
            .await
            .map(|(socket, _)| socket)
            .map_err(|error| socket_error(&error))
    };
    let limited = async {
        if timeout_ms == 0 {
            return Ok(connecting.await);
        }
        tokio::time::timeout(Duration::from_millis(timeout_ms), connecting)
            .await
            .map_err(|_| {
                StreamError::new(format!("WebSocket connect timeout after {timeout_ms}ms"))
                    .with_kind(StreamErrorKind::Timeout)
            })
    };
    tokio::select! {
        biased;
        () = cancelled(attempt.base) => Err(Failure::Aborted),
        result = limited => match result {
            Ok(Ok(socket)) => Ok(socket),
            Ok(Err(error)) => Err(Failure::Transport(error)),
            Err(error) => Err(Failure::Transport(error)),
        },
    }
}

struct Acquired {
    socket: Socket,
    cached: bool,
    reused: bool,
    continuation: Option<Continuation>,
}

fn is_open(socket: &mut Socket) -> bool {
    match socket.next().now_or_never() {
        None => true,
        Some(Some(Ok(Message::Close(_)))) | Some(Some(Err(_))) | Some(None) => false,
        Some(Some(Ok(_))) => true,
    }
}

enum Plan {
    Uncached,
    New,
    Reuse(Box<Socket>, Option<Continuation>),
}

fn plan(attempt: &Attempt<'_>, session: &str) -> Plan {
    let now = attempt.resources.now_ms();
    let mut cache = attempt.resources.websockets();
    let accounts = cache.sockets.entry(session.to_owned()).or_default();
    let Some(entry) = accounts.get_mut(&attempt.cache_key()) else {
        return Plan::New;
    };
    if entry.socket.is_none() {
        return Plan::Uncached;
    }
    let expired = now - entry.created_ms >= SESSION_MAX_AGE_MS
        || now - entry.last_used_ms >= attempt.resources.idle_ttl_ms();
    if expired {
        accounts.shift_remove(&attempt.cache_key());
        return Plan::New;
    }
    match entry.socket.take() {
        Some(socket) => Plan::Reuse(Box::new(socket), entry.continuation.take()),
        None => Plan::Uncached,
    }
}

async fn acquire(attempt: &Attempt<'_>) -> Result<Acquired, Failure> {
    let Some(session) = attempt.cache_session else {
        return Ok(Acquired {
            socket: connect(attempt).await?,
            cached: false,
            reused: false,
            continuation: None,
        });
    };
    match plan(attempt, session) {
        Plan::Uncached => {
            return Ok(Acquired {
                socket: connect(attempt).await?,
                cached: false,
                reused: false,
                continuation: None,
            });
        }
        Plan::Reuse(mut socket, continuation) => {
            if is_open(&mut socket) {
                return Ok(Acquired {
                    socket: *socket,
                    cached: true,
                    reused: true,
                    continuation,
                });
            }
            if let Some(accounts) = attempt.resources.websockets().sockets.get_mut(session) {
                accounts.shift_remove(&attempt.cache_key());
            }
        }
        Plan::New => {}
    }
    let socket = connect(attempt).await?;
    attempt
        .resources
        .websockets()
        .sockets
        .entry(session.to_owned())
        .or_default()
        .insert(
            attempt.cache_key().to_owned(),
            CachedSocket {
                socket: None,
                created_ms: attempt.resources.now_ms(),
                last_used_ms: attempt.resources.now_ms(),
                continuation: None,
            },
        );
    Ok(Acquired {
        socket,
        cached: true,
        reused: false,
        continuation: None,
    })
}

fn release(
    attempt: &Attempt<'_>,
    socket: Socket,
    cached: bool,
    keep: bool,
    continuation: Option<Continuation>,
) {
    let Some(session) = attempt.cache_session.filter(|_| cached) else {
        return;
    };
    let key = attempt.cache_key();
    let mut cache = attempt.resources.websockets();
    let Some(accounts) = cache.sockets.get_mut(session) else {
        return;
    };
    if keep && let Some(entry) = accounts.get_mut(&key) {
        entry.socket = Some(socket);
        entry.last_used_ms = attempt.resources.now_ms();
        entry.continuation = continuation;
        drop(cache);
        schedule_expiry(attempt.resources, session, key);
        return;
    }
    accounts.shift_remove(&key);
    if accounts.is_empty() {
        cache.sockets.shift_remove(session);
    }
}

fn schedule_expiry(resources: &Arc<SessionResources>, session: &str, key: String) {
    let weak = Arc::downgrade(resources);
    let session = session.to_owned();
    let ttl = resources.idle_ttl_ms();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(u64::try_from(ttl).unwrap_or(0))).await;
        let Some(resources) = weak.upgrade() else {
            return;
        };
        let now = resources.now_ms();
        let mut cache = resources.websockets();
        let Some(accounts) = cache.sockets.get_mut(&session) else {
            return;
        };
        if accounts
            .get(&key)
            .is_some_and(|entry| entry.socket.is_some() && now - entry.last_used_ms >= ttl)
        {
            accounts.shift_remove(&key);
        }
        if accounts.is_empty() {
            cache.sockets.shift_remove(&session);
        }
    });
}

fn without_input(body: &Value) -> Value {
    let mut copy = body.clone();
    if let Some(object) = copy.as_object_mut() {
        for key in ["input", "previous_response_id", "max_output_tokens"] {
            object.remove(key);
        }
    }
    copy
}

fn cached_request(continuation: &Continuation, body: &Value) -> Option<Value> {
    if without_input(body) != without_input(&continuation.last_request) {
        return None;
    }
    let current = body["input"].as_array().cloned().unwrap_or_default();
    let mut baseline = continuation.last_request["input"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    baseline.extend(continuation.last_items.iter().cloned());
    if current.len() < baseline.len() || current[..baseline.len()] != baseline[..] {
        return None;
    }
    let mut request = body.clone();
    request["previous_response_id"] = json!(continuation.last_response_id);
    request["input"] = Value::Array(current[baseline.len()..].to_vec());
    Some(request)
}

fn response_items(attempt: &Attempt<'_>) -> Vec<Value> {
    let message = attempt.output.read(Clone::clone);
    let context = TranscriptContext {
        messages: vec![ChatMessage::Assistant(Arc::new(message))],
    };
    let compat = ResponsesCompat::new(attempt.model, true);
    prepare_responses_prompt(
        attempt.model,
        &context,
        &compat,
        attempt.grammar,
        None,
        true,
    )
    .map(|prompt| {
        prompt
            .input
            .into_iter()
            .filter(|item| {
                !matches!(
                    item["type"].as_str(),
                    Some("function_call_output" | "custom_tool_call_output")
                )
            })
            .collect()
    })
    .unwrap_or_default()
}

fn close_text(code: Option<u16>, reason: &str) -> String {
    let code_text = code.map_or_else(String::new, |code| format!(" {code}"));
    let mut reason_text = if reason.is_empty() {
        String::new()
    } else {
        format!(" {reason}")
    };
    if reason_text.is_empty() && code == Some(MESSAGE_TOO_BIG_CLOSE_CODE) {
        reason_text = " message too big".into();
    }
    format!("WebSocket closed{code_text}{reason_text}")
        .trim()
        .to_owned()
}

pub(super) async fn run(attempt: &Attempt<'_>, progress: &mut Progress) -> Result<(), Failure> {
    let Acquired {
        mut socket,
        cached,
        reused,
        continuation,
    } = acquire(attempt).await?;
    let use_cached_context = matches!(attempt.transport, "websocket-cached" | "auto");
    let request_body = continuation
        .as_ref()
        .filter(|_| use_cached_context && cached)
        .and_then(|continuation| cached_request(continuation, attempt.body))
        .unwrap_or_else(|| attempt.body.clone());
    if let Some(session) = attempt.cache_session {
        let mut cache = attempt.resources.websockets();
        let stats = cache.stats_mut(session);
        stats.requests += 1;
        if reused {
            stats.connections_reused += 1;
        } else {
            stats.connections_created += 1;
        }
        if use_cached_context {
            stats.cached_context_requests += 1;
        }
        if request_body["store"] == json!(true) {
            stats.store_true_requests += 1;
        }
        stats.last_input_items = request_body["input"].as_array().map_or(0, Vec::len);
        match request_body["previous_response_id"].as_str() {
            Some(id) => {
                stats.delta_requests += 1;
                stats.last_delta_input_items = Some(stats.last_input_items);
                stats.last_previous_response_id = Some(id.to_owned());
            }
            None => {
                stats.full_context_requests += 1;
                stats.last_delta_input_items = None;
                stats.last_previous_response_id = None;
            }
        }
    }
    let result = exchange(attempt, &mut socket, &request_body, progress).await;
    let (keep, next) = match &result {
        Ok(())
            if attempt
                .base
                .signal
                .as_ref()
                .is_some_and(|s| s.is_cancelled()) =>
        {
            (false, None)
        }
        Ok(()) => {
            let response_id = attempt.output.read(|output| output.response_id.clone());
            let next = response_id
                .filter(|_| use_cached_context && cached)
                .map(|id| Continuation {
                    last_request: attempt.body.clone(),
                    last_response_id: id,
                    last_items: response_items(attempt),
                });
            (true, next)
        }
        Err(_) => (false, None),
    };
    if !keep {
        let _ = socket.close(None).await;
    }
    release(attempt, socket, cached, keep, next);
    result
}

async fn exchange(
    attempt: &Attempt<'_>,
    socket: &mut Socket,
    request_body: &Value,
    progress: &mut Progress,
) -> Result<(), Failure> {
    let mut frame = Map::new();
    frame.insert("type".into(), json!("response.create"));
    if let Some(object) = request_body.as_object() {
        frame.extend(object.clone());
    }
    socket
        .send(Message::text(Value::Object(frame).to_string()))
        .await
        .map_err(|error| Failure::Transport(socket_error(&error)))?;
    let base = attempt.base;
    let idle_ms = base.timeout_ms.filter(|&timeout| timeout > 0);
    let mut responses = ResponsesStream::new(
        attempt.model,
        attempt.output,
        attempt.events,
        attempt.grammar.clone(),
    );
    let mut settled = false;
    loop {
        let next = tokio::select! {
            biased;
            () = cancelled(base) => return Err(Failure::Aborted),
            () = async {
                match idle_ms {
                    Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                    None => std::future::pending().await,
                }
            } => {
                return Err(Failure::Transport(StreamError::new(format!(
                    "WebSocket idle timeout after {}ms",
                    idle_ms.unwrap_or_default()
                )).with_kind(StreamErrorKind::Timeout)));
            }
            next = socket.next() => next,
        };
        let text = match next {
            None => {
                return Err(Failure::Transport(
                    StreamError::new("WebSocket closed").with_kind(StreamErrorKind::Interrupted),
                ));
            }
            Some(Err(error)) => return Err(Failure::Transport(socket_error(&error))),
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = frame.map_or((None, String::new()), |frame| {
                    (Some(u16::from(frame.code)), frame.reason.to_string())
                });
                return Err(Failure::Transport(
                    StreamError::named("WebSocketCloseError", close_text(code, &reason)).with_info(
                        crate::types::StreamErrorInfo {
                            kind: StreamErrorKind::Interrupted,
                            detail: Some(reason),
                            prefixed: true,
                            ..crate::types::StreamErrorInfo::default()
                        },
                    ),
                ));
            }
            Some(Ok(Message::Text(text))) => text.to_string(),
            Some(Ok(Message::Binary(bytes))) => String::from_utf8_lossy(&bytes).into_owned(),
            Some(Ok(_)) => continue,
        };
        if text.is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(&text).map_err(|error| {
            Failure::api(StreamError::new(format!(
                "Invalid Codex WebSocket JSON: {error}"
            )))
        })?;
        if let Some(hooks) = &base.hooks {
            hooks
                .on_provider_stream_event(&event, attempt.model)
                .await
                .map_err(Failure::api)?;
        }
        let (event, complete) = match classify(event) {
            Step::Fail { code, error } => return Err(Failure::Api { code, error }),
            Step::Event(event) => (event, false),
            Step::Complete(event) => (event, true),
        };
        if !progress.start_emitted {
            progress.start_emitted = true;
            attempt.events.push(AssistantMessageEvent::Start {
                partial: attempt.output.clone(),
            });
        }
        progress.started = true;
        responses
            .process(&event, attempt.service_tier, true)
            .map_err(Failure::Transport)?;
        if complete {
            break;
        }
        if !settled && event["type"].as_str() == Some("response.created") {
            settled = true;
            attempt.events.settle().await;
        }
    }
    responses
        .finish(true, base.signal.as_ref().is_some_and(|s| s.is_cancelled()))
        .map_err(Failure::Transport)
}
