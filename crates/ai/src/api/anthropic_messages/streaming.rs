use std::{collections::HashMap, sync::Arc};

use serde_json::{Value, json};

use crate::{
    api::openai_responses_shared::append_diagnostic,
    models::calculate_cost,
    types::{
        AssistantContent, AssistantMessageEvent, Model, SharedAssistantMessage, StopReason,
        StreamError, StreamErrorKind, StreamOptions, TextContent, ThinkingContent, Tool, ToolCall,
    },
    utils::{
        event_stream::{EventSender, now_ms},
        http::HttpBody,
        json_parse::{format_json_error, parse_json_with_repair, parse_tool_call_arguments},
        openrouter_cost::{apply_openrouter_reported_cost, is_openrouter_model},
        provider_retry::abortable,
        sse::SseStream,
        streaming_json::ToolCallArgumentsPreview,
    },
};

use super::request::Compat;

pub(super) struct MessageStream<'a> {
    pub model: &'a Model,
    pub compat: &'a Compat<'a>,
    pub output: &'a SharedAssistantMessage,
    pub events: &'a EventSender,
    pub tools: &'a [Arc<Tool>],
    pub oauth: bool,
}

impl MessageStream<'_> {
    pub async fn read(
        &self,
        body: Option<HttpBody>,
        options: &StreamOptions,
    ) -> Result<(), StreamError> {
        let body = body.ok_or_else(|| {
            StreamError::new("Attempted to iterate over an Anthropic response with no body")
        })?;
        let mut sse = SseStream::with_raw_lines(body);
        let mut open = HashMap::new();
        let mut usage_model = self.model.clone();
        let mut transformations = None;
        let mut saw_start = false;
        let mut saw_end = false;
        let mut yielded = false;
        let signal = options.signal.as_ref();

        while let Some(sse) = abortable(signal, sse.next_raw())
            .await
            .map_err(|_| aborted())??
        {
            match sse.event.as_str() {
                "error" => return Err(StreamError::new(sse.data)),
                "message_start"
                | "message_delta"
                | "message_stop"
                | "content_block_start"
                | "content_block_delta"
                | "content_block_stop" => {}
                _ => continue,
            }
            let event = parse_json_with_repair(&sse.data).map_err(|error| {
                StreamError::new(format!(
                    "Could not parse Anthropic SSE event {}: {}; data={}; raw={}",
                    sse.event,
                    format_json_error(&sse.data, &error),
                    sse.data,
                    sse.raw.join("\\n"),
                ))
            })?;
            if let Some(hooks) = &options.hooks {
                hooks.on_provider_stream_event(&event, self.model).await?;
            }
            match event["type"].as_str() {
                Some("message_start") => {
                    saw_start = true;
                    let message = &event["message"];
                    if let Some(value) = message["input_transformations"].as_array() {
                        transformations = Some(value.clone());
                    }
                    let response_model = message["model"]
                        .as_str()
                        .filter(|&model| model != self.model.id);
                    let fallback_cost = response_model.and_then(|response_model| {
                        self.compat
                            .fallbacks
                            .iter()
                            .find(|fallback| {
                                fallback.provider == self.model.provider
                                    && fallback.model == response_model
                            })
                            .and_then(|fallback| fallback.cost.as_ref())
                    });
                    usage_model.cost = fallback_cost.unwrap_or(&self.model.cost).clone();
                    self.output.update(|output| {
                        output.response_id = message["id"].as_str().map(str::to_owned);
                        if let Some(response_model) = response_model {
                            output.response_model = Some(response_model.into());
                        }
                        output.usage.input = 0;
                        output.usage.output = 0;
                        output.usage.cache_read = 0;
                        output.usage.cache_write = 0;
                        output.usage.cache_write_1h = Some(0);
                    });
                    self.usage(&usage_model, &message["usage"], true);
                }
                Some("message_delta") => {
                    if let Some(value) = event["input_transformations"].as_array() {
                        transformations = Some(value.clone());
                    }
                    if let Some(reason) = event["delta"]["stop_reason"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                    {
                        self.output.update(|output| {
                            output.raw_stop_reason = Some(reason.into());
                            let (stop, error) =
                                stop_reason(reason, &event["delta"]["stop_details"])?;
                            output.stop_reason = stop;
                            if error.is_some() {
                                output.error_message = error;
                            }
                            Ok::<_, StreamError>(())
                        })?;
                    }
                    self.usage(&usage_model, &event["usage"], false);
                }
                Some("message_stop") => saw_end = true,
                Some("content_block_start") => {
                    if let Some(index) = event["index"].as_u64() {
                        self.start_block(&event["content_block"], index, &mut open)?;
                    }
                }
                Some("content_block_delta") => {
                    if let Some(slot) = event["index"]
                        .as_u64()
                        .and_then(|index| open.get_mut(&index))
                    {
                        self.delta(&event["delta"], slot);
                    }
                }
                Some("content_block_stop") => {
                    if let Some(slot) = event["index"]
                        .as_u64()
                        .and_then(|index| open.remove(&index))
                    {
                        self.end_block(slot);
                    }
                }
                _ => {}
            }
            if !yielded {
                yielded = true;
                self.events.settle().await;
            }
        }
        if signal.is_some_and(|signal| signal.is_cancelled()) {
            return Err(aborted());
        }
        if saw_start && !saw_end {
            return Err(
                StreamError::new("Anthropic stream ended before message_stop")
                    .with_kind(StreamErrorKind::Interrupted),
            );
        }
        self.output.read(|output| match output.stop_reason {
            StopReason::Pending => Err(StreamError::new(
                "Anthropic stream ended without a stop reason",
            )
            .with_kind(StreamErrorKind::Interrupted)),
            StopReason::Aborted | StopReason::Error => Err(StreamError::new(
                output
                    .error_message
                    .clone()
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "An unknown error occurred".into()),
            )),
            _ => Ok(()),
        })?;
        if let Some(items) = transformations.filter(|items| !items.is_empty()) {
            let items: Vec<_> = items
                .iter()
                .map(|item| {
                    Value::Object(
                        ["type", "path", "reason"]
                            .into_iter()
                            .filter_map(|key| {
                                item.get(key)
                                    .filter(|value| !value.is_null())
                                    .map(|value| (key.into(), value.clone()))
                            })
                            .collect(),
                    )
                })
                .collect();
            self.output.update(|output| append_diagnostic(output, json!({
                "type":"anthropic_input_transformations","timestamp":now_ms(),"details":{"transformations":items},
            })));
        }
        Ok(())
    }

    fn usage(&self, model: &Model, usage: &Value, initial: bool) {
        self.output.update(|output| {
            let accumulated = &mut output.usage;
            for (field, target) in [
                ("input_tokens", &mut accumulated.input),
                ("output_tokens", &mut accumulated.output),
                ("cache_read_input_tokens", &mut accumulated.cache_read),
                ("cache_creation_input_tokens", &mut accumulated.cache_write),
            ] {
                if let Some(value) = number(&usage[field]) {
                    *target = value;
                }
            }
            if let Some(value) = number(&usage["cache_creation"]["ephemeral_1h_input_tokens"]) {
                accumulated.cache_write_1h = Some(value);
            }
            if !initial
                && let Some(value) = number(&usage["output_tokens_details"]["thinking_tokens"])
            {
                accumulated.reasoning = Some(value);
            }
            accumulated.total_tokens = accumulated.input
                + accumulated.output
                + accumulated.cache_read
                + accumulated.cache_write;
            accumulated.cost = calculate_cost(model, accumulated);
            if !initial && is_openrouter_model(self.model) {
                apply_openrouter_reported_cost(accumulated, usage);
            }
        });
    }

    fn start_block(
        &self,
        block: &Value,
        index: u64,
        open: &mut HashMap<u64, Slot>,
    ) -> Result<(), StreamError> {
        let text = |field: &str| block[field].as_str().unwrap_or_default().to_owned();
        let content = match block["type"].as_str() {
            Some("text") => AssistantContent::Text(TextContent {
                text: text("text"),
                text_signature: None,
            }),
            Some("thinking") => AssistantContent::Thinking(ThinkingContent {
                thinking: text("thinking"),
                thinking_signature: Some(text("signature")),
                redacted: None,
            }),
            Some("redacted_thinking") => AssistantContent::Thinking(ThinkingContent {
                thinking: "[Reasoning redacted]".into(),
                thinking_signature: block["data"].as_str().map(str::to_owned),
                redacted: Some(true),
            }),
            Some("tool_use") => {
                let name = text("name");
                let name = if self.oauth {
                    let lower = name.to_lowercase();
                    self.tools
                        .iter()
                        .find(|tool| tool.name.to_lowercase() == lower)
                        .map_or(name, |tool| tool.name.clone())
                } else {
                    name
                };
                AssistantContent::ToolCall(ToolCall {
                    id: text("id"),
                    name,
                    arguments: block
                        .get("input")
                        .filter(|value| !value.is_null())
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    thought_signature: None,
                    namespace: None,
                    arguments_error: None,
                })
            }
            Some("fallback") if self.output.read(|output| !output.content.is_empty()) => {
                return Err(StreamError::new(
                    "Anthropic performed an unsupported mid-output model fallback",
                ));
            }
            _ => return Ok(()),
        };
        let content_index = self.output.update(|output| {
            let content_index = output.content.len();
            output.content.push(content.clone());
            content_index
        });
        let partial = self.output.clone();
        let (event, arguments) = match content {
            AssistantContent::Text(_) => (
                AssistantMessageEvent::TextStart {
                    content_index,
                    partial,
                },
                None,
            ),
            AssistantContent::Thinking(_) => (
                AssistantMessageEvent::ThinkingStart {
                    content_index,
                    partial,
                },
                None,
            ),
            AssistantContent::ToolCall(_) => (
                AssistantMessageEvent::ToolCallStart {
                    content_index,
                    partial,
                },
                Some(Arguments::default()),
            ),
        };
        open.insert(
            index,
            Slot {
                content_index,
                arguments,
            },
        );
        self.events.push(event);
        Ok(())
    }

    fn delta(&self, delta: &Value, slot: &mut Slot) {
        let content_index = slot.content_index;
        let partial = self.output.clone();
        let event = self.output.update(|output| {
            match (
                delta["type"].as_str(),
                output.content.get_mut(content_index)?,
            ) {
                (Some("text_delta"), AssistantContent::Text(block)) => {
                    let delta = delta["text"].as_str()?.to_owned();
                    block.text.push_str(&delta);
                    Some(AssistantMessageEvent::TextDelta {
                        content_index,
                        delta,
                        partial,
                    })
                }
                (Some("thinking_delta"), AssistantContent::Thinking(block)) => {
                    let delta = delta["thinking"].as_str()?.to_owned();
                    block.thinking.push_str(&delta);
                    Some(AssistantMessageEvent::ThinkingDelta {
                        content_index,
                        delta,
                        partial,
                    })
                }
                (Some("input_json_delta"), AssistantContent::ToolCall(block)) => {
                    let delta = delta["partial_json"].as_str()?.to_owned();
                    let arguments = slot.arguments.as_mut()?;
                    arguments.text.push_str(&delta);
                    arguments.preview.append_to(&delta, &mut block.arguments);
                    Some(AssistantMessageEvent::ToolCallDelta {
                        content_index,
                        delta,
                        partial,
                    })
                }
                (Some("signature_delta"), AssistantContent::Thinking(block)) => {
                    block
                        .thinking_signature
                        .get_or_insert_with(String::new)
                        .push_str(delta["signature"].as_str()?);
                    None
                }
                _ => None,
            }
        });
        if let Some(event) = event {
            self.events.push(event);
        }
    }

    fn end_block(&self, slot: Slot) {
        let content_index = slot.content_index;
        let partial = self.output.clone();
        let event = self.output.update(|output| {
            let block = output.content.get_mut(content_index)?;
            Some(match block {
                AssistantContent::Text(block) => AssistantMessageEvent::TextEnd {
                    content_index,
                    content: block.text.clone(),
                    partial,
                },
                AssistantContent::Thinking(block) => AssistantMessageEvent::ThinkingEnd {
                    content_index,
                    content: block.thinking.clone(),
                    partial,
                },
                AssistantContent::ToolCall(call) => {
                    (call.arguments, call.arguments_error) =
                        parse_tool_call_arguments(&slot.arguments?.text);
                    AssistantMessageEvent::ToolCallEnd {
                        content_index,
                        tool_call: block.clone(),
                        partial,
                    }
                }
            })
        });
        if let Some(event) = event {
            self.events.push(event);
        }
    }
}

struct Slot {
    content_index: usize,
    arguments: Option<Arguments>,
}

#[derive(Default)]
struct Arguments {
    text: String,
    preview: ToolCallArgumentsPreview,
}

fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

pub(super) fn aborted() -> StreamError {
    StreamError::new("Request was aborted")
}

fn stop_reason(reason: &str, details: &Value) -> Result<(StopReason, Option<String>), StreamError> {
    Ok(match reason {
        "end_turn" | "pause_turn" | "stop_sequence" => (StopReason::Stop, None),
        "max_tokens" => (StopReason::Length, None),
        "tool_use" => (StopReason::ToolUse, None),
        "refusal" => (
            StopReason::Error,
            Some(
                details["explanation"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .unwrap_or("The model refused to complete the request")
                    .into(),
            ),
        ),
        "sensitive" => (
            StopReason::Error,
            Some("Provider stopped with: sensitive".into()),
        ),
        _ => return Err(StreamError::new(format!("Unhandled stop reason: {reason}"))),
    })
}
