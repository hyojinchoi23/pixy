use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::Value;
use url::Url;

use super::transport::{
    DEFAULT_MAX_MESSAGE_BYTES, McpTransport, McpTransportCloseListener, McpTransportErrorListener,
    McpTransportMessageListener, McpTransportSendOptions, TransportEvents,
};
use crate::abort::{AbortController, AbortSignal, Dispose};
use crate::auth_provider::{
    AuthProvider, McpBodyStream, McpHttpRequest, McpHttpResponse, ReqwestMcpFetch, SharedFetch,
    UnauthorizedContext,
};
use crate::protocol::http_headers::standard_request_headers;
use crate::protocol::jsonrpc::{
    JSON_RPC_ERROR_CODES, JsonRpcErrorObject, JsonRpcId, JsonRpcMessage, McpFailure,
    normalize_own_request_id, parse_json_rpc_message,
};
use crate::protocol::types::STATELESS_PROTOCOL_VERSION;

const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const ERROR_MESSAGE_BODY_CHARS: usize = 500;
const DEFAULT_RECONNECT_INITIAL_DELAY_MS: u64 = 1_000;
const DEFAULT_RECONNECT_MAX_DELAY_MS: u64 = 30_000;
const DEFAULT_RECONNECT_MAX_RETRIES: u32 = 5;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

/// What an SSE stream reports, in the order it arrives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SseOutput {
    Event(SseEvent),
    /// Every `id` field, including events without data (for example resumption priming events).
    Id(String),
    /// Every valid `retry` field, in milliseconds.
    Retry(u64),
}

struct Utf8StreamDecoder {
    pending: Vec<u8>,
    at_start: bool,
}

impl Utf8StreamDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            at_start: true,
        }
    }

    fn decode(&mut self, chunk: &[u8], flush: bool) -> String {
        self.pending.extend_from_slice(chunk);
        let mut text = String::new();
        let mut rest: &[u8] = &self.pending;
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    text.push_str(valid);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let valid_up_to = error.valid_up_to();
                    text.push_str(&String::from_utf8_lossy(&rest[..valid_up_to]));
                    match error.error_len() {
                        Some(length) => {
                            text.push('\u{FFFD}');
                            rest = &rest[valid_up_to + length..];
                        }
                        None => {
                            rest = &rest[valid_up_to..];
                            break;
                        }
                    }
                }
            }
        }
        let remaining = rest.to_vec();
        if flush && !remaining.is_empty() {
            text.push('\u{FFFD}');
            self.pending.clear();
        } else {
            self.pending = remaining;
        }
        if self.at_start && !text.is_empty() {
            self.at_start = false;
            if let Some(stripped) = text.strip_prefix('\u{FEFF}') {
                return stripped.to_owned();
            }
        }
        text
    }
}

struct SseParser<'a> {
    max_event_bytes: usize,
    handler: &'a mut (dyn FnMut(SseOutput) + Send),
    pending_line: String,
    pending_line_bytes: usize,
    event_name: Option<String>,
    event_id: Option<String>,
    data_lines: Vec<String>,
    data_bytes: usize,
    skip_leading_lf: bool,
}

impl SseParser<'_> {
    fn too_large(&self) -> McpFailure {
        McpFailure::other(format!(
            "MCP SSE event exceeds {} bytes",
            self.max_event_bytes
        ))
    }

    fn dispatch(&mut self) {
        if self.data_lines.is_empty() {
            self.event_name = None;
            self.event_id = None;
            return;
        }
        let data = self.data_lines.join("\n");
        let event = SseEvent {
            event: self.event_name.take().filter(|name| !name.is_empty()),
            data,
            id: self.event_id.take().filter(|id| !id.is_empty()),
        };
        (self.handler)(SseOutput::Event(event));
        self.data_lines.clear();
        self.data_bytes = 0;
    }

    fn process_line(&mut self, line: &str) -> Result<(), McpFailure> {
        if line.is_empty() {
            self.dispatch();
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.find(':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line, ""),
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                self.data_bytes += value.len() + usize::from(!self.data_lines.is_empty());
                if self.data_bytes > self.max_event_bytes {
                    return Err(self.too_large());
                }
                self.data_lines.push(value.to_owned());
            }
            "event" => self.event_name = Some(value.to_owned()),
            "id" if !value.contains('\0') => {
                self.event_id = Some(value.to_owned());
                (self.handler)(SseOutput::Id(value.to_owned()));
            }
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                if let Ok(delay) = value.parse::<u64>() {
                    (self.handler)(SseOutput::Retry(delay));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn consume_lines(&mut self, text: &str) -> Result<(), McpFailure> {
        let bytes = text.as_bytes();
        let mut start = 0;
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte != b'\r' && byte != b'\n' {
                index += 1;
                continue;
            }
            let line = format!("{}{}", self.pending_line, &text[start..index]);
            self.pending_line.clear();
            self.pending_line_bytes = 0;
            self.process_line(&line)?;
            if byte == b'\r' {
                if index + 1 < bytes.len() {
                    if bytes[index + 1] == b'\n' {
                        index += 1;
                    }
                } else {
                    self.skip_leading_lf = true;
                }
            }
            index += 1;
            start = index;
        }
        let rest = &text[start..];
        self.pending_line.push_str(rest);
        self.pending_line_bytes += rest.len();
        Ok(())
    }

    fn accept(&mut self, mut text: String) -> Result<(), McpFailure> {
        if self.skip_leading_lf && !text.is_empty() {
            if text.starts_with('\n') {
                text.remove(0);
            }
            self.skip_leading_lf = false;
        }
        self.consume_lines(&text)?;
        if self.pending_line_bytes > self.max_event_bytes {
            return Err(self.too_large());
        }
        Ok(())
    }
}

/// Reads an SSE stream, reporting events, ids and retry delays to `handler` as they arrive.
pub async fn consume_sse_stream(
    mut stream: McpBodyStream,
    max_event_bytes: Option<usize>,
    handler: &mut (dyn FnMut(SseOutput) + Send),
) -> Result<(), McpFailure> {
    let mut parser = SseParser {
        max_event_bytes: max_event_bytes.unwrap_or(DEFAULT_MAX_MESSAGE_BYTES),
        handler,
        pending_line: String::new(),
        pending_line_bytes: 0,
        event_name: None,
        event_id: None,
        data_lines: Vec::new(),
        data_bytes: 0,
        skip_leading_lf: false,
    };
    let mut decoder = Utf8StreamDecoder::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        parser.accept(decoder.decode(&chunk, false))?;
    }
    let mut tail = decoder.decode(&[], true);
    if parser.skip_leading_lf && tail.starts_with('\n') {
        tail.remove(0);
    }
    parser.consume_lines(&tail)?;
    let pending = std::mem::take(&mut parser.pending_line);
    if !pending.is_empty() {
        parser.process_line(&pending)?;
    }
    parser.dispatch();
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct StreamableHttpReconnectOptions {
    /// Delay before the first reconnection attempt, unless the server sent a `retry` field. Default: 1000.
    pub initial_delay_ms: Option<u64>,
    /// Upper bound for the exponential backoff. Default: 30000.
    pub max_delay_ms: Option<u64>,
    /// Consecutive failed attempts before giving up on a stream. Default: 5.
    pub max_retries: Option<u32>,
}

#[derive(Clone)]
pub struct StreamableHttpTransportOptions {
    pub url: Url,
    pub headers: Option<IndexMap<String, String>>,
    pub fetch: Option<SharedFetch>,
    /// Open the server-to-client GET stream after initialization. Default: true.
    pub open_get_stream: Option<bool>,
    pub max_message_bytes: Option<usize>,
    pub auth_provider: Option<Arc<dyn AuthProvider>>,
    /// Reconnection of dropped SSE streams (the GET stream, and response streams that carry event IDs).
    pub reconnect: Option<StreamableHttpReconnectOptions>,
}

impl StreamableHttpTransportOptions {
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: None,
            fetch: None,
            open_get_stream: None,
            max_message_bytes: None,
            auth_provider: None,
            reconnect: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum McpHttpErrorKind {
    Plain,
    AuthRequired { www_authenticate: Option<String> },
    SessionExpired,
}

#[derive(Clone, Debug)]
pub struct McpHttpError {
    pub status: u16,
    pub message: String,
    pub body: String,
    pub kind: McpHttpErrorKind,
}

impl McpHttpError {
    pub fn new(status: u16, message: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            body: body.into(),
            kind: McpHttpErrorKind::Plain,
        }
    }

    pub fn auth_required(www_authenticate: Option<String>, body: impl Into<String>) -> Self {
        Self {
            status: 401,
            message: "MCP server requires authentication".into(),
            body: body.into(),
            kind: McpHttpErrorKind::AuthRequired { www_authenticate },
        }
    }

    pub fn session_expired(body: impl Into<String>) -> Self {
        Self {
            status: 404,
            message: "MCP session expired".into(),
            body: body.into(),
            kind: McpHttpErrorKind::SessionExpired,
        }
    }

    pub fn name(&self) -> &'static str {
        match self.kind {
            McpHttpErrorKind::Plain => "McpHttpError",
            McpHttpErrorKind::AuthRequired { .. } => "McpAuthRequiredError",
            McpHttpErrorKind::SessionExpired => "McpSessionExpiredError",
        }
    }
}

fn http_failure(status: u16, message: impl Into<String>, body: impl Into<String>) -> McpFailure {
    McpFailure::Http(McpHttpError::new(status, message, body))
}

fn content_type(response: &McpHttpResponse) -> Option<String> {
    response
        .header("content-type")
        .map(|value| crate::js::js_trim(value.split(';').next().unwrap_or("")).to_lowercase())
}

fn challenge_reports_insufficient_scope(challenge: &str) -> bool {
    let lowered = challenge.to_lowercase();
    let needle = "error=";
    let mut from = 0;
    while let Some(found) = lowered[from..].find(needle) {
        let position = from + found;
        let preceded = position == 0
            || lowered[..position]
                .chars()
                .next_back()
                .is_some_and(|c| c == ',' || crate::js::is_js_whitespace(c));
        let after = &lowered[position + needle.len()..];
        let after = after.strip_prefix('"').unwrap_or(after);
        if preceded && after.starts_with("insufficient_scope") {
            return true;
        }
        from = position + needle.len();
    }
    false
}

/// 401, or 403 with an `insufficient_scope` bearer challenge (step-up authorization).
fn needs_authorization(response: &McpHttpResponse) -> bool {
    if response.status == 401 {
        return true;
    }
    if response.status != 403 {
        return false;
    }
    challenge_reports_insufficient_scope(response.header("www-authenticate").unwrap_or(""))
}

fn is_transient_status(status: u16) -> bool {
    status == 408 || status == 429 || status >= 500
}

async fn read_body_text(
    response: &mut McpHttpResponse,
    max_bytes: usize,
) -> Result<(String, bool), McpFailure> {
    let Some(mut body) = response.body.take() else {
        return Ok((String::new(), false));
    };
    let mut decoder = Utf8StreamDecoder::new();
    let mut text = String::new();
    let mut remaining = max_bytes;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if chunk.len() > remaining {
            text.push_str(&decoder.decode(&chunk[..remaining], false));
            return Ok((text, true));
        }
        remaining -= chunk.len();
        text.push_str(&decoder.decode(&chunk, false));
    }
    text.push_str(&decoder.decode(&[], true));
    Ok((text, false))
}

fn describe_http_failure(status: u16, body: &str) -> String {
    let text = crate::js::js_trim(body);
    let snippet = if text.chars().count() > ERROR_MESSAGE_BODY_CHARS {
        let kept: String = text.chars().take(ERROR_MESSAGE_BODY_CHARS - 3).collect();
        format!("{kept}...")
    } else {
        text.to_owned()
    };
    let suffix = if snippet.is_empty() {
        String::new()
    } else {
        format!(": {snippet}")
    };
    format!("MCP HTTP request failed with status {status}{suffix}")
}

/// The JSON-RPC error in an HTTP error body, which servers on the stateless revision send with 4xx statuses.
pub fn json_rpc_error_in(body: &str) -> Option<JsonRpcErrorObject> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let object = parsed.as_object()?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    let error = object.get("error")?.as_object()?;
    let code = error.get("code").and_then(|code| {
        code.as_i64()
            .or_else(|| code.as_f64().map(|float| float as i64))
    })?;
    let message = error.get("message")?.as_str()?.to_owned();
    Some(JsonRpcErrorObject {
        code,
        message,
        data: error.get("data").cloned(),
    })
}

#[derive(Default)]
struct StreamCursor {
    last_event_id: Option<String>,
    retry_ms: Option<u64>,
    received: bool,
}

#[derive(Default)]
struct HttpState {
    started: bool,
    closed: bool,
    session_id: Option<String>,
    protocol_version: Option<String>,
    stateless: bool,
    get_stream_started: bool,
    last_token: Option<String>,
}

struct HttpInner {
    options: StreamableHttpTransportOptions,
    url: Url,
    fetch: SharedFetch,
    controller: AbortController,
    events: TransportEvents,
    state: Mutex<HttpState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
pub struct StreamableHttpTransport(Arc<HttpInner>);

struct RequestInit {
    headers: IndexMap<String, String>,
    body: Option<String>,
    signal: Option<AbortSignal>,
}

impl StreamableHttpTransport {
    pub fn new(options: StreamableHttpTransportOptions) -> Result<Self, McpFailure> {
        let fetch: SharedFetch = match &options.fetch {
            Some(fetch) => fetch.clone(),
            None => Arc::new(ReqwestMcpFetch::with_config(&Default::default())?),
        };
        Ok(Self(Arc::new(HttpInner {
            url: options.url.clone(),
            options,
            fetch,
            controller: AbortController::new(),
            events: TransportEvents::new(),
            state: Mutex::new(HttpState::default()),
        })))
    }

    pub fn url(&self) -> &Url {
        &self.0.url
    }

    pub fn options(&self) -> &StreamableHttpTransportOptions {
        &self.0.options
    }

    pub fn session_id(&self) -> Option<String> {
        lock(&self.0.state).session_id.clone()
    }
}

impl HttpInner {
    fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }

    fn max_message_bytes(&self) -> usize {
        self.options
            .max_message_bytes
            .unwrap_or(DEFAULT_MAX_MESSAGE_BYTES)
    }

    fn max_delay(&self) -> u64 {
        self.options
            .reconnect
            .as_ref()
            .and_then(|reconnect| reconnect.max_delay_ms)
            .unwrap_or(DEFAULT_RECONNECT_MAX_DELAY_MS)
    }

    fn max_retries(&self) -> u32 {
        self.options
            .reconnect
            .as_ref()
            .and_then(|reconnect| reconnect.max_retries)
            .unwrap_or(DEFAULT_RECONNECT_MAX_RETRIES)
    }

    fn reconnect_delay(&self, attempt: u32, server_delay_ms: Option<u64>) -> u64 {
        if let Some(delay) = server_delay_ms {
            return delay;
        }
        let initial = self
            .options
            .reconnect
            .as_ref()
            .and_then(|reconnect| reconnect.initial_delay_ms)
            .unwrap_or(DEFAULT_RECONNECT_INITIAL_DELAY_MS);
        initial
            .saturating_mul(2u64.saturating_pow(attempt))
            .min(self.max_delay())
    }

    async fn sleep(&self, ms: u64) -> bool {
        let signal = self.controller.signal();
        if signal.is_aborted() {
            return false;
        }
        tokio::select! {
            () = signal.cancelled() => false,
            () = tokio::time::sleep(Duration::from_millis(ms)) => true,
        }
    }

    fn is_retryable(error: &McpFailure) -> bool {
        match error {
            McpFailure::Http(error) => is_transient_status(error.status),
            McpFailure::Network(_) | McpFailure::Io { .. } => true,
            _ => false,
        }
    }

    fn build_headers(
        &self,
        extra: &IndexMap<String, String>,
        token: Option<&str>,
    ) -> IndexMap<String, String> {
        let mut headers: IndexMap<String, String> = IndexMap::new();
        for (name, value) in self.options.headers.iter().flatten() {
            headers.insert(name.to_lowercase(), value.clone());
        }
        for (name, value) in extra {
            headers.insert(name.to_lowercase(), value.clone());
        }
        let state = lock(&self.state);
        if let Some(session_id) = &state.session_id {
            headers.insert("mcp-session-id".into(), session_id.clone());
        }
        if let Some(version) = &state.protocol_version {
            headers.insert("mcp-protocol-version".into(), version.clone());
        }
        if let Some(token) = token {
            headers.insert("authorization".into(), format!("Bearer {token}"));
        }
        headers
    }

    async fn headers(
        &self,
        extra: &IndexMap<String, String>,
    ) -> (IndexMap<String, String>, Option<String>) {
        let token = match &self.options.auth_provider {
            Some(provider) => provider.token().await,
            None => None,
        };
        lock(&self.state).last_token.clone_from(&token);
        (self.build_headers(extra, token.as_deref()), token)
    }

    /// Fetch with auth headers. A 401 (or a 403 asking for more scope) is handed to the auth provider
    /// once, and the request is retried with whatever credentials it left behind. `init.signal` aborts
    /// the fetch itself.
    ///
    /// `signal` only stops dispatch: getting a token or the authorization recovery can take a while, and a
    /// request its sender gave up on in the meantime must not reach the server. It does not abort the shared
    /// recovery, which other requests may wait for.
    async fn authorized_fetch(
        &self,
        method: &str,
        init: RequestInit,
        signal: Option<&AbortSignal>,
    ) -> Result<McpHttpResponse, McpFailure> {
        let provider = self
            .options
            .auth_provider
            .clone()
            .filter(|provider| provider.handles_unauthorized());
        let fetch_signal = match &init.signal {
            Some(own) => AbortSignal::any(&[self.controller.signal(), own.clone()]),
            None => self.controller.signal(),
        };
        let mut attempt = 0;
        loop {
            let (headers, token) = self.headers(&init.headers).await;
            if signal.is_some_and(AbortSignal::is_aborted) {
                return Err(McpFailure::aborted());
            }
            let mut response = self
                .fetch
                .fetch(McpHttpRequest {
                    method: method.to_owned(),
                    url: self.url.clone(),
                    headers,
                    body: init.body.clone(),
                    signal: Some(fetch_signal.clone()),
                })
                .await?;
            let Some(provider) = provider
                .as_ref()
                .filter(|_| attempt == 0 && needs_authorization(&response))
            else {
                return Ok(response);
            };
            let context = UnauthorizedContext {
                status: response.status,
                www_authenticate: response.header("www-authenticate").map(str::to_owned),
                server_url: self.url.clone(),
                fetch: self.fetch.clone(),
                token,
            };
            let outcome = provider.on_unauthorized(context).await;
            response.discard();
            outcome?;
            attempt += 1;
        }
    }

    async fn check_response(&self, response: &mut McpHttpResponse) -> Result<(), McpFailure> {
        if response.ok() {
            return Ok(());
        }
        let body = read_body_text(response, MAX_ERROR_BODY_BYTES)
            .await
            .map(|(text, _)| text)
            .unwrap_or_default();
        if response.status == 401 {
            return Err(McpFailure::Http(McpHttpError::auth_required(
                response.header("www-authenticate").map(str::to_owned),
                body,
            )));
        }
        if response.status == 404 && lock(&self.state).session_id.is_some() {
            return Err(McpFailure::Http(McpHttpError::session_expired(body)));
        }
        Err(http_failure(
            response.status,
            describe_http_failure(response.status, &body),
            body,
        ))
    }

    fn capture_session(&self, response: &McpHttpResponse) {
        if let Some(session_id) = response
            .header("mcp-session-id")
            .filter(|id| !id.is_empty())
        {
            let mut state = lock(&self.state);
            if !state.stateless {
                state.session_id = Some(session_id.to_owned());
            }
        }
    }

    async fn consume_sse(
        &self,
        stream: McpBodyStream,
        cursor: &mut StreamCursor,
        mut on_message: Option<&mut (dyn FnMut(&JsonRpcMessage) + Send)>,
    ) -> Result<(), McpFailure> {
        let events = self.events.clone();
        let mut handler = |output: SseOutput| match output {
            SseOutput::Id(id) => cursor.last_event_id = Some(id),
            SseOutput::Retry(delay) => cursor.retry_ms = Some(delay),
            SseOutput::Event(event) => {
                cursor.received = true;
                if crate::js::js_trim(&event.data).is_empty()
                    || event.event.as_deref().is_some_and(|name| name != "message")
                {
                    return;
                }
                let message = serde_json::from_str(&event.data)
                    .map_err(|error| McpFailure::other(error.to_string()))
                    .and_then(parse_json_rpc_message);
                match message {
                    Ok(message) => {
                        if let Some(on_message) = on_message.as_mut() {
                            on_message(&message);
                        }
                        events.emit_message(message);
                    }
                    Err(error) => events.emit_error(error),
                }
            }
        };
        consume_sse_stream(stream, Some(self.max_message_bytes()), &mut handler).await
    }

    /// Read the SSE stream answering one request. When the stream ends or breaks before the response
    /// arrives and the server assigned event IDs, resume it with GET and `Last-Event-ID`, as the
    /// server may close response streams at will. Otherwise, and always on the stateless revision,
    /// only this request fails.
    async fn consume_response_stream(
        self: Arc<Self>,
        body: McpBodyStream,
        request_id: JsonRpcId,
        signal: Option<AbortSignal>,
    ) {
        let mut cursor = StreamCursor::default();
        let mut answered = false;
        let mut stream = Some(body);
        let mut failure: Option<McpFailure> = None;
        let mut attempt: u32 = 0;
        loop {
            if let Some(current) = stream.take() {
                let mut on_message = |message: &JsonRpcMessage| {
                    if let JsonRpcMessage::Response(response) = message
                        && normalize_own_request_id(response.id()) == request_id
                    {
                        answered = true;
                    }
                };
                failure = self
                    .consume_sse(current, &mut cursor, Some(&mut on_message))
                    .await
                    .err();
            }
            if answered || self.is_closed() || signal.as_ref().is_some_and(AbortSignal::is_aborted)
            {
                return;
            }
            if failure
                .as_ref()
                .is_some_and(|failure| !Self::is_retryable(failure))
            {
                break;
            }
            if lock(&self.state).stateless
                || cursor.last_event_id.is_none()
                || attempt >= self.max_retries()
            {
                break;
            }
            if cursor.received {
                attempt = 0;
            }
            cursor.received = false;
            let delay = self.reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay).await {
                return;
            }
            match self.open_sse_stream(cursor.last_event_id.as_deref()).await {
                Ok(opened) => stream = opened,
                Err(error) => {
                    let retryable = Self::is_retryable(&error);
                    failure = Some(error);
                    if !retryable {
                        break;
                    }
                    stream = None;
                }
            }
        }
        if self.is_closed() {
            return;
        }
        let reason = failure.map_or_else(
            || "stream ended without a response".to_owned(),
            |failure| failure.message(),
        );
        self.events.emit_message(JsonRpcMessage::failure(
            request_id,
            JsonRpcErrorObject {
                code: JSON_RPC_ERROR_CODES.internal_error,
                message: format!("MCP response stream failed: {reason}"),
                data: None,
            },
        ));
    }

    fn start_get_stream(self: &Arc<Self>) {
        {
            let mut state = lock(&self.state);
            if self.options.open_get_stream == Some(false)
                || state.get_stream_started
                || state.closed
            {
                return;
            }
            state.get_stream_started = true;
        }
        let inner = self.clone();
        tokio::spawn(async move { inner.run_get_stream().await });
    }

    /// Keep the server-to-client stream open, reconnecting with backoff when it drops.
    async fn run_get_stream(self: Arc<Self>) {
        let mut cursor = StreamCursor::default();
        let mut attempt: u32 = 0;
        while !self.is_closed() {
            let outcome: Result<bool, McpFailure> = async {
                let Some(stream) = self
                    .open_sse_stream(cursor.last_event_id.as_deref())
                    .await?
                else {
                    return Ok(false);
                };
                let opened_at = tokio::time::Instant::now();
                self.consume_sse(stream, &mut cursor, None).await?;
                if cursor.received || u128::from(self.max_delay()) < opened_at.elapsed().as_millis()
                {
                    attempt = 0;
                }
                Ok(true)
            }
            .await;
            match outcome {
                Ok(false) => return,
                Ok(true) => {}
                Err(error) => {
                    if self.is_closed() {
                        return;
                    }
                    if !Self::is_retryable(&error) {
                        self.events.emit_error(error);
                        return;
                    }
                }
            }
            cursor.received = false;
            if attempt >= self.max_retries() {
                self.events.emit_error(McpFailure::other(
                    "MCP server-to-client stream dropped and could not be reopened",
                ));
                return;
            }
            let delay = self.reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay).await {
                return;
            }
        }
    }

    /// Open a GET SSE stream. Resolves to None when the server answers 405 (no GET stream).
    async fn open_sse_stream(
        &self,
        last_event_id: Option<&str>,
    ) -> Result<Option<McpBodyStream>, McpFailure> {
        let mut headers = IndexMap::new();
        headers.insert("accept".to_owned(), "text/event-stream".to_owned());
        if let Some(id) = last_event_id {
            headers.insert("last-event-id".to_owned(), id.to_owned());
        }
        let mut response = self
            .authorized_fetch(
                "GET",
                RequestInit {
                    headers,
                    body: None,
                    signal: None,
                },
                None,
            )
            .await?;
        if response.status == 405 {
            response.discard();
            return Ok(None);
        }
        self.check_response(&mut response).await?;
        self.capture_session(&response);
        let kind = content_type(&response);
        match (kind.as_deref(), response.body.take()) {
            (Some("text/event-stream"), Some(body)) => Ok(Some(body)),
            _ => Err(http_failure(
                response.status,
                format!(
                    "Unsupported MCP GET response content type: {}",
                    kind.as_deref().unwrap_or("missing")
                ),
                "",
            )),
        }
    }
}

impl McpTransport for StreamableHttpTransport {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let mut state = lock(&self.0.state);
            if state.started {
                return Err(McpFailure::other(
                    "MCP Streamable HTTP transport already started",
                ));
            }
            if state.closed {
                return Err(McpFailure::closed());
            }
            state.started = true;
            Ok(())
        })
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let inner = &self.0;
            let McpTransportSendOptions { signal, headers } = options;
            let (stateless, usable) = {
                let state = lock(&inner.state);
                (state.stateless, state.started && !state.closed)
            };
            if !usable {
                return Err(McpFailure::closed());
            }
            let request = match &message {
                JsonRpcMessage::Request(request) => Some(request),
                _ => None,
            };
            let stateless_request = stateless && request.is_some();
            if stateless
                && let JsonRpcMessage::Notification(notification) = &message
                && notification.method == "notifications/cancelled"
            {
                return Ok(());
            }
            let mut request_headers: IndexMap<String, String> = IndexMap::new();
            request_headers.insert(
                "accept".into(),
                "application/json, text/event-stream".into(),
            );
            request_headers.insert("content-type".into(), "application/json".into());
            if let (true, Some(request)) = (stateless_request, request) {
                for (name, value) in headers.iter().flatten() {
                    request_headers.insert(name.to_lowercase(), value.clone());
                }
                for (name, value) in
                    standard_request_headers(&request.method, request.params.as_ref())
                {
                    request_headers.insert(name.to_lowercase(), value);
                }
            }
            let mut response = inner
                .authorized_fetch(
                    "POST",
                    RequestInit {
                        headers: request_headers,
                        body: Some(message.to_json()),
                        signal: if stateless_request {
                            signal.clone()
                        } else {
                            None
                        },
                    },
                    signal.as_ref(),
                )
                .await?;
            if let (true, Some(request)) = (stateless_request, request)
                && (400..500).contains(&response.status)
                && response.status != 401
            {
                let body = read_body_text(&mut response, MAX_ERROR_BODY_BYTES)
                    .await
                    .map(|(text, _)| text)
                    .unwrap_or_default();
                let Some(error) = json_rpc_error_in(&body) else {
                    return Err(http_failure(
                        response.status,
                        describe_http_failure(response.status, &body),
                        body,
                    ));
                };
                inner
                    .events
                    .emit_message(JsonRpcMessage::failure(request.id.clone(), error));
                return Ok(());
            }
            inner.check_response(&mut response).await?;
            inner.capture_session(&response);

            let Some(request) = request else {
                response.discard();
                if let JsonRpcMessage::Notification(notification) = &message
                    && notification.method == "notifications/initialized"
                {
                    inner.start_get_stream();
                }
                return Ok(());
            };
            if response.status == 202 || response.status == 204 {
                return Err(http_failure(
                    response.status,
                    format!(
                        "MCP server accepted request {} without a response",
                        request.method
                    ),
                    "",
                ));
            }
            let kind = content_type(&response);
            if kind.as_deref() == Some("application/json") {
                let max_bytes = inner.max_message_bytes();
                let (text, truncated) = read_body_text(&mut response, max_bytes).await?;
                if truncated {
                    return Err(McpFailure::other(format!(
                        "MCP JSON response exceeds {max_bytes} bytes"
                    )));
                }
                let body: Value = serde_json::from_str(&text)
                    .map_err(|error| McpFailure::other(error.to_string()))?;
                let items = match body {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                for item in items {
                    inner.events.emit_message(parse_json_rpc_message(item)?);
                }
                return Ok(());
            }
            if kind.as_deref() == Some("text/event-stream")
                && let Some(body) = response.body.take()
            {
                let inner = inner.clone();
                let id = request.id.clone();
                tokio::spawn(async move { inner.consume_response_stream(body, id, signal).await });
                return Ok(());
            }
            let status = response.status;
            response.discard();
            Err(http_failure(
                status,
                format!(
                    "Unsupported MCP response content type: {}",
                    kind.as_deref().unwrap_or("missing")
                ),
                "",
            ))
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let inner = &self.0;
            let (started, session_id, token) = {
                let mut state = lock(&inner.state);
                if state.closed {
                    return;
                }
                state.closed = true;
                (
                    state.started,
                    state.session_id.clone(),
                    state.last_token.clone(),
                )
            };
            inner.controller.abort();
            if started && session_id.is_some() {
                let headers = inner.build_headers(&IndexMap::new(), token.as_deref());
                let request = McpHttpRequest {
                    method: "DELETE".into(),
                    url: inner.url.clone(),
                    headers,
                    body: None,
                    signal: None,
                };
                let _ =
                    tokio::time::timeout(Duration::from_millis(1_000), inner.fetch.fetch(request))
                        .await;
            }
            inner.events.emit_close();
        })
    }

    fn on_message(&self, listener: McpTransportMessageListener) -> Dispose {
        self.0.events.on_message(listener)
    }

    fn on_error(&self, listener: McpTransportErrorListener) -> Dispose {
        self.0.events.on_error(listener)
    }

    fn on_close(&self, listener: McpTransportCloseListener) -> Dispose {
        self.0.events.on_close(listener)
    }

    fn sends_headers(&self) -> bool {
        true
    }

    fn set_protocol_version(&self, version: &str) {
        let mut state = lock(&self.0.state);
        state.protocol_version = Some(version.to_owned());
        state.stateless = version == STATELESS_PROTOCOL_VERSION;
        if state.stateless {
            state.session_id = None;
        }
    }
}
