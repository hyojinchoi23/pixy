use std::{collections::HashMap, sync::Arc};

use futures::StreamExt;
use pixy_ai::{
    types::{
        AssistantContent, AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream,
        Model, SharedAssistantMessage, SimpleStreamOptions, StopReason, StreamError, TextContent,
        ThinkingContent, ToolCall, TranscriptContext, Usage,
    },
    utils::{
        ToolCallArgumentsPreview,
        event_stream::{EventSender, now_ms},
        http::{Fetch, HttpRequest, fetch_for_options},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::CancellationToken;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ProxyAssistantMessageEvent {
    Start,
    TextStart {
        content_index: usize,
    },
    TextDelta {
        content_index: usize,
        delta: String,
    },
    TextEnd {
        content_index: usize,
        content_signature: Option<String>,
    },
    ThinkingStart {
        content_index: usize,
    },
    ThinkingDelta {
        content_index: usize,
        delta: String,
    },
    ThinkingEnd {
        content_index: usize,
        content_signature: Option<String>,
    },
    #[serde(rename = "toolcall_start")]
    ToolCallStart {
        content_index: usize,
        id: String,
        tool_name: String,
    },
    #[serde(rename = "toolcall_delta")]
    ToolCallDelta {
        content_index: usize,
        delta: String,
    },
    #[serde(rename = "toolcall_end")]
    ToolCallEnd {
        content_index: usize,
        tool_call: AssistantContent,
    },
    Done {
        reason: StopReason,
        usage: Usage,
        provider_thinking_level: Option<String>,
    },
    Error {
        reason: StopReason,
        error_message: Option<String>,
        usage: Usage,
        provider_thinking_level: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Default)]
pub struct ProxyStreamOptions {
    pub options: SimpleStreamOptions,
    pub auth_token: String,
    pub proxy_url: String,
    pub disable_continuation: Option<bool>,
    pub metadata: Option<Value>,
}

impl ProxyStreamOptions {
    fn request(
        &self,
        model: &Model,
        context: &TranscriptContext,
    ) -> Result<HttpRequest, StreamError> {
        let options = &self.options;
        let stream = &options.stream;
        let mut fields = Map::new();
        insert_option(&mut fields, "temperature", stream.temperature)?;
        if !stream.sampling_params.is_empty() {
            insert_option(&mut fields, "samplingParams", Some(&stream.sampling_params))?;
        }
        insert_option(&mut fields, "maxTokens", stream.max_tokens)?;
        insert_option(&mut fields, "reasoning", options.reasoning)?;
        insert_option(&mut fields, "cacheRetention", stream.cache_retention)?;
        insert_option(&mut fields, "sessionId", stream.session_id.as_ref())?;
        insert_option(
            &mut fields,
            "disableContinuation",
            self.disable_continuation,
        )?;
        if !stream.headers.is_empty() {
            insert_option(&mut fields, "headers", Some(&stream.headers))?;
        }
        insert_option(&mut fields, "metadata", self.metadata.as_ref())?;
        insert_option(&mut fields, "transport", stream.transport.as_ref())?;
        if !options.thinking_budgets.is_empty() {
            insert_option(
                &mut fields,
                "thinkingBudgets",
                Some(&options.thinking_budgets),
            )?;
        }
        insert_option(&mut fields, "maxRetryDelayMs", stream.max_retry_delay_ms)?;
        Ok(HttpRequest {
            method: "POST".into(),
            url: format!("{}/api/stream", self.proxy_url),
            headers: [
                (
                    "Authorization".into(),
                    format!("Bearer {}", self.auth_token),
                ),
                ("Content-Type".into(), "application/json".into()),
            ]
            .into(),
            body: json!({ "model": model, "context": context, "options": fields }),
            body_bytes: None,
        })
    }
}

fn insert_option(
    fields: &mut Map<String, Value>,
    name: &str,
    value: Option<impl Serialize>,
) -> Result<(), StreamError> {
    if let Some(value) = value {
        fields.insert(
            name.into(),
            serde_json::to_value(value).map_err(json_error)?,
        );
    }
    Ok(())
}

fn json_error(error: serde_json::Error) -> StreamError {
    StreamError::new(error.to_string())
}

pub fn stream_proxy(
    model: Arc<Model>,
    context: TranscriptContext,
    options: ProxyStreamOptions,
) -> AssistantMessageEventStream {
    let (sender, stream) = AssistantMessageEventStream::channel();
    tokio::spawn(async move {
        let partial = SharedAssistantMessage::new(AssistantMessage {
            content: Vec::new(),
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::Pending,
            timestamp: now_ms(),
            response_model: None,
            response_id: None,
            raw_stop_reason: None,
            error_message: None,
            error_info: None,
            duration_ms: None,
            metadata: Map::new(),
        });
        let signal = options.options.stream.signal.clone();
        let mut response = ProxyResponse {
            partial,
            pending_line: Vec::new(),
            first_line: true,
            tools: HashMap::new(),
        };
        let result = tokio::select! {
            biased;
            () = cancel(&signal) => Err(StreamError::new("Request aborted by user")),
            result = response.read(&model, &context, &options, &sender) => result,
        };
        let terminal = match result {
            Ok(event) => event,
            Err(error) => {
                let reason = if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                response.partial.update(|message| {
                    message.stop_reason = reason;
                    message.error_message = Some(error.message);
                });
                AssistantMessageEvent::Error {
                    reason,
                    error: response.partial.clone(),
                }
            }
        };
        sender.finish(terminal, response.partial);
    });
    stream
}

async fn cancel(signal: &Option<CancellationToken>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

struct ProxyResponse {
    partial: SharedAssistantMessage,
    pending_line: Vec<u8>,
    first_line: bool,
    tools: HashMap<usize, ToolCallArgumentsPreview>,
}

impl ProxyResponse {
    async fn read(
        &mut self,
        model: &Model,
        context: &TranscriptContext,
        options: &ProxyStreamOptions,
        sender: &EventSender,
    ) -> Result<AssistantMessageEvent, StreamError> {
        let request = options.request(model, context)?;
        let default_fetch;
        let fetch = match &options.options.stream.fetch {
            Some(fetch) => fetch.as_ref(),
            None => {
                default_fetch = fetch_for_options(&options.options.stream)?;
                &default_fetch as &dyn Fetch
            }
        };
        let response = fetch.fetch(&request).await?;
        let status = response.info.status;
        if !(200..300).contains(&status) {
            let mut error_body = Vec::new();
            if let Some(mut body) = response.body {
                while let Some(Ok(chunk)) = body.next().await {
                    error_body.extend_from_slice(&chunk);
                }
            }
            let error = serde_json::from_slice::<Value>(&error_body).ok();
            if let Some(message) = error
                .as_ref()
                .and_then(|body| body["error"].as_str())
                .filter(|message| !message.is_empty())
            {
                return Err(StreamError::new(format!("Proxy error: {message}")));
            }
            let reason = reqwest::StatusCode::from_u16(status)
                .ok()
                .and_then(|status| status.canonical_reason())
                .unwrap_or_default();
            return Err(StreamError::new(format!("Proxy error: {status} {reason}")));
        }
        let mut body = response
            .body
            .ok_or_else(|| StreamError::new("Proxy response has no body"))?;
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            let mut lines = chunk.split_inclusive(|byte| *byte == b'\n');
            for line in &mut lines {
                self.pending_line.extend_from_slice(line);
                if line.ends_with(b"\n")
                    && let Some(event) = self.process_line(sender)?
                {
                    return Ok(event);
                }
            }
            tokio::task::yield_now().await;
        }
        if !self.pending_line.is_empty()
            && let Some(event) = self.process_line(sender)?
        {
            return Ok(event);
        }
        Err(StreamError::new(
            "Connection closed by proxy server before the response completed",
        ))
    }

    fn process_line(
        &mut self,
        sender: &EventSender,
    ) -> Result<Option<AssistantMessageEvent>, StreamError> {
        let line = String::from_utf8_lossy(&self.pending_line);
        let line = if std::mem::take(&mut self.first_line) {
            line.strip_prefix('\u{feff}').unwrap_or(&line)
        } else {
            &line
        };
        let wire = line
            .strip_prefix("data: ")
            .map(str::trim)
            .filter(|data| !data.is_empty())
            .map(serde_json::from_str::<ProxyAssistantMessageEvent>)
            .transpose()
            .map_err(json_error)?;
        self.pending_line.clear();
        match wire
            .map(|event| self.process_event(event))
            .transpose()?
            .flatten()
        {
            Some(
                event @ (AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. }),
            ) => Ok(Some(event)),
            Some(event) => {
                sender.push(event);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    fn process_event(
        &mut self,
        wire: ProxyAssistantMessageEvent,
    ) -> Result<Option<AssistantMessageEvent>, StreamError> {
        use AssistantMessageEvent as Event;
        use ProxyAssistantMessageEvent as Wire;
        let partial = self.partial.clone();
        let event = match wire {
            Wire::Start => Event::Start { partial },
            Wire::TextStart { content_index } => {
                self.start_block(content_index, AssistantContent::Text(TextContent::from("")))?;
                Event::TextStart {
                    content_index,
                    partial,
                }
            }
            Wire::TextDelta {
                content_index,
                delta,
            } => {
                partial.update(|message| match message.content.get_mut(content_index) {
                    Some(AssistantContent::Text(content)) => {
                        content.text.push_str(&delta);
                        Ok(())
                    }
                    _ => Err(StreamError::new("Received text_delta for non-text content")),
                })?;
                Event::TextDelta {
                    content_index,
                    delta,
                    partial,
                }
            }
            Wire::TextEnd {
                content_index,
                content_signature,
            } => {
                let content =
                    partial.update(|message| match message.content.get_mut(content_index) {
                        Some(AssistantContent::Text(content)) => {
                            content.text_signature = content_signature;
                            Ok(content.text.clone())
                        }
                        _ => Err(StreamError::new("Received text_end for non-text content")),
                    })?;
                Event::TextEnd {
                    content_index,
                    content,
                    partial,
                }
            }
            Wire::ThinkingStart { content_index } => {
                self.start_block(
                    content_index,
                    AssistantContent::Thinking(ThinkingContent {
                        thinking: String::new(),
                        thinking_signature: None,
                        redacted: None,
                    }),
                )?;
                Event::ThinkingStart {
                    content_index,
                    partial,
                }
            }
            Wire::ThinkingDelta {
                content_index,
                delta,
            } => {
                partial.update(|message| match message.content.get_mut(content_index) {
                    Some(AssistantContent::Thinking(content)) => {
                        content.thinking.push_str(&delta);
                        Ok(())
                    }
                    _ => Err(StreamError::new(
                        "Received thinking_delta for non-thinking content",
                    )),
                })?;
                Event::ThinkingDelta {
                    content_index,
                    delta,
                    partial,
                }
            }
            Wire::ThinkingEnd {
                content_index,
                content_signature,
            } => {
                let content =
                    partial.update(|message| match message.content.get_mut(content_index) {
                        Some(AssistantContent::Thinking(content)) => {
                            content.thinking_signature = content_signature;
                            Ok(content.thinking.clone())
                        }
                        _ => Err(StreamError::new(
                            "Received thinking_end for non-thinking content",
                        )),
                    })?;
                Event::ThinkingEnd {
                    content_index,
                    content,
                    partial,
                }
            }
            Wire::ToolCallStart {
                content_index,
                id,
                tool_name,
            } => {
                self.start_block(
                    content_index,
                    AssistantContent::ToolCall(ToolCall {
                        id,
                        name: tool_name,
                        arguments: json!({}),
                        thought_signature: None,
                        namespace: None,
                        arguments_error: None,
                    }),
                )?;
                self.tools
                    .insert(content_index, ToolCallArgumentsPreview::default());
                Event::ToolCallStart {
                    content_index,
                    partial,
                }
            }
            Wire::ToolCallDelta {
                content_index,
                delta,
            } => {
                partial.update(|message| {
                    match (
                        message.content.get_mut(content_index),
                        self.tools.get_mut(&content_index),
                    ) {
                        (Some(AssistantContent::ToolCall(content)), Some(args)) => {
                            args.append_to(&delta, &mut content.arguments);
                            Ok(())
                        }
                        _ => Err(StreamError::new(
                            "Received toolcall_delta for non-toolCall content",
                        )),
                    }
                })?;
                Event::ToolCallDelta {
                    content_index,
                    delta,
                    partial,
                }
            }
            Wire::ToolCallEnd {
                content_index,
                tool_call,
            } => {
                let updated = partial.update(|message| {
                    if let Some(content @ AssistantContent::ToolCall(_)) =
                        message.content.get_mut(content_index)
                    {
                        *content = tool_call.clone();
                        true
                    } else {
                        false
                    }
                });
                if !updated {
                    return Ok(None);
                }
                self.tools.remove(&content_index);
                Event::ToolCallEnd {
                    content_index,
                    tool_call,
                    partial,
                }
            }
            Wire::Done {
                reason,
                usage,
                provider_thinking_level,
            } => {
                self.terminal(reason, usage, provider_thinking_level);
                Event::Done {
                    reason,
                    message: partial,
                }
            }
            Wire::Error {
                reason,
                error_message,
                usage,
                provider_thinking_level,
            } => {
                self.terminal(reason, usage, provider_thinking_level);
                partial.update(|message| message.error_message = error_message);
                Event::Error {
                    reason,
                    error: partial,
                }
            }
            Wire::Unknown => return Ok(None),
        };
        Ok(Some(event))
    }

    fn start_block(&self, index: usize, block: AssistantContent) -> Result<(), StreamError> {
        self.partial.update(|message| {
            if index == message.content.len() {
                message.content.push(block);
            } else if let Some(slot) = message.content.get_mut(index) {
                *slot = block;
            } else {
                return Err(StreamError::new(format!(
                    "Received proxy content index {index} before earlier blocks"
                )));
            }
            Ok(())
        })
    }

    fn terminal(&self, reason: StopReason, usage: Usage, level: Option<String>) {
        self.partial.update(|message| {
            message.stop_reason = reason;
            message.usage = usage;
            if let Some(level) = level {
                message
                    .metadata
                    .insert("providerThinkingLevel".into(), Value::String(level));
            }
        });
    }
}
