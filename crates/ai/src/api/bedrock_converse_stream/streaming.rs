use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{
    models::calculate_cost,
    types::{
        AssistantContent, AssistantMessageEvent, Model, SharedAssistantMessage, TextContent,
        ThinkingContent, ToolCall,
    },
    utils::{event_stream::EventSender, streaming_json::ToolCallArgumentsStream},
};

use super::{error::BedrockError, request::map_stop_reason};

const REDACTED_THINKING_PLACEHOLDER: &str = "[Reasoning redacted]";

struct OpenBlock {
    content_index: usize,
    arguments: Option<ToolCallArgumentsStream>,
    redacted_chunks: Option<Vec<Vec<u8>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Thinking,
    ToolCall,
}

pub(super) struct Reader<'a> {
    pub model: &'a Model,
    pub output: &'a SharedAssistantMessage,
    pub events: &'a EventSender,
    open: HashMap<Option<i64>, OpenBlock>,
}

impl<'a> Reader<'a> {
    pub fn new(
        model: &'a Model,
        output: &'a SharedAssistantMessage,
        events: &'a EventSender,
    ) -> Self {
        Self {
            model,
            output,
            events,
            open: HashMap::new(),
        }
    }

    pub fn handle(&mut self, event_type: &str, payload: &Value) -> Result<(), BedrockError> {
        match event_type {
            "messageStart" => {
                if payload["role"] != "assistant" {
                    return Err(BedrockError::plain(
                        "Unexpected assistant message start but got user message start instead",
                    ));
                }
                self.events.push(AssistantMessageEvent::Start {
                    partial: self.output.clone(),
                });
            }
            "contentBlockStart" => self.content_block_start(payload),
            "contentBlockDelta" => self.content_block_delta(payload),
            "contentBlockStop" => self.content_block_stop(payload),
            "messageStop" => {
                let raw = payload["stopReason"].as_str();
                let (stop_reason, error) = map_stop_reason(raw);
                self.output.update(|output| {
                    output.raw_stop_reason = raw.map(str::to_owned);
                    output.stop_reason = stop_reason;
                    if let Some(error) = error {
                        output.set_error(error);
                    }
                });
            }
            "metadata" => self.metadata(payload),
            _ => {}
        }
        Ok(())
    }

    fn kind_of(&self, index: &Option<i64>) -> Option<(usize, Kind)> {
        let open = self.open.get(index)?;
        self.output.read(|output| {
            output
                .content
                .get(open.content_index)
                .map(|block| match block {
                    AssistantContent::Text(_) => (open.content_index, Kind::Text),
                    AssistantContent::Thinking(_) => (open.content_index, Kind::Thinking),
                    AssistantContent::ToolCall(_) => (open.content_index, Kind::ToolCall),
                })
        })
    }

    fn push_block(&self, block: AssistantContent) -> usize {
        self.output.update(|output| {
            output.content.push(block);
            output.content.len() - 1
        })
    }

    fn content_block_start(&mut self, payload: &Value) {
        let tool_use = &payload["start"]["toolUse"];
        if !tool_use.is_object() {
            return;
        }
        let content_index = self.push_block(AssistantContent::ToolCall(ToolCall {
            id: tool_use["toolUseId"].as_str().unwrap_or_default().into(),
            name: tool_use["name"].as_str().unwrap_or_default().into(),
            arguments: serde_json::json!({}),
            thought_signature: None,
            namespace: None,
            arguments_error: None,
        }));
        self.open.insert(
            payload["contentBlockIndex"].as_i64(),
            OpenBlock {
                content_index,
                arguments: Some(ToolCallArgumentsStream::default()),
                redacted_chunks: None,
            },
        );
        self.events.push(AssistantMessageEvent::ToolCallStart {
            content_index,
            partial: self.output.clone(),
        });
    }

    fn content_block_delta(&mut self, payload: &Value) {
        let index = payload["contentBlockIndex"].as_i64();
        let delta = &payload["delta"];
        let known = self.kind_of(&index);
        if let Some(text) = delta["text"].as_str() {
            let content_index = match known {
                Some((content_index, _)) => content_index,
                None => {
                    let content_index = self.push_block(AssistantContent::Text(TextContent {
                        text: String::new(),
                        text_signature: None,
                    }));
                    self.open.insert(
                        index,
                        OpenBlock {
                            content_index,
                            arguments: None,
                            redacted_chunks: None,
                        },
                    );
                    self.events.push(AssistantMessageEvent::TextStart {
                        content_index,
                        partial: self.output.clone(),
                    });
                    content_index
                }
            };
            let is_text = self.output.update(|output| {
                if let Some(AssistantContent::Text(block)) = output.content.get_mut(content_index) {
                    block.text.push_str(text);
                    true
                } else {
                    false
                }
            });
            if is_text {
                self.events.push(AssistantMessageEvent::TextDelta {
                    content_index,
                    delta: text.into(),
                    partial: self.output.clone(),
                });
            }
        } else if delta["toolUse"].is_object()
            && let Some((content_index, Kind::ToolCall)) = known
            && self
                .open
                .get(&index)
                .is_some_and(|open| open.arguments.is_some())
        {
            let input = delta["toolUse"]["input"].as_str().unwrap_or_default();
            let arguments = self
                .open
                .get_mut(&index)
                .and_then(|open| open.arguments.as_mut())
                .and_then(|stream| stream.append_changed(input));
            if let Some(arguments) = arguments {
                self.output.update(|output| {
                    if let Some(AssistantContent::ToolCall(block)) =
                        output.content.get_mut(content_index)
                    {
                        block.arguments = arguments;
                    }
                });
            }
            self.events.push(AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta: input.into(),
                partial: self.output.clone(),
            });
        } else if delta["reasoningContent"].is_object() {
            self.reasoning_delta(index, known, &delta["reasoningContent"]);
        }
    }

    fn reasoning_delta(
        &mut self,
        index: Option<i64>,
        known: Option<(usize, Kind)>,
        reasoning: &Value,
    ) {
        let content_index = match known {
            Some((content_index, _)) => content_index,
            None => {
                let content_index = self.push_block(AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: Some(String::new()),
                    redacted: None,
                }));
                self.open.insert(
                    index,
                    OpenBlock {
                        content_index,
                        arguments: None,
                        redacted_chunks: None,
                    },
                );
                self.events.push(AssistantMessageEvent::ThinkingStart {
                    content_index,
                    partial: self.output.clone(),
                });
                content_index
            }
        };
        let is_thinking = self.output.read(|output| {
            matches!(
                output.content.get(content_index),
                Some(AssistantContent::Thinking(_))
            )
        });
        if !is_thinking {
            return;
        }
        if let Some(text) = reasoning["text"].as_str().filter(|text| !text.is_empty()) {
            self.output.update(|output| {
                if let Some(AssistantContent::Thinking(block)) =
                    output.content.get_mut(content_index)
                {
                    block.thinking.push_str(text);
                }
            });
            self.events.push(AssistantMessageEvent::ThinkingDelta {
                content_index,
                delta: text.into(),
                partial: self.output.clone(),
            });
        }
        if let Some(signature) = reasoning["signature"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            self.output.update(|output| {
                if let Some(AssistantContent::Thinking(block)) =
                    output.content.get_mut(content_index)
                    && block.redacted != Some(true)
                {
                    block
                        .thinking_signature
                        .get_or_insert_with(String::new)
                        .push_str(signature);
                }
            });
        }
        let redacted = reasoning["redactedContent"]
            .as_str()
            .and_then(|data| STANDARD.decode(data).ok())
            .filter(|bytes| !bytes.is_empty());
        if let Some(bytes) = redacted {
            let first = self.output.update(|output| {
                if let Some(AssistantContent::Thinking(block)) =
                    output.content.get_mut(content_index)
                    && block.redacted != Some(true)
                {
                    block.redacted = Some(true);
                    block.thinking_signature = Some(String::new());
                    block.thinking.push_str(REDACTED_THINKING_PLACEHOLDER);
                    return true;
                }
                false
            });
            if first {
                self.events.push(AssistantMessageEvent::ThinkingDelta {
                    content_index,
                    delta: REDACTED_THINKING_PLACEHOLDER.into(),
                    partial: self.output.clone(),
                });
            }
            if let Some(open) = self.open.get_mut(&index) {
                open.redacted_chunks
                    .get_or_insert_with(Vec::new)
                    .push(bytes);
            }
        }
    }

    fn flush_redacted(&self, open: &mut OpenBlock) {
        let Some(chunks) = open.redacted_chunks.take() else {
            return;
        };
        let bytes: Vec<u8> = chunks.into_iter().flatten().collect();
        self.output.update(|output| {
            if let Some(AssistantContent::Thinking(block)) =
                output.content.get_mut(open.content_index)
            {
                block.thinking_signature = Some(STANDARD.encode(bytes));
            }
        });
    }

    pub fn flush_open_blocks(&mut self) {
        let open: Vec<OpenBlock> = self.open.drain().map(|(_, open)| open).collect();
        for mut open in open {
            self.flush_redacted(&mut open);
        }
    }

    fn content_block_stop(&mut self, payload: &Value) {
        let Some(mut open) = self.open.remove(&payload["contentBlockIndex"].as_i64()) else {
            return;
        };
        let index = open.content_index;
        let kind = self.output.read(|output| {
            output.content.get(index).map(|block| match block {
                AssistantContent::Text(block) => (Kind::Text, block.text.clone()),
                AssistantContent::Thinking(block) => (Kind::Thinking, block.thinking.clone()),
                AssistantContent::ToolCall(_) => (Kind::ToolCall, String::new()),
            })
        });
        match kind {
            Some((Kind::Text, content)) => {
                self.events.push(AssistantMessageEvent::TextEnd {
                    content_index: index,
                    content,
                    partial: self.output.clone(),
                });
            }
            Some((Kind::Thinking, content)) => {
                self.flush_redacted(&mut open);
                self.events.push(AssistantMessageEvent::ThinkingEnd {
                    content_index: index,
                    content,
                    partial: self.output.clone(),
                });
            }
            Some((Kind::ToolCall, _)) => {
                let finished = open.arguments.as_ref().map(ToolCallArgumentsStream::finish);
                let call = self.output.update(|output| {
                    if let Some(AssistantContent::ToolCall(block)) = output.content.get_mut(index) {
                        if let Some((arguments, error)) = finished {
                            block.arguments = arguments;
                            if error.is_some() {
                                block.arguments_error = error;
                            }
                        }
                        Some(AssistantContent::ToolCall(block.clone()))
                    } else {
                        None
                    }
                });
                if let Some(tool_call) = call {
                    self.events.push(AssistantMessageEvent::ToolCallEnd {
                        content_index: index,
                        tool_call,
                        partial: self.output.clone(),
                    });
                }
            }
            None => {}
        }
    }

    fn metadata(&self, payload: &Value) {
        let usage = &payload["usage"];
        if !usage.is_object() {
            return;
        }
        let count = |key: &str| usage[key].as_f64().map_or(0, |value| value as i64);
        let details = usage["cacheDetails"].as_array().map(|details| {
            details
                .iter()
                .filter(|detail| detail["ttl"] == "1h")
                .map(|detail| {
                    detail["inputTokens"]
                        .as_f64()
                        .map_or(0, |value| value as i64)
                })
                .sum::<i64>()
        });
        self.output.update(|output| {
            output.usage.input = count("inputTokens");
            output.usage.output = count("outputTokens");
            output.usage.cache_read = count("cacheReadInputTokens");
            output.usage.cache_write = count("cacheWriteInputTokens");
            output.usage.cache_write_1h = details;
            let total = count("totalTokens");
            output.usage.total_tokens = if total != 0 {
                total
            } else {
                output.usage.input + output.usage.output
            };
            output.usage.cost = calculate_cost(self.model, &output.usage);
        });
    }
}
