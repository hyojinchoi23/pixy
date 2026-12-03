use std::sync::{Arc, Mutex, MutexGuard};

use super::transport::DEFAULT_MAX_MESSAGE_BYTES;
use crate::js::js_trim;
use crate::protocol::jsonrpc::{JsonRpcMessage, McpFailure, parse_json_rpc_message};

const DEFAULT_MAX_STDERR_BYTES: usize = 64 * 1024;

pub struct JsonRpcLineReaderOptions {
    pub max_message_bytes: Option<usize>,
    pub max_stderr_bytes: Option<usize>,
    /// Every stderr chunk, decoded as UTF-8.
    pub on_stderr: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_message: Box<dyn Fn(JsonRpcMessage) + Send + Sync>,
    pub on_error: Box<dyn Fn(McpFailure) + Send + Sync>,
}

/// The last bytes of a program's stderr, readable without holding the stdout reader.
#[derive(Clone, Default)]
pub struct StderrTail(Arc<Mutex<Vec<u8>>>);

impl StderrTail {
    fn lock(&self) -> MutexGuard<'_, Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.lock()).into_owned()
    }
}

/// Reads a program's output as MCP's stdio framing: newline-delimited JSON-RPC messages on stdout, and a bounded
/// tail of stderr for diagnostics.
pub struct JsonRpcLineReader {
    options: JsonRpcLineReaderOptions,
    stdout_pending: Vec<u8>,
    stderr: StderrTail,
}

impl JsonRpcLineReader {
    pub fn new(options: JsonRpcLineReaderOptions) -> Self {
        Self {
            options,
            stdout_pending: Vec::new(),
            stderr: StderrTail::default(),
        }
    }

    /// The last `max_stderr_bytes` of stderr.
    pub fn stderr(&self) -> String {
        self.stderr.text()
    }

    pub fn stderr_tail(&self) -> StderrTail {
        self.stderr.clone()
    }

    /// Takes the next stdout bytes and reports every complete message, or the error parsing it. Bytes of an
    /// incomplete message are kept and joined once when its newline arrives, so a large message that
    /// arrives in many chunks is copied and scanned only once.
    pub fn read_stdout(&mut self, chunk: &[u8]) {
        let max_message_bytes = self
            .options
            .max_message_bytes
            .unwrap_or(DEFAULT_MAX_MESSAGE_BYTES);
        let mut start = 0;
        loop {
            let Some(offset) = chunk[start..].iter().position(|byte| *byte == b'\n') else {
                if start < chunk.len() {
                    self.stdout_pending.extend_from_slice(&chunk[start..]);
                }
                if self.stdout_pending.len() > max_message_bytes {
                    self.stdout_pending.clear();
                    (self.options.on_error)(McpFailure::other(format!(
                        "MCP stdio message exceeds {max_message_bytes} bytes"
                    )));
                }
                return;
            };
            let newline = start + offset;
            let mut line = std::mem::take(&mut self.stdout_pending);
            line.extend_from_slice(&chunk[start..newline]);
            start = newline + 1;
            if line.len() > max_message_bytes {
                (self.options.on_error)(McpFailure::other(format!(
                    "MCP stdio message exceeds {max_message_bytes} bytes"
                )));
                continue;
            }
            let decoded = String::from_utf8_lossy(&line);
            let text = decoded.strip_suffix('\r').unwrap_or(&decoded);
            if js_trim(text).is_empty() {
                continue;
            }
            match serde_json::from_str(text)
                .map_err(|error| McpFailure::other(error.to_string()))
                .and_then(parse_json_rpc_message)
            {
                Ok(message) => (self.options.on_message)(message),
                Err(error) => (self.options.on_error)(error),
            }
        }
    }

    /// Takes the next stderr bytes into the tail and passes them to `on_stderr`.
    pub fn read_stderr(&mut self, chunk: &[u8]) {
        let max_stderr_bytes = self
            .options
            .max_stderr_bytes
            .unwrap_or(DEFAULT_MAX_STDERR_BYTES);
        {
            let mut tail = self.stderr.lock();
            tail.extend_from_slice(chunk);
            if tail.len() > max_stderr_bytes {
                let excess = tail.len() - max_stderr_bytes;
                tail.drain(..excess);
            }
        }
        if let Some(on_stderr) = &self.options.on_stderr {
            on_stderr(String::from_utf8_lossy(chunk).into_owned());
        }
    }

    /// Ends stdout: a message without its newline is reported as an error and dropped.
    pub fn end(&mut self) {
        let pending = std::mem::take(&mut self.stdout_pending);
        if !js_trim(&String::from_utf8_lossy(&pending)).is_empty() {
            (self.options.on_error)(McpFailure::other(
                "MCP stdio server closed with an incomplete JSON-RPC message",
            ));
        }
    }
}
