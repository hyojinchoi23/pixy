use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;

use super::lines::{JsonRpcLineReader, JsonRpcLineReaderOptions, StderrTail};
use super::transport::{
    McpTransport, McpTransportCloseListener, McpTransportErrorListener,
    McpTransportMessageListener, McpTransportSendOptions, TransportEvents,
};
use crate::abort::Dispose;
use crate::protocol::jsonrpc::{JsonRpcMessage, McpFailure};

const DEFAULT_CLOSE_TIMEOUT_MS: u64 = 2_000;

/// A running program's stdio, as a process runner provides it.
pub trait McpPipe: Send + Sync {
    fn write(&self, data: &[u8]);
    fn close_stdin(&self);
    /// Kill the program (and what it started). The pipe owns cleaning up what the program started.
    fn close(&self);
    /// Settles when the program has ended, whatever the reason; it must also settle after `close()`.
    /// May be called again; every future settles with the same outcome.
    fn exited(&self) -> BoxFuture<'static, Result<(), McpFailure>>;
}

pub type PipeChunkHandler = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// Handlers `PipeTransportOptions::open` connects to the program's output.
#[derive(Clone)]
pub struct McpPipeHandlers {
    pub on_stdout: PipeChunkHandler,
    pub on_stderr: PipeChunkHandler,
}

pub type PipeOpen = Arc<
    dyn Fn(McpPipeHandlers) -> BoxFuture<'static, Result<Arc<dyn McpPipe>, McpFailure>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct PipeTransportOptions {
    /// Start the program; the handlers receive its output from then on.
    pub open: PipeOpen,
    pub max_message_bytes: Option<usize>,
    pub max_stderr_bytes: Option<usize>,
    pub on_stderr: Option<Arc<dyn Fn(String) + Send + Sync>>,
    /// After closing stdin, how long the program may take to exit before `close()` kills it. Default 2000.
    pub close_timeout_ms: Option<u64>,
}

impl PipeTransportOptions {
    pub fn new(open: PipeOpen) -> Self {
        Self {
            open,
            max_message_bytes: None,
            max_stderr_bytes: None,
            on_stderr: None,
            close_timeout_ms: None,
        }
    }
}

struct PipeState {
    pipe: Option<Arc<dyn McpPipe>>,
    started: bool,
    closed: bool,
    ended: bool,
}

struct PipeInner {
    options: PipeTransportOptions,
    events: TransportEvents,
    lines: Arc<Mutex<JsonRpcLineReader>>,
    stderr: StderrTail,
    state: Mutex<PipeState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// MCP's stdio transport over a program that something else runs, for example on another machine.
/// The transport closes when the program ends; a failed `exited` that `close()` did not cause is reported as an
/// error first.
#[derive(Clone)]
pub struct PipeTransport(Arc<PipeInner>);

impl PipeTransport {
    pub fn new(options: PipeTransportOptions) -> Self {
        let events = TransportEvents::new();
        let reader = JsonRpcLineReader::new(JsonRpcLineReaderOptions {
            max_message_bytes: options.max_message_bytes,
            max_stderr_bytes: options.max_stderr_bytes,
            on_stderr: options.on_stderr.clone(),
            on_message: {
                let events = events.clone();
                Box::new(move |message| events.emit_message(message))
            },
            on_error: {
                let events = events.clone();
                Box::new(move |error| events.emit_error(error))
            },
        });
        let stderr = reader.stderr_tail();
        Self(Arc::new(PipeInner {
            options,
            events,
            lines: Arc::new(Mutex::new(reader)),
            stderr,
            state: Mutex::new(PipeState {
                pipe: None,
                started: false,
                closed: false,
                ended: false,
            }),
        }))
    }

    /// The last `max_stderr_bytes` (default 64 KiB) of the program's stderr.
    pub fn stderr(&self) -> String {
        self.0.stderr.text()
    }

    pub fn options(&self) -> &PipeTransportOptions {
        &self.0.options
    }
}

impl PipeInner {
    fn exit(&self) {
        lock(&self.state).ended = true;
        lock(&self.lines).end();
        self.events.emit_close();
    }

    fn fail(&self, error: McpFailure) {
        if !lock(&self.state).closed {
            self.events.emit_error(error);
        }
        self.exit();
    }
}

impl McpTransport for PipeTransport {
    fn start(&self) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            {
                let mut state = lock(&self.0.state);
                if state.started {
                    return Err(McpFailure::other("MCP pipe transport already started"));
                }
                if state.closed {
                    return Err(McpFailure::closed());
                }
                state.started = true;
            }
            let handlers = McpPipeHandlers {
                on_stdout: {
                    let lines = self.0.lines.clone();
                    Arc::new(move |bytes| lock(&lines).read_stdout(bytes))
                },
                on_stderr: {
                    let lines = self.0.lines.clone();
                    Arc::new(move |bytes| lock(&lines).read_stderr(bytes))
                },
            };
            let pipe = (self.0.options.open)(handlers).await?;
            let closed = lock(&self.0.state).closed;
            if closed {
                pipe.close();
                return Err(McpFailure::closed());
            }
            lock(&self.0.state).pipe = Some(pipe.clone());
            let inner = self.0.clone();
            let exited = pipe.exited();
            tokio::spawn(async move {
                match exited.await {
                    Ok(()) => inner.exit(),
                    Err(error) => inner.fail(error),
                }
            });
            Ok(())
        })
    }

    fn send(
        &self,
        message: JsonRpcMessage,
        _options: McpTransportSendOptions,
    ) -> BoxFuture<'_, Result<(), McpFailure>> {
        Box::pin(async move {
            let pipe = {
                let state = lock(&self.0.state);
                if state.closed || state.ended {
                    return Err(McpFailure::closed());
                }
                state.pipe.clone().ok_or_else(McpFailure::closed)?
            };
            pipe.write(format!("{}\n", message.to_json()).as_bytes());
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let pipe = {
                let mut state = lock(&self.0.state);
                if state.closed {
                    return;
                }
                state.closed = true;
                match state.pipe.clone() {
                    Some(pipe) => {
                        if state.ended {
                            return;
                        }
                        pipe
                    }
                    None => {
                        drop(state);
                        self.0.events.emit_close();
                        return;
                    }
                }
            };
            pipe.close_stdin();
            let timeout = Duration::from_millis(
                self.0
                    .options
                    .close_timeout_ms
                    .unwrap_or(DEFAULT_CLOSE_TIMEOUT_MS),
            );
            let exited_in_time = tokio::time::timeout(timeout, pipe.exited()).await.is_ok();
            if exited_in_time {
                return;
            }
            pipe.close();
            let _ = pipe.exited().await;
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
