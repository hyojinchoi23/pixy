use std::io;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::utils::json::stringify_compact;

const READ_CHUNK_BYTES: usize = 8192;

/// Serialize a single strict JSONL record.
///
/// Framing is LF-only. Payload strings may contain other Unicode separators such as U+2028 and
/// U+2029. Clients must split records on `\n` only.
pub fn serialize_json_line(value: &Value) -> serde_json::Result<String> {
    Ok(format!("{}\n", stringify_compact(value)?))
}

/// LF-only JSONL framing over byte chunks. Unicode line separators that are valid inside JSON
/// strings never split a record, and a trailing `\r` is removed from each record.
#[derive(Debug, Default)]
pub struct JsonlLineReader {
    pending: Vec<u8>,
    buffer: String,
}

fn emit_line(line: &str) -> String {
    line.strip_suffix('\r').unwrap_or(line).to_owned()
}

impl JsonlLineReader {
    pub fn new() -> Self {
        Self::default()
    }

    fn decode(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut text = String::new();
        let mut offset = 0;
        loop {
            match std::str::from_utf8(&self.pending[offset..]) {
                Ok(valid) => {
                    text.push_str(valid);
                    offset = self.pending.len();
                    break;
                }
                Err(error) => {
                    let valid_end = offset + error.valid_up_to();
                    text.push_str(
                        std::str::from_utf8(&self.pending[offset..valid_end]).unwrap_or_default(),
                    );
                    match error.error_len() {
                        Some(length) => {
                            text.push('\u{fffd}');
                            offset = valid_end + length;
                        }
                        None => {
                            offset = valid_end;
                            break;
                        }
                    }
                }
            }
        }
        self.pending.drain(..offset);
        text
    }

    /// Adds a chunk and returns the records it completed. A record that arrives over several
    /// chunks is not rescanned for each chunk.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let text = self.decode(chunk);
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(found) = text[start..].find('\n') {
            let end = start + found;
            let line = std::mem::take(&mut self.buffer) + &text[start..end];
            start = end + 1;
            lines.push(emit_line(&line));
        }
        self.buffer.push_str(&text[start..]);
        lines
    }

    /// Ends the input and returns the final record when it has no trailing LF.
    pub fn finish(&mut self) -> Option<String> {
        let mut line = std::mem::take(&mut self.buffer);
        if !self.pending.is_empty() {
            self.pending.clear();
            line.push('\u{fffd}');
        }
        (!line.is_empty()).then(|| emit_line(&line))
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum JsonlEvent {
    Line(String),
    End(Option<String>),
}

/// Reads LF-framed records from an async byte stream.
pub struct JsonlLines<R> {
    reader: R,
    parser: JsonlLineReader,
    ready: std::collections::VecDeque<String>,
    ended: bool,
}

impl<R: AsyncRead + Unpin> JsonlLines<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            parser: JsonlLineReader::new(),
            ready: Default::default(),
            ended: false,
        }
    }

    /// The next record, or `End` once the stream is closed. A read error closes the stream.
    pub async fn next_event(&mut self) -> JsonlEvent {
        let mut chunk = [0_u8; READ_CHUNK_BYTES];
        loop {
            if let Some(line) = self.ready.pop_front() {
                return JsonlEvent::Line(line);
            }
            if self.ended {
                return JsonlEvent::End(None);
            }
            match self.reader.read(&mut chunk).await {
                Ok(0) => {
                    self.ended = true;
                    return JsonlEvent::End(self.parser.finish());
                }
                Ok(read) => self.ready.extend(self.parser.push(&chunk[..read])),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.ended = true;
                    return JsonlEvent::End(self.parser.finish());
                }
            }
        }
    }
}
