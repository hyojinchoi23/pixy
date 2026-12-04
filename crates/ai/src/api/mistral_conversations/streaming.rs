use futures::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::request::derive_tool_call_id;
use crate::{
    api::openai_responses_shared::json_stringify,
    models::calculate_cost,
    types::{
        AssistantContent, AssistantMessageEvent, Model, SharedAssistantMessage, StopReason,
        StreamError, StreamOptions, TextContent, ThinkingContent, ToolCall,
    },
    utils::{
        event_stream::EventSender, http::HttpBody, provider_retry::abortable, sse::SseStream,
        streaming_json::ToolCallArgumentsStream,
    },
};

fn aborted() -> StreamError {
    StreamError::named("AbortError", "This operation was aborted")
}

pub(super) async fn read_text(
    body: Option<HttpBody>,
    signal: Option<&CancellationToken>,
) -> Result<String, StreamError> {
    let mut bytes = Vec::new();
    if let Some(mut body) = body {
        while let Some(chunk) = abortable(signal, body.next())
            .await
            .map_err(|_| aborted())?
        {
            bytes.extend_from_slice(&chunk?);
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Clone, Copy, PartialEq)]
enum Current {
    Text(usize),
    Thinking(usize),
}

struct OpenToolCall {
    key: String,
    content_index: usize,
    arguments: ToolCallArgumentsStream,
}

struct Consumer<'a> {
    model: &'a Model,
    output: &'a SharedAssistantMessage,
    events: &'a EventSender,
    current: Option<Current>,
    tool_calls: Vec<OpenToolCall>,
}

fn cached_prompt_tokens(usage: &Value, prompt_tokens: i64) -> i64 {
    let candidates = [
        &usage["promptTokensDetails"]["cachedTokens"],
        &usage["prompt_tokens_details"]["cached_tokens"],
        &usage["promptTokenDetails"]["cachedTokens"],
        &usage["prompt_token_details"]["cached_tokens"],
        &usage["numCachedTokens"],
        &usage["num_cached_tokens"],
    ];
    let cached = candidates
        .into_iter()
        .find(|value| !value.is_null())
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0);
    prompt_tokens.min((cached as i64).max(0))
}

fn count(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .unwrap_or(0)
}

impl Consumer<'_> {
    fn finish_current(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };
        let partial = self.output.clone();
        let event = match current {
            Current::Text(index) => AssistantMessageEvent::TextEnd {
                content_index: index,
                content: self.output.read(|output| match output.content.get(index) {
                    Some(AssistantContent::Text(block)) => block.text.clone(),
                    _ => String::new(),
                }),
                partial,
            },
            Current::Thinking(index) => AssistantMessageEvent::ThinkingEnd {
                content_index: index,
                content: self.output.read(|output| match output.content.get(index) {
                    Some(AssistantContent::Thinking(block)) => block.thinking.clone(),
                    _ => String::new(),
                }),
                partial,
            },
        };
        self.events.push(event);
    }

    fn push_block(&self, block: AssistantContent) -> usize {
        self.output.update(|output| {
            output.content.push(block);
            output.content.len() - 1
        })
    }

    fn append_text(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let index = match self.current {
            Some(Current::Text(index)) => index,
            _ => {
                self.finish_current();
                let index = self.push_block(AssistantContent::Text(TextContent::from("")));
                self.current = Some(Current::Text(index));
                self.events.push(AssistantMessageEvent::TextStart {
                    content_index: index,
                    partial: self.output.clone(),
                });
                index
            }
        };
        self.output.update(|output| {
            if let Some(AssistantContent::Text(block)) = output.content.get_mut(index) {
                block.text.push_str(delta);
            }
        });
        self.events.push(AssistantMessageEvent::TextDelta {
            content_index: index,
            delta: delta.to_owned(),
            partial: self.output.clone(),
        });
    }

    fn append_thinking(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let index = match self.current {
            Some(Current::Thinking(index)) => index,
            _ => {
                self.finish_current();
                let index = self.push_block(AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                }));
                self.current = Some(Current::Thinking(index));
                self.events.push(AssistantMessageEvent::ThinkingStart {
                    content_index: index,
                    partial: self.output.clone(),
                });
                index
            }
        };
        self.output.update(|output| {
            if let Some(AssistantContent::Thinking(block)) = output.content.get_mut(index) {
                block.thinking.push_str(delta);
            }
        });
        self.events.push(AssistantMessageEvent::ThinkingDelta {
            content_index: index,
            delta: delta.to_owned(),
            partial: self.output.clone(),
        });
    }

    fn usage(&self, usage: &Value) {
        let prompt_tokens = count(&usage["prompt_tokens"]);
        let cached = cached_prompt_tokens(usage, prompt_tokens);
        self.output.update(|output| {
            output.usage.input = (prompt_tokens - cached).max(0);
            output.usage.output = count(&usage["completion_tokens"]);
            output.usage.cache_read = cached;
            output.usage.cache_write = 0;
            let total = count(&usage["total_tokens"]);
            output.usage.total_tokens = if total != 0 {
                total
            } else {
                output.usage.input
                    + output.usage.output
                    + output.usage.cache_read
                    + output.usage.cache_write
            };
            output.usage.cost = calculate_cost(self.model, &output.usage);
        });
    }

    fn content_items(&mut self, content: &Value) {
        let items: Vec<&Value> = match content {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for item in items {
            match item {
                Value::String(text) => self.append_text(text),
                Value::Object(_) => match item["type"].as_str() {
                    Some("thinking") => {
                        let text: String = item["thinking"]
                            .as_array()
                            .map(|parts| {
                                parts
                                    .iter()
                                    .map(|part| part["text"].as_str().unwrap_or(""))
                                    .filter(|text| !text.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.append_thinking(&text);
                    }
                    Some("text") => self.append_text(item["text"].as_str().unwrap_or("")),
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn tool_call(&mut self, call: &Value) -> Result<(), StreamError> {
        self.finish_current();
        let index = call["index"].as_i64();
        let call_id = match call["id"].as_str() {
            Some(id) if !id.is_empty() && id != "null" => id.to_owned(),
            _ => derive_tool_call_id(&format!("toolcall:{}", index.unwrap_or(0)), 0),
        };
        let key = match index {
            Some(index) => format!("i:{index}"),
            None => format!("s:{call_id}"),
        };
        let position = match self.tool_calls.iter().position(|open| open.key == key) {
            Some(position) => position,
            None => {
                if !call["function"].is_object() {
                    return Err(StreamError::named(
                        "TypeError",
                        "Cannot read properties of undefined (reading 'name')",
                    ));
                }
                let content_index = self.push_block(AssistantContent::ToolCall(ToolCall {
                    id: call_id,
                    name: call["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    arguments: serde_json::json!({}),
                    thought_signature: None,
                    namespace: None,
                    arguments_error: None,
                }));
                self.tool_calls.push(OpenToolCall {
                    key,
                    content_index,
                    arguments: ToolCallArgumentsStream::default(),
                });
                self.events.push(AssistantMessageEvent::ToolCallStart {
                    content_index,
                    partial: self.output.clone(),
                });
                self.tool_calls.len() - 1
            }
        };
        if !call["function"].is_object() {
            return Err(StreamError::named(
                "TypeError",
                "Cannot read properties of undefined (reading 'arguments')",
            ));
        }
        let arguments = &call["function"]["arguments"];
        let delta = match arguments {
            Value::String(text) => text.clone(),
            Value::Null | Value::Bool(false) => "{}".to_owned(),
            other => json_stringify(other),
        };
        let open = &mut self.tool_calls[position];
        let preview = open.arguments.append_changed(&delta);
        let content_index = open.content_index;
        if let Some(preview) = preview {
            self.output.update(|output| {
                if let Some(AssistantContent::ToolCall(block)) =
                    output.content.get_mut(content_index)
                {
                    block.arguments = preview;
                }
            });
        }
        self.events.push(AssistantMessageEvent::ToolCallDelta {
            content_index,
            delta,
            partial: self.output.clone(),
        });
        Ok(())
    }

    fn chunk(&mut self, chunk: &Value) -> Result<(), StreamError> {
        if let Some(id) = chunk["id"].as_str() {
            self.output.update(|output| {
                if output.response_id.as_deref().is_none_or(str::is_empty) {
                    output.response_id = Some(id.to_owned());
                }
            });
        }
        if chunk.get("usage").is_some_and(|usage| !usage.is_null()) {
            self.usage(&chunk["usage"]);
        }
        let Some(choice) = chunk["choices"]
            .as_array()
            .and_then(|choices| choices.first())
        else {
            return Ok(());
        };
        if let Some(reason) = choice["finish_reason"]
            .as_str()
            .filter(|reason| !reason.is_empty())
        {
            self.output.update(|output| {
                output.raw_stop_reason = Some(reason.to_owned());
                match reason {
                    "stop" => output.stop_reason = StopReason::Stop,
                    "length" | "model_length" => output.stop_reason = StopReason::Length,
                    "tool_calls" => output.stop_reason = StopReason::ToolUse,
                    other => {
                        output.stop_reason = StopReason::Error;
                        output.set_error(
                            StreamError::new(format!("Provider stopped with: {other}"))
                                .with_provider_stop(other, &["error", "malformed_response"]),
                        );
                    }
                }
            });
        }
        let delta = &choice["delta"];
        if !delta["content"].is_null() {
            self.content_items(&delta["content"]);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                self.tool_call(call)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self) {
        self.finish_current();
        for open in std::mem::take(&mut self.tool_calls) {
            let (arguments, error) = open.arguments.finish();
            let block = self.output.update(|output| {
                let Some(AssistantContent::ToolCall(block)) =
                    output.content.get_mut(open.content_index)
                else {
                    return None;
                };
                block.arguments = arguments;
                block.arguments_error = error;
                Some(AssistantContent::ToolCall(block.clone()))
            });
            if let Some(tool_call) = block {
                self.events.push(AssistantMessageEvent::ToolCallEnd {
                    content_index: open.content_index,
                    tool_call,
                    partial: self.output.clone(),
                });
            }
        }
    }
}

pub(super) async fn consume(
    model: &Model,
    output: &SharedAssistantMessage,
    events: &EventSender,
    body: HttpBody,
    options: &StreamOptions,
) -> Result<(), StreamError> {
    let signal = options.signal.as_ref();
    let mut sse = SseStream::new(body);
    let mut consumer = Consumer {
        model,
        output,
        events,
        current: None,
        tool_calls: Vec::new(),
    };
    loop {
        let event = abortable(signal, sse.next_raw())
            .await
            .map_err(|_| aborted())??;
        let Some(event) = event else { break };
        let data = event.data.trim();
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            break;
        }
        let chunk: Value = serde_json::from_str(data).map_err(|error| {
            StreamError::named("SyntaxError", format!("Unexpected token in JSON: {error}"))
        })?;
        if !chunk.is_object() || !chunk["choices"].is_array() {
            return Err(StreamError::new("Invalid Mistral streaming event"));
        }
        if let Some(hooks) = &options.hooks {
            hooks.on_provider_stream_event(&chunk, model).await?;
        }
        consumer.chunk(&chunk)?;
    }
    consumer.finish();
    Ok(())
}
