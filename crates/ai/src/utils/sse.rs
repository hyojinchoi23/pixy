use bytes::{Buf, Bytes};
use futures::StreamExt;
use serde_json::{Value, json};

use crate::types::StreamError;

use super::{error_body::api_error, http::HttpBody};

pub(crate) struct ServerSentEvent {
    pub event: String,
    pub data: String,
    pub raw: Vec<String>,
}

pub(crate) struct SseStream {
    body: HttpBody,
    chunk: Bytes,
    line: Vec<u8>,
    data: Vec<String>,
    event: Option<String>,
    skip_lf: bool,
    first_line: bool,
    done: bool,
    codex: bool,
    raw: Option<Vec<String>>,
}

impl SseStream {
    pub(crate) fn new(body: HttpBody) -> Self {
        Self {
            body,
            chunk: Bytes::new(),
            line: Vec::new(),
            data: Vec::new(),
            event: None,
            skip_lf: false,
            first_line: true,
            done: false,
            codex: false,
            raw: None,
        }
    }

    pub(crate) fn codex(body: HttpBody) -> Self {
        Self {
            codex: true,
            ..Self::new(body)
        }
    }

    pub(crate) fn with_raw_lines(body: HttpBody) -> Self {
        Self {
            raw: Some(Vec::new()),
            ..Self::new(body)
        }
    }

    pub(crate) async fn next(&mut self) -> Result<Option<Value>, StreamError> {
        while let Some(event) = self.next_raw().await? {
            if let Some(value) = self.parse_event(event)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    pub(crate) async fn next_raw(&mut self) -> Result<Option<ServerSentEvent>, StreamError> {
        while !self.done {
            if self.chunk.is_empty() {
                if let Some(chunk) = self.body.next().await {
                    self.chunk = chunk?;
                    continue;
                }
                if !self.line.is_empty() {
                    self.consume_line();
                }
                self.done = true;
                return Ok(self.take_event());
            }

            if std::mem::take(&mut self.skip_lf) && self.chunk.first() == Some(&b'\n') {
                self.chunk.advance(1);
            }
            let delimiter = self
                .chunk
                .iter()
                .position(|&byte| matches!(byte, b'\r' | b'\n'));
            let Some(length) = delimiter else {
                self.line.extend_from_slice(&self.chunk);
                self.chunk.clear();
                continue;
            };

            self.line.extend_from_slice(&self.chunk[..length]);
            self.skip_lf = self.chunk[length] == b'\r';
            self.chunk.advance(length + 1);
            if self.line.is_empty() {
                if let Some(event) = self.take_event() {
                    return Ok(Some(event));
                }
            } else {
                self.consume_line();
            }
        }
        Ok(None)
    }

    fn consume_line(&mut self) {
        let line = String::from_utf8_lossy(&self.line);
        let line = if std::mem::take(&mut self.first_line) {
            line.strip_prefix('\u{feff}').unwrap_or(&line)
        } else {
            &line
        };
        if let Some(raw) = &mut self.raw {
            raw.push(line.to_owned());
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {}
        }
        self.line.clear();
    }

    fn take_event(&mut self) -> Option<ServerSentEvent> {
        let event = self.event.take().unwrap_or_default();
        let raw = self.raw.as_mut().map(std::mem::take).unwrap_or_default();
        if event.is_empty() && self.data.is_empty() {
            return None;
        }
        let data = self.data.join("\n");
        self.data.clear();
        Some(ServerSentEvent { event, data, raw })
    }

    fn parse_event(&mut self, message: ServerSentEvent) -> Result<Option<Value>, StreamError> {
        let ServerSentEvent {
            event, data: text, ..
        } = message;
        if self.codex {
            let data = text.trim();
            return if data.is_empty() || data == "[DONE]" {
                Ok(None)
            } else {
                serde_json::from_str(data)
                    .map(Some)
                    .map_err(|error| StreamError::new(format!("Invalid Codex SSE JSON: {error}")))
            };
        }
        if text == "[DONE]" {
            self.done = true;
            return Ok(None);
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            StreamError::named(
                "SyntaxError",
                "Error reading response: malformed server-sent event JSON.",
            )
        })?;
        if event.starts_with("thread.") {
            return Ok(Some(json!({ "event": event, "data": value })));
        }
        if event == "error" {
            let error = value
                .get("error")
                .filter(|value| !value.is_null())
                .unwrap_or(&value);
            return Err(api_error(None, error, "", None));
        }
        if let Some(error) = value.get("error").filter(|value| {
            !value.is_null() && *value != false && *value != "" && value.as_f64() != Some(0.0)
        }) {
            return Err(api_error(None, error, "", None));
        }
        Ok(Some(value))
    }
}
