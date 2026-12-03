use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures::future::BoxFuture;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::transport::{
    McpTransport, McpTransportCloseListener, McpTransportErrorListener,
    McpTransportMessageListener, McpTransportSendOptions, TransportEvents,
};
use crate::abort::Dispose;
use crate::protocol::jsonrpc::{JsonRpcMessage, McpFailure};

struct MemoryState {
    started: bool,
    closed: bool,
    peer: Weak<MemoryInner>,
    outbox: Option<mpsc::UnboundedSender<JsonRpcMessage>>,
    inbox: Option<mpsc::UnboundedReceiver<JsonRpcMessage>>,
}

struct MemoryInner {
    events: TransportEvents,
    state: Mutex<MemoryState>,
    closed_token: CancellationToken,
}

fn lock(state: &Mutex<MemoryState>) -> MutexGuard<'_, MemoryState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
pub struct InMemoryTransport(Arc<MemoryInner>);

impl InMemoryTransport {
    fn new() -> Self {
        Self(Arc::new(MemoryInner {
            events: TransportEvents::new(),
            state: Mutex::new(MemoryState {
                started: false,
                closed: false,
                peer: Weak::new(),
                outbox: None,
                inbox: None,
            }),
            closed_token: CancellationToken::new(),
        }))
    }

    fn connect_peer(
        &self,
        peer: &InMemoryTransport,
        outbox: mpsc::UnboundedSender<JsonRpcMessage>,
    ) {
        let mut state = lock(&self.0.state);
        state.peer = Arc::downgrade(&peer.0);
        state.outbox = Some(outbox);
    }

    /// Exposed so tests can simulate transport-level failures.
    pub fn emit_error(&self, error: McpFailure) {
        self.0.events.emit_error(error);
    }

    fn peer_ready(&self) -> Option<Arc<MemoryInner>> {
        let peer = lock(&self.0.state).peer.upgrade()?;
        let ready = {
            let state = lock(&peer.state);
            state.started && !state.closed
        };
        ready.then_some(peer)
    }
}

impl McpTransport for InMemoryTransport {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let inbox = {
                let mut state = lock(&self.0.state);
                if state.closed {
                    return Err(McpFailure::closed());
                }
                state.started = true;
                state.inbox.take()
            };
            if let Some(mut inbox) = inbox {
                let weak = Arc::downgrade(&self.0);
                let token = self.0.closed_token.clone();
                tokio::spawn(async move {
                    loop {
                        let message = tokio::select! {
                            () = token.cancelled() => break,
                            message = inbox.recv() => message,
                        };
                        let Some(message) = message else { break };
                        let Some(inner) = weak.upgrade() else { break };
                        if lock(&inner.state).closed {
                            break;
                        }
                        inner.events.emit_message(message);
                    }
                });
            }
            Ok(())
        })
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        _options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            {
                let state = lock(&self.0.state);
                if !state.started || state.closed {
                    return Err(McpFailure::closed());
                }
            }
            if self.peer_ready().is_none() {
                return Err(McpFailure::ConnectionClosed(
                    "In-memory MCP peer is not connected".into(),
                ));
            }
            let outbox = lock(&self.0.state).outbox.clone();
            if let Some(outbox) = outbox {
                let _ = outbox.send(message);
            }
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let peer = {
                let mut state = lock(&self.0.state);
                if state.closed {
                    return;
                }
                state.closed = true;
                state.peer.upgrade()
            };
            self.0.closed_token.cancel();
            self.0.events.emit_close();
            if let Some(peer) = peer {
                InMemoryTransport(peer).close().await;
            }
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
}

pub struct InMemoryTransportPair {
    pub client: InMemoryTransport,
    pub server: InMemoryTransport,
}

pub fn create_in_memory_transport_pair() -> InMemoryTransportPair {
    let client = InMemoryTransport::new();
    let server = InMemoryTransport::new();
    let (to_server, server_inbox) = mpsc::unbounded_channel();
    let (to_client, client_inbox) = mpsc::unbounded_channel();
    lock(&client.0.state).inbox = Some(client_inbox);
    lock(&server.0.state).inbox = Some(server_inbox);
    client.connect_peer(&server, to_server);
    server.connect_peer(&client, to_client);
    InMemoryTransportPair { client, server }
}
