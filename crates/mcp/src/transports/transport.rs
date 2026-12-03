use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use indexmap::IndexMap;

use crate::abort::{AbortSignal, Dispose};
use crate::protocol::jsonrpc::{JsonRpcMessage, McpFailure};

pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

pub type McpTransportMessageListener = Arc<dyn Fn(JsonRpcMessage) + Send + Sync>;
pub type McpTransportErrorListener = Arc<dyn Fn(McpFailure) + Send + Sync>;
pub type McpTransportCloseListener = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
pub struct McpTransportSendOptions {
    /// Aborted once the sender no longer waits for a reply (the request was cancelled, timed out, answered,
    /// or the client closed). A transport must not dispatch the message after that, for example when
    /// retrying it after an authorization refresh. It does not undo a message already dispatched.
    pub signal: Option<AbortSignal>,
    /// HTTP headers for this message (`Mcp-Param-*` of MCP 2026-07-28), for transports with `sends_headers`.
    pub headers: Option<IndexMap<String, String>>,
}

pub trait McpTransport: Send + Sync {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>>;
    fn send(
        &self,
        message: JsonRpcMessage,
        options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>>;
    fn close(&self) -> BoxFuture<'_, ()>;
    fn on_message(&self, listener: McpTransportMessageListener) -> Dispose;
    fn on_error(&self, listener: McpTransportErrorListener) -> Dispose;
    fn on_close(&self, listener: McpTransportCloseListener) -> Dispose;

    /// Set by transports whose messages are HTTP requests, which send {@link McpTransportSendOptions::headers}.
    /// On MCP 2026-07-28, the client then also leaves out tools whose `x-mcp-header` annotations are invalid.
    fn sends_headers(&self) -> bool {
        false
    }

    /// The negotiated protocol version, for transports that send it with every message. Also called with
    /// `2026-07-28` before the first request of the stateless revision, which some transports carry
    /// differently (no session over HTTP).
    fn set_protocol_version(&self, _version: &str) {}
}

struct EventsInner {
    next_id: u64,
    message: Vec<(u64, McpTransportMessageListener)>,
    error: Vec<(u64, McpTransportErrorListener)>,
    close: Vec<(u64, McpTransportCloseListener)>,
    close_emitted: bool,
}

/// Listener bookkeeping shared by transports. `emit_close` fires at most once per transport.
#[derive(Clone)]
pub struct TransportEvents {
    inner: Arc<Mutex<EventsInner>>,
}

impl Default for TransportEvents {
    fn default() -> Self {
        Self::new()
    }
}

fn lock(inner: &Mutex<EventsInner>) -> MutexGuard<'_, EventsInner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl TransportEvents {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(EventsInner {
                next_id: 0,
                message: Vec::new(),
                error: Vec::new(),
                close: Vec::new(),
                close_emitted: false,
            })),
        }
    }

    fn next_id(inner: &mut EventsInner) -> u64 {
        let id = inner.next_id;
        inner.next_id += 1;
        id
    }

    pub fn on_message(&self, listener: McpTransportMessageListener) -> Dispose {
        let id = {
            let mut inner = lock(&self.inner);
            let id = Self::next_id(&mut inner);
            inner.message.push((id, listener));
            id
        };
        let state = self.inner.clone();
        Box::new(move || lock(&state).message.retain(|(entry, _)| *entry != id))
    }

    pub fn on_error(&self, listener: McpTransportErrorListener) -> Dispose {
        let id = {
            let mut inner = lock(&self.inner);
            let id = Self::next_id(&mut inner);
            inner.error.push((id, listener));
            id
        };
        let state = self.inner.clone();
        Box::new(move || lock(&state).error.retain(|(entry, _)| *entry != id))
    }

    pub fn on_close(&self, listener: McpTransportCloseListener) -> Dispose {
        let id = {
            let mut inner = lock(&self.inner);
            let id = Self::next_id(&mut inner);
            inner.close.push((id, listener));
            id
        };
        let state = self.inner.clone();
        Box::new(move || lock(&state).close.retain(|(entry, _)| *entry != id))
    }

    pub fn emit_message(&self, message: JsonRpcMessage) {
        let listeners: Vec<_> = lock(&self.inner)
            .message
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(message.clone());
        }
    }

    pub fn emit_error(&self, error: McpFailure) {
        let listeners: Vec<_> = lock(&self.inner)
            .error
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener(error.clone());
        }
    }

    pub fn emit_close(&self) {
        let listeners: Vec<_> = {
            let mut inner = lock(&self.inner);
            if inner.close_emitted {
                return;
            }
            inner.close_emitted = true;
            inner
                .close
                .iter()
                .map(|(_, listener)| listener.clone())
                .collect()
        };
        for listener in listeners {
            listener();
        }
    }
}
