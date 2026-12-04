use std::collections::HashMap;

use serde_json::Value;

use crate::{
    api::{
        constrained_sampling::GrammarInput,
        openai_completions_reasoning::{
            REASONING_FIELDS, ReasoningDetails, ThinkingSignature, parse_reasoning_detail,
        },
    },
    models::calculate_cost,
    providers::compat_schema::HistoryCompat,
    types::{
        AssistantContent, AssistantMessageEvent, Model, SharedAssistantMessage, StopReason,
        StreamError, StreamErrorKind, TextContent, ThinkingContent, ToolCall, Usage,
    },
    utils::{
        event_stream::EventSender,
        openrouter_cost::{apply_openrouter_reported_cost, is_openrouter_model},
        openrouter_finish_reason::{
            apply_openrouter_native_finish_reason, flag_openrouter_empty_stop,
        },
        streaming_json::{ToolCallArgumentsStream, empty_arguments},
    },
};

enum ToolInput {
    Json(Box<ToolCallArgumentsStream>),
    Custom {
        property: String,
        buffer: GrammarInput,
    },
}

impl ToolInput {
    fn custom(name: &str, properties: &HashMap<String, String>) -> Self {
        let property = properties
            .get(name)
            .cloned()
            .unwrap_or_else(|| "input".into());
        Self::Custom {
            property,
            buffer: GrammarInput::default(),
        }
    }
}

struct ToolState {
    stream_index: Option<i64>,
    input: ToolInput,
}

pub(super) struct CompletionStream<'a> {
    model: &'a Model,
    output: &'a SharedAssistantMessage,
    events: &'a EventSender,
    grammar_properties: HashMap<String, String>,
    history_compat: &'static HistoryCompat,
    text: Option<usize>,
    thinking: Option<usize>,
    reasoning_field: Option<String>,
    reasoning_opaque: Option<String>,
    reasoning_details: ReasoningDetails,
    tool_indices: HashMap<i64, usize>,
    tool_ids: HashMap<String, usize>,
    tools: HashMap<usize, ToolState>,
    has_finish_reason: bool,
    native_reason: Option<String>,
    openrouter: bool,
}

impl<'a> CompletionStream<'a> {
    pub(super) fn new(
        model: &'a Model,
        output: &'a SharedAssistantMessage,
        events: &'a EventSender,
        grammar_properties: HashMap<String, String>,
    ) -> Self {
        Self {
            model,
            output,
            events,
            grammar_properties,
            history_compat: HistoryCompat::for_provider(&model.provider),
            text: None,
            thinking: None,
            reasoning_field: None,
            reasoning_opaque: None,
            reasoning_details: ReasoningDetails::default(),
            tool_indices: HashMap::new(),
            tool_ids: HashMap::new(),
            tools: HashMap::new(),
            has_finish_reason: false,
            native_reason: None,
            openrouter: is_openrouter_model(model),
        }
    }

    pub(super) fn process(&mut self, chunk: &Value) {
        let choice = chunk["choices"]
            .as_array()
            .and_then(|choices| choices.first())
            .unwrap_or(&Value::Null);
        let usage = chunk
            .get("usage")
            .filter(|usage| !usage.is_null())
            .or_else(|| choice.get("usage").filter(|usage| !usage.is_null()));
        let id = chunk["id"].as_str();
        let model = chunk["model"]
            .as_str()
            .filter(|model| !model.is_empty() && *model != self.model.id);
        if self.openrouter
            && let Some(native) = nonempty_string(&choice["native_finish_reason"])
        {
            self.native_reason = Some(native.into());
        }
        let finish_reason = nonempty_string(&choice["finish_reason"]);
        self.has_finish_reason |= finish_reason.is_some();
        self.output.update(|output| {
            if output.response_id.as_deref().is_none_or(str::is_empty)
                && let Some(id) = id
            {
                output.response_id = Some(id.into());
            }
            if output.response_model.is_none()
                && let Some(model) = model
            {
                output.response_model = Some(model.into());
            }
            if let Some(usage) = usage {
                output.usage = parse_chunk_usage(usage, self.model, self.openrouter);
            }
            if let Some(reason) = finish_reason {
                output.raw_stop_reason = Some(reason.into());
                output.stop_reason = match reason {
                    "stop" | "end" => StopReason::Stop,
                    "length" => StopReason::Length,
                    "function_call" | "tool_calls" => StopReason::ToolUse,
                    _ => {
                        output.set_error(
                            StreamError::new(format!("Provider finish_reason: {reason}"))
                                .with_provider_stop(reason, &["error"]),
                        );
                        StopReason::Error
                    }
                };
                if let Some(native) = &self.native_reason {
                    apply_openrouter_native_finish_reason(output, reason, native);
                }
            }
        });

        let delta = &choice["delta"];
        self.process_reasoning(delta);
        if let Some(content) = nonempty_string(&delta["content"]) {
            self.append_text(content);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                self.append_tool_call(call);
            }
        }
    }

    fn append_text(&mut self, delta: &str) {
        let index = if let Some(index) = self.text {
            index
        } else {
            let index = self.push_block(AssistantContent::Text(TextContent::from("")));
            self.text = Some(index);
            self.events.push(AssistantMessageEvent::TextStart {
                content_index: index,
                partial: self.output.clone(),
            });
            index
        };
        self.output.update(|output| {
            if let Some(AssistantContent::Text(block)) = output.content.get_mut(index) {
                block.text.push_str(delta);
            }
        });
        self.events.push(AssistantMessageEvent::TextDelta {
            content_index: index,
            delta: delta.into(),
            partial: self.output.clone(),
        });
    }

    fn ensure_thinking(&mut self, signature: &str) -> usize {
        if let Some(index) = self.thinking {
            return index;
        }
        let index = self.push_block(AssistantContent::Thinking(ThinkingContent {
            thinking: String::new(),
            thinking_signature: Some(signature.into()),
            redacted: None,
        }));
        self.thinking = Some(index);
        self.events.push(AssistantMessageEvent::ThinkingStart {
            content_index: index,
            partial: self.output.clone(),
        });
        index
    }

    fn process_reasoning(&mut self, delta: &Value) {
        if let Some((field, reasoning)) = REASONING_FIELDS
            .iter()
            .find_map(|&field| nonempty_string(&delta[field]).map(|reasoning| (field, reasoning)))
        {
            let field = self.history_compat.reasoning_field(field);
            self.reasoning_field = Some(field.into());
            let index = self.ensure_thinking(field);
            self.output.update(|output| {
                if let Some(AssistantContent::Thinking(block)) = output.content.get_mut(index) {
                    block.thinking.push_str(reasoning);
                }
            });
            self.events.push(AssistantMessageEvent::ThinkingDelta {
                content_index: index,
                delta: reasoning.into(),
                partial: self.output.clone(),
            });
        }

        if let Some(opaque) = nonempty_string(&delta["reasoning_opaque"]) {
            self.ensure_thinking("");
            self.reasoning_opaque = Some(opaque.into());
        }
        if let Some(details) = delta["reasoning_details"].as_array() {
            for detail in details.iter().filter_map(parse_reasoning_detail) {
                self.ensure_thinking("");
                self.reasoning_details.append(detail);
            }
        }
    }

    fn push_block(&self, block: AssistantContent) -> usize {
        self.output.update(|output| {
            let index = output.content.len();
            output.content.push(block);
            index
        })
    }

    fn append_tool_call(&mut self, call: &Value) {
        let stream_index = call["index"].as_i64();
        let id = nonempty_string(&call["id"]);
        let name = call["function"]["name"]
            .as_str()
            .or_else(|| call["custom"]["name"].as_str())
            .unwrap_or_default();
        let custom = call["custom"].is_object() && call["function"].is_null();
        let index = stream_index
            .and_then(|index| self.tool_indices.get(&index))
            .or_else(|| id.and_then(|id| self.tool_ids.get(id)))
            .copied()
            .unwrap_or_else(|| {
                let input = if custom {
                    ToolInput::custom(name, &self.grammar_properties)
                } else {
                    ToolInput::Json(Box::default())
                };
                let arguments = match &input {
                    ToolInput::Custom { property, buffer } => buffer.arguments(property),
                    ToolInput::Json(_) => empty_arguments(),
                };
                let index = self.push_block(AssistantContent::ToolCall(ToolCall {
                    id: id.unwrap_or_default().into(),
                    name: name.into(),
                    arguments,
                    thought_signature: None,
                    namespace: None,
                    arguments_error: None,
                }));
                self.tools.insert(
                    index,
                    ToolState {
                        stream_index,
                        input,
                    },
                );
                if let Some(stream_index) = stream_index {
                    self.tool_indices.insert(stream_index, index);
                }
                self.events.push(AssistantMessageEvent::ToolCallStart {
                    content_index: index,
                    partial: self.output.clone(),
                });
                index
            });

        let Some(state) = self.tools.get_mut(&index) else {
            return;
        };
        if state.stream_index.is_none()
            && let Some(stream_index) = stream_index
        {
            state.stream_index = Some(stream_index);
            self.tool_indices.insert(stream_index, index);
        }
        if let Some(id) = id {
            self.tool_ids.insert(id.into(), index);
        }

        let delta = self.output.update(|output| {
            let Some(AssistantContent::ToolCall(block)) = output.content.get_mut(index) else {
                return String::new();
            };
            if block.id.is_empty()
                && let Some(id) = id
            {
                block.id = id.into();
            }
            if block.name.is_empty() && !name.is_empty() {
                block.name = name.into();
            }
            if custom && !matches!(state.input, ToolInput::Custom { .. }) {
                state.input = ToolInput::custom(&block.name, &self.grammar_properties);
                if let ToolInput::Custom { property, buffer } = &state.input {
                    block.arguments = buffer.arguments(property);
                }
            }
            match &mut state.input {
                ToolInput::Json(arguments) => {
                    let delta = call["function"]["arguments"].as_str().unwrap_or_default();
                    if !delta.is_empty() {
                        arguments.append_to(delta, &mut block.arguments);
                    }
                    delta.into()
                }
                ToolInput::Custom { property, buffer } => {
                    let Some(delta) = nonempty_string(&call["custom"]["input"]) else {
                        return String::new();
                    };
                    let delta = buffer.append(property, delta);
                    block.arguments = buffer.arguments(property);
                    delta
                }
            }
        });

        self.events.push(AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta,
            partial: self.output.clone(),
        });
    }

    pub(super) fn finalize_reasoning(&mut self) {
        let Some(index) = self.thinking else { return };
        let opaque = self.reasoning_opaque.take();
        let signature = if !self.reasoning_details.is_empty() {
            Some(std::mem::take(&mut self.reasoning_details).finish())
        } else {
            opaque.map(|opaque| ThinkingSignature::Opaque {
                field: self.reasoning_field.take(),
                opaque,
            })
        };
        if let Some(signature) = signature {
            self.output.update(|output| {
                if let Some(AssistantContent::Thinking(block)) = output.content.get_mut(index) {
                    block.thinking_signature = Some(signature.encode());
                }
            });
        }
    }

    fn finish_block(&mut self, index: usize) {
        let text_or_thinking = self.output.read(|output| match output.content.get(index) {
            Some(AssistantContent::Text(block)) => Some(AssistantMessageEvent::TextEnd {
                content_index: index,
                content: block.text.clone(),
                partial: self.output.clone(),
            }),
            Some(AssistantContent::Thinking(block)) => Some(AssistantMessageEvent::ThinkingEnd {
                content_index: index,
                content: block.thinking.clone(),
                partial: self.output.clone(),
            }),
            _ => None,
        });
        if let Some(event) = text_or_thinking {
            if self.thinking == Some(index) {
                self.finalize_reasoning();
            }
            self.events.push(event);
            return;
        }

        if let Some(mut tool) = self.tools.remove(&index) {
            if let ToolInput::Custom { property, buffer } = &mut tool.input {
                let delta = buffer.close(property);
                self.events.push(AssistantMessageEvent::ToolCallDelta {
                    content_index: index,
                    delta,
                    partial: self.output.clone(),
                });
            }
            let tool_call = self.output.update(|output| {
                let block = output.content.get_mut(index)?;
                if let (AssistantContent::ToolCall(call), ToolInput::Json(arguments)) =
                    (&mut *block, tool.input)
                {
                    (call.arguments, call.arguments_error) = arguments.finish();
                }
                Some(block.clone())
            });
            if let Some(tool_call) = tool_call {
                self.events.push(AssistantMessageEvent::ToolCallEnd {
                    content_index: index,
                    tool_call,
                    partial: self.output.clone(),
                });
            }
        }
    }

    pub(super) fn finish(
        &mut self,
        supports_finish_reason: bool,
        aborted: bool,
    ) -> Result<(), StreamError> {
        let blocks = self.output.read(|output| output.content.len());
        for index in 0..blocks {
            self.finish_block(index);
        }
        self.output.update(|output| {
            if aborted || output.stop_reason == StopReason::Aborted {
                return Err(StreamError::new("Request was aborted"));
            }
            if !self.has_finish_reason && !supports_finish_reason {
                output.stop_reason = if output
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)))
                {
                    StopReason::ToolUse
                } else {
                    StopReason::Stop
                };
            }
            if let Some(native) = &self.native_reason {
                flag_openrouter_empty_stop(output, native);
            }
            if output.stop_reason == StopReason::Error {
                return Err(output.stream_error("Provider returned an error stop reason"));
            }
            if output.stop_reason == StopReason::Pending {
                return Err(StreamError::new("Stream ended without finish_reason")
                    .with_kind(StreamErrorKind::Interrupted));
            }
            Ok(())
        })
    }
}

fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn parse_chunk_usage(raw: &Value, model: &Model, openrouter: bool) -> Usage {
    let prompt = raw["prompt_tokens"].as_i64().unwrap_or(0);
    let cache_read = raw["prompt_tokens_details"]["cached_tokens"]
        .as_i64()
        .or_else(|| raw["prompt_cache_hit_tokens"].as_i64())
        .or_else(|| raw["cached_tokens"].as_i64())
        .unwrap_or(0);
    let cache_write = raw["prompt_tokens_details"]["cache_write_tokens"]
        .as_i64()
        .unwrap_or(0);
    let input = prompt
        .saturating_sub(cache_read)
        .saturating_sub(cache_write)
        .max(0);
    let output = raw["completion_tokens"].as_i64().unwrap_or(0);
    let reasoning = raw["completion_tokens_details"]["reasoning_tokens"]
        .as_i64()
        .filter(|reasoning| *reasoning != 0)
        .or_else(|| raw["reasoning_tokens"].as_i64())
        .unwrap_or(0);
    let mut usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning: Some(reasoning),
        total_tokens: input
            .saturating_add(output)
            .saturating_add(cache_read)
            .saturating_add(cache_write),
        ..Usage::default()
    };
    usage.cost = calculate_cost(model, &usage);
    if openrouter {
        apply_openrouter_reported_cost(&mut usage, raw);
    }
    usage
}
