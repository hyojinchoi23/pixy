use std::{collections::HashMap, time::Instant};

use indexmap::IndexSet;

use super::json_stringify;
use serde_json::{Value, json};

use crate::{
    api::constrained_sampling::GrammarInput,
    models::{ResponsesServiceTier, calculate_cost},
    types::{
        AssistantContent, AssistantMessage, AssistantMessageEvent, Model, SharedAssistantMessage,
        StopReason, StreamError, StreamErrorKind, StreamOptions, ThinkingContent, ToolCall, Usage,
    },
    utils::{
        event_stream::{EventSender, now_ms},
        streaming_json::ToolCallArgumentsStream,
    },
};

pub(in crate::api) fn new_output(
    model: &Model,
    api: &str,
    effort: Option<&str>,
) -> SharedAssistantMessage {
    let mut message = AssistantMessage {
        api: api.into(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        timestamp: now_ms(),
        content: Vec::new(),
        usage: Usage::default(),
        stop_reason: StopReason::Pending,
        response_model: None,
        response_id: None,
        raw_stop_reason: None,
        error_message: None,
        error_info: None,
        duration_ms: None,
        metadata: Default::default(),
    };
    if let Some(effort) = effort {
        message
            .metadata
            .insert("providerThinkingLevel".into(), json!(effort));
    }
    SharedAssistantMessage::new(message)
}

pub(in crate::api) fn finish_stream(
    output: SharedAssistantMessage,
    events: EventSender,
    options: &StreamOptions,
    started: Instant,
    result: Result<(), StreamError>,
) {
    let reason = output.update(|message| {
        if let Err(error) = result {
            message.stop_reason = if options
                .signal
                .as_ref()
                .is_some_and(|signal| signal.is_cancelled())
            {
                StopReason::Aborted
            } else {
                StopReason::Error
            };
            message.set_error(error);
        }
        message.duration_ms = Some(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
        message.stop_reason
    });
    let event = if matches!(reason, StopReason::Error | StopReason::Aborted) {
        AssistantMessageEvent::Error {
            reason,
            error: output.clone(),
        }
    } else {
        AssistantMessageEvent::Done {
            reason,
            message: output.clone(),
        }
    };
    events.finish(event, output);
}

pub(in crate::api) fn append_diagnostic(output: &mut AssistantMessage, diagnostic: Value) {
    let diagnostics = output
        .metadata
        .entry("diagnostics")
        .or_insert_with(|| json!([]));
    if let Some(diagnostics) = diagnostics.as_array_mut() {
        diagnostics.push(diagnostic);
    }
}

struct CustomInput {
    property: String,
    buffer: GrammarInput,
    unsent: String,
    closed: bool,
}

impl CustomInput {
    fn new(property: String, input: &str) -> Self {
        let mut buffer = GrammarInput::default();
        let unsent = if input.is_empty() {
            String::new()
        } else {
            buffer.append(&property, input)
        };
        Self {
            property,
            buffer,
            unsent,
            closed: false,
        }
    }

    fn append(&mut self, delta: &str) -> Result<Option<String>, StreamError> {
        if self.closed {
            return Err(self.closed_error());
        }
        let delta = if delta.is_empty() {
            String::new()
        } else {
            self.buffer.append(&self.property, delta)
        };
        Ok(self.send(delta))
    }

    fn close(&mut self, input: Option<&str>) -> Result<Option<String>, StreamError> {
        if self.closed {
            if input.is_none_or(|input| input == self.buffer.input) {
                return Ok(None);
            }
            return Err(self.closed_error());
        }
        let mut delta = String::new();
        if let Some(input) = input {
            let rest = input.strip_prefix(&self.buffer.input).ok_or_else(|| {
                StreamError::new(format!(
                    "grammar tool input for property \"{}\" changed non-monotonically",
                    self.property
                ))
            })?;
            if !rest.is_empty() {
                delta = self.buffer.append(&self.property, rest);
            }
        }
        delta.push_str(&self.buffer.close(&self.property));
        self.closed = true;
        Ok(self.send(delta))
    }

    fn send(&mut self, delta: String) -> Option<String> {
        let sent = std::mem::take(&mut self.unsent) + &delta;
        (!sent.is_empty()).then_some(sent)
    }

    fn closed_error(&self) -> StreamError {
        StreamError::new(format!(
            "grammar tool input for property \"{}\" changed after it was closed",
            self.property
        ))
    }
}

enum SlotKind {
    Thinking,
    Text,
    Function(Box<ToolCallArgumentsStream>),
    Custom(CustomInput),
}

struct Slot {
    index: usize,
    kind: SlotKind,
}

pub(in crate::api) struct ResponsesStream<'a> {
    model: &'a Model,
    output: &'a SharedAssistantMessage,
    events: &'a EventSender,
    grammar: HashMap<String, String>,
    slots: HashMap<u64, Slot>,
    unfinished: IndexSet<usize>,
    reasoning: HashMap<String, usize>,
    saw_terminal: bool,
    tier_pricing: bool,
}

impl<'a> ResponsesStream<'a> {
    pub fn new(
        model: &'a Model,
        output: &'a SharedAssistantMessage,
        events: &'a EventSender,
        grammar: HashMap<String, String>,
    ) -> Self {
        Self {
            model,
            output,
            events,
            grammar,
            slots: HashMap::new(),
            unfinished: IndexSet::new(),
            reasoning: HashMap::new(),
            saw_terminal: false,
            tier_pricing: true,
        }
    }

    pub fn without_tier_pricing(mut self) -> Self {
        self.tier_pricing = false;
        self
    }

    pub fn process(
        &mut self,
        event: &Value,
        request_tier: Option<&str>,
        codex: bool,
    ) -> Result<(), StreamError> {
        let index = event["output_index"].as_u64().unwrap_or(u64::MAX);
        let item = &event["item"];
        let response = &event["response"];
        match event["type"].as_str() {
            Some("response.created") => self.output.update(|output| {
                output.response_id = response["id"].as_str().map(str::to_owned);
            }),
            Some("response.output_item.added") => {
                if let Some(slot) = self.create_slot(item) {
                    self.slots.insert(index, slot);
                }
            }
            Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
                self.text_delta(index, str_or_undefined(event, "delta"), true)
            }
            Some("response.reasoning_summary_part.done") => self.text_delta(index, "\n\n", true),
            Some("response.output_text.delta" | "response.refusal.delta") => {
                self.text_delta(index, str_or_undefined(event, "delta"), false)
            }
            Some("response.function_call_arguments.delta") => {
                self.function_arguments(index, str_or_undefined(event, "delta"), false)
            }
            Some("response.function_call_arguments.done") => {
                self.function_arguments(index, str_or_undefined(event, "arguments"), true)
            }
            Some("response.custom_tool_call_input.delta") => {
                self.custom_input(index, Some(str_or_undefined(event, "delta")), false)?
            }
            Some("response.custom_tool_call_input.done") => {
                self.custom_input(index, event["input"].as_str(), true)?
            }
            Some("response.output_item.done") => self.finish_item(index, item)?,
            Some("response.completed" | "response.incomplete") => {
                self.finalize_response(response, request_tier, codex)?
            }
            Some("error") => {
                return Err(StreamError::new(format!(
                    "Error Code {}: {}",
                    str_or_undefined(event, "code"),
                    str_or_undefined(event, "message")
                )));
            }
            Some("response.failed") => {
                self.output.update(|output| {
                    output.raw_stop_reason = response["status"].as_str().map(str::to_owned)
                });
                let message = if !response["error"].is_null() {
                    let code = nonempty(&response["error"]["code"]).unwrap_or("unknown");
                    let message = nonempty(&response["error"]["message"]).unwrap_or("no message");
                    format!("{code}: {message}")
                } else if let Some(reason) = nonempty(&response["incomplete_details"]["reason"]) {
                    format!("incomplete: {reason}")
                } else {
                    "Unknown error (no error details in response)".into()
                };
                return Err(StreamError::new(message));
            }
            _ => {}
        }
        Ok(())
    }

    fn create_slot(&mut self, item: &Value) -> Option<Slot> {
        let ty = item["type"].as_str()?;
        let (kind, block) = match ty {
            "reasoning" => (
                SlotKind::Thinking,
                AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                }),
            ),
            "message" => {
                self.apply_message_phase(item);
                (SlotKind::Text, AssistantContent::Text("".into()))
            }
            "function_call" | "custom_tool_call" => {
                let name = str_or_undefined(item, "name");
                let (kind, arguments) = if ty == "function_call" {
                    let mut parser = Box::<ToolCallArgumentsStream>::default();
                    let arguments = nonempty(&item["arguments"])
                        .and_then(|text| parser.append_changed(text))
                        .unwrap_or_else(|| json!({}));
                    (SlotKind::Function(parser), arguments)
                } else {
                    let property = self
                        .grammar
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| "input".into());
                    let input =
                        CustomInput::new(property, item["input"].as_str().unwrap_or_default());
                    let arguments = input.buffer.arguments(&input.property);
                    (SlotKind::Custom(input), arguments)
                };
                let id = format!(
                    "{}|{}",
                    str_or_undefined(item, "call_id"),
                    str_or_undefined(item, "id")
                );
                (
                    kind,
                    AssistantContent::ToolCall(ToolCall {
                        id,
                        name: name.into(),
                        arguments,
                        thought_signature: None,
                        namespace: item["namespace"].as_str().map(str::to_owned),
                        arguments_error: None,
                    }),
                )
            }
            _ => return None,
        };
        let content_index = self.output.update(|output| {
            let index = output.content.len();
            output.content.push(block);
            index
        });
        let partial = self.output.clone();
        let event = match kind {
            SlotKind::Thinking => AssistantMessageEvent::ThinkingStart {
                content_index,
                partial,
            },
            SlotKind::Text => AssistantMessageEvent::TextStart {
                content_index,
                partial,
            },
            _ => {
                self.unfinished.insert(content_index);
                AssistantMessageEvent::ToolCallStart {
                    content_index,
                    partial,
                }
            }
        };
        self.events.push(event);
        Some(Slot {
            index: content_index,
            kind,
        })
    }

    fn apply_message_phase(&self, item: &Value) {
        if item["type"] == "message" && item["phase"] == "final_answer" {
            self.output
                .update(|output| output.stop_reason = StopReason::Stop);
        }
    }

    fn text_delta(&self, index: u64, delta: &str, thinking: bool) {
        let Some(slot) = self.slots.get(&index) else {
            return;
        };
        let content_index = slot.index;
        let partial = self.output.clone();
        let delta = delta.to_owned();
        let event = match (&slot.kind, thinking) {
            (SlotKind::Thinking, true) => {
                self.output.update(|output| {
                    if let AssistantContent::Thinking(block) = &mut output.content[content_index] {
                        block.thinking.push_str(&delta);
                    }
                });
                AssistantMessageEvent::ThinkingDelta {
                    content_index,
                    delta,
                    partial,
                }
            }
            (SlotKind::Text, false) => {
                self.output.update(|output| {
                    if let AssistantContent::Text(block) = &mut output.content[content_index] {
                        block.text.push_str(&delta);
                    }
                });
                AssistantMessageEvent::TextDelta {
                    content_index,
                    delta,
                    partial,
                }
            }
            _ => return,
        };
        self.events.push(event);
    }

    fn function_arguments(&mut self, index: u64, text: &str, done: bool) {
        let Some(Slot {
            index,
            kind: SlotKind::Function(parser),
        }) = self.slots.get_mut(&index)
        else {
            return;
        };
        let content_index = *index;
        let (arguments, delta) = if done {
            parser.replace_changed(text)
        } else {
            (parser.append_changed(text), Some(text.into()))
        };
        if let Some(arguments) = arguments {
            set_arguments(self.output, content_index, arguments);
        }
        self.tool_delta(content_index, delta);
    }

    fn custom_input(
        &mut self,
        index: u64,
        text: Option<&str>,
        done: bool,
    ) -> Result<(), StreamError> {
        let Some(Slot {
            index,
            kind: SlotKind::Custom(custom),
        }) = self.slots.get_mut(&index)
        else {
            return Ok(());
        };
        let content_index = *index;
        let delta = if done {
            custom.close(text)?
        } else {
            custom.append(text.unwrap_or_default())?
        };
        set_arguments(
            self.output,
            content_index,
            custom.buffer.arguments(&custom.property),
        );
        self.tool_delta(content_index, delta);
        Ok(())
    }

    fn tool_delta(&self, content_index: usize, delta: Option<String>) {
        if let Some(delta) = delta {
            self.events.push(AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta,
                partial: self.output.clone(),
            });
        }
    }

    fn finish_item(&mut self, index: u64, item: &Value) -> Result<(), StreamError> {
        self.apply_message_phase(item);
        let Some(mut slot) = self.slots.remove(&index).or_else(|| self.create_slot(item)) else {
            return Ok(());
        };
        let content_index = slot.index;
        let partial = self.output.clone();
        let event = match (item["type"].as_str(), &mut slot.kind) {
            (Some("reasoning"), SlotKind::Thinking) => {
                let content = self.output.update(|output| {
                    let AssistantContent::Thinking(block) = &mut output.content[content_index]
                    else {
                        return String::new();
                    };
                    let summary = join_item_text(&item["summary"], "\n\n", |_| "text");
                    let text = if summary.is_empty() {
                        join_item_text(&item["content"], "\n\n", |_| "text")
                    } else {
                        summary
                    };
                    if !text.is_empty() {
                        block.thinking = text;
                    }
                    block.thinking_signature = Some(json_stringify(item));
                    block.thinking.clone()
                });
                self.reasoning
                    .insert(str_or_undefined(item, "id").into(), content_index);
                AssistantMessageEvent::ThinkingEnd {
                    content_index,
                    content,
                    partial,
                }
            }
            (Some("message"), SlotKind::Text) => {
                let content = join_item_text(&item["content"], "", |part| {
                    if part["type"] == "output_text" {
                        "text"
                    } else {
                        "refusal"
                    }
                });
                self.output.update(|output| {
                    if let AssistantContent::Text(block) = &mut output.content[content_index] {
                        let mut signature = json!({"v": 1});
                        if let Some(id) = item.get("id") {
                            signature["id"] = id.clone();
                        }
                        if let Some(phase) = nonempty(&item["phase"]) {
                            signature["phase"] = json!(phase);
                        }
                        block.text.clone_from(&content);
                        block.text_signature = Some(signature.to_string());
                    }
                });
                AssistantMessageEvent::TextEnd {
                    content_index,
                    content,
                    partial,
                }
            }
            (Some("function_call"), SlotKind::Function(parser)) => {
                if let Some(arguments) = nonempty(&item["arguments"]) {
                    parser.replace_changed(arguments);
                }
                let (arguments, arguments_error) = parser.finish();
                self.end_tool(content_index, item, arguments, arguments_error)
            }
            (Some("custom_tool_call"), SlotKind::Custom(custom)) => {
                let delta = custom.close(item["input"].as_str())?;
                let arguments = custom.buffer.arguments(&custom.property);
                set_arguments(self.output, content_index, arguments.clone());
                self.tool_delta(content_index, delta);
                self.end_tool(content_index, item, arguments, None)
            }
            _ => {
                self.slots.insert(index, slot);
                return Ok(());
            }
        };
        self.events.push(event);
        Ok(())
    }

    fn end_tool(
        &mut self,
        content_index: usize,
        item: &Value,
        arguments: Value,
        error: Option<String>,
    ) -> AssistantMessageEvent {
        let tool_call = self.output.update(|output| {
            let block = &mut output.content[content_index];
            if let AssistantContent::ToolCall(call) = block {
                call.arguments = arguments;
                call.arguments_error = error;
                if let Some(namespace) = item["namespace"].as_str() {
                    call.namespace = Some(namespace.into());
                }
            }
            block.clone()
        });
        self.unfinished.shift_remove(&content_index);
        AssistantMessageEvent::ToolCallEnd {
            content_index,
            tool_call,
            partial: self.output.clone(),
        }
    }

    fn finalize_response(
        &mut self,
        response: &Value,
        request_tier: Option<&str>,
        codex: bool,
    ) -> Result<(), StreamError> {
        self.saw_terminal = true;
        self.output.update(|output| {
            self.backfill_reasoning(output, &response["output"]);
            append_reasoning_removals(output, &response["input_transformations"]);
            if let Some(id) = nonempty(&response["id"]) {
                output.response_id = Some(id.into());
            }
            if let Some(usage) = response["usage"].as_object() {
                let usage_value = &response["usage"];
                let cache_read = token_count(&usage_value["input_tokens_details"]["cached_tokens"]);
                let cache_write =
                    token_count(&usage_value["input_tokens_details"]["cache_write_tokens"]);
                output.usage = Usage {
                    input: usage
                        .get("input_tokens")
                        .map_or(0, token_count)
                        .saturating_sub(cache_read)
                        .saturating_sub(cache_write)
                        .max(0),
                    output: token_count(&usage_value["output_tokens"]),
                    cache_read,
                    cache_write,
                    total_tokens: token_count(&usage_value["total_tokens"]),
                    reasoning: Some(token_count(
                        &usage_value["output_tokens_details"]["reasoning_tokens"],
                    )),
                    ..Usage::default()
                };
            }
            output.usage.cost = calculate_cost(self.model, &output.usage);
            let tier = match (response["service_tier"].as_str(), request_tier) {
                (Some("default"), Some("flex" | "priority")) if codex => request_tier,
                (response_tier, _) => response_tier.or(request_tier),
            };
            let service_tier = match (tier, codex) {
                _ if !self.tier_pricing => None,
                (Some("flex"), _) => Some(ResponsesServiceTier::Flex),
                (Some("priority"), _) | (Some("fast"), false) => {
                    Some(ResponsesServiceTier::Priority)
                }
                _ => None,
            };
            let multiplier = service_tier.map_or(1.0, |tier| tier.cost_multiplier(self.model));
            if multiplier != 1.0 {
                let cost = &mut output.usage.cost;
                cost.input *= multiplier;
                cost.output *= multiplier;
                cost.cache_read *= multiplier;
                cost.cache_write *= multiplier;
                cost.total = cost.input + cost.output + cost.cache_read + cost.cache_write;
            }
            let status = response["status"].as_str().filter(|status| {
                !codex
                    || matches!(
                        *status,
                        "completed"
                            | "incomplete"
                            | "failed"
                            | "cancelled"
                            | "queued"
                            | "in_progress"
                    )
            });
            let incomplete = nonempty(&response["incomplete_details"]["reason"]);
            output.raw_stop_reason = if let Some(reason) = incomplete {
                Some(format!("{}.{reason}", status.unwrap_or("undefined")))
            } else {
                status.map(str::to_owned)
            };
            let (reason, error) = map_stop_reason(status, incomplete)?;
            output.stop_reason = if reason == StopReason::Stop
                && output
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)))
            {
                StopReason::ToolUse
            } else {
                reason
            };
            output.error_message = error;
            if codex && let Some(end_turn) = response["end_turn"].as_bool() {
                output.metadata.insert("endTurn".into(), json!(end_turn));
            }
            Ok(())
        })
    }

    fn backfill_reasoning(&self, output: &mut AssistantMessage, items: &Value) {
        for item in items.as_array().into_iter().flatten() {
            if item["type"] == "reasoning"
                && let Some(encrypted) = nonempty(&item["encrypted_content"])
                && let Some(index) = self.reasoning.get(str_or_undefined(item, "id"))
                && let AssistantContent::Thinking(block) = &mut output.content[*index]
                && let Some(signature) = &mut block.thinking_signature
                && let Ok(mut stored) = serde_json::from_str::<Value>(signature)
                && nonempty(&stored["encrypted_content"]).is_none()
            {
                stored["encrypted_content"] = json!(encrypted);
                *signature = json_stringify(&stored);
            }
        }
    }

    pub fn finish(&self, codex: bool, aborted: bool) -> Result<(), StreamError> {
        self.finish_with(
            if codex {
                "Codex stream ended without a stop reason"
            } else {
                "OpenAI Responses stream ended without a stop reason"
            },
            aborted,
        )
    }

    pub fn finish_with(&self, pending_message: &str, aborted: bool) -> Result<(), StreamError> {
        if !self.saw_terminal {
            return Err(StreamError::new(
                "OpenAI Responses stream ended before a terminal response event",
            )
            .with_kind(StreamErrorKind::Interrupted));
        }
        self.output.read(|output| {
            if output.stop_reason == StopReason::ToolUse
                && let Some(index) = self.unfinished.first()
                && let AssistantContent::ToolCall(call) = &output.content[*index]
            {
                return Err(StreamError::new(format!(
                    "OpenAI Responses stream completed with an unfinished tool call: {} ({})",
                    call.name, call.id
                )));
            }
            if aborted {
                return Err(StreamError::new("Request was aborted"));
            }
            match output.stop_reason {
                StopReason::Pending => {
                    Err(StreamError::new(pending_message).with_kind(StreamErrorKind::Interrupted))
                }
                StopReason::Aborted | StopReason::Error => {
                    Err(output.stream_error("An unknown error occurred"))
                }
                _ => Ok(()),
            }
        })
    }
}

fn set_arguments(output: &SharedAssistantMessage, index: usize, arguments: Value) {
    output.update(|output| {
        if let AssistantContent::ToolCall(block) = &mut output.content[index] {
            block.arguments = arguments;
        }
    });
}

fn append_reasoning_removals(output: &mut AssistantMessage, transformations: &Value) {
    let removed: Vec<_> = transformations
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            if item["type"] != "reasoning"
                || item["action"] != "removed"
                || item["reason"] == "turn_boundary"
            {
                return None;
            }
            let fields = ["type", "id", "action", "reason"];
            Some(Value::Object(
                fields
                    .into_iter()
                    .filter_map(|key| item.get(key).map(|value| (key.into(), value.clone())))
                    .collect(),
            ))
        })
        .collect();
    if !removed.is_empty() {
        append_diagnostic(
            output,
            json!({
                "type": "openai_input_transformations", "timestamp": now_ms(),
                "details": {"transformations": removed},
            }),
        );
    }
}

fn join_item_text(
    value: &Value,
    separator: &str,
    field: impl Fn(&Value) -> &'static str,
) -> String {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| part[field(part)].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(separator)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn str_or_undefined<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("undefined")
}

fn token_count(value: &Value) -> i64 {
    value.as_i64().unwrap_or_default()
}

fn map_stop_reason(
    status: Option<&str>,
    incomplete: Option<&str>,
) -> Result<(StopReason, Option<String>), StreamError> {
    Ok(match status {
        None | Some("" | "completed" | "in_progress" | "queued") => (StopReason::Stop, None),
        Some("incomplete") if incomplete == Some("max_output_tokens") => (StopReason::Length, None),
        Some("incomplete") => (
            StopReason::Error,
            Some(incomplete.map_or_else(
                || "Response incomplete without a provider reason".into(),
                |reason| format!("Response incomplete: {reason}"),
            )),
        ),
        Some("failed" | "cancelled") => (StopReason::Error, None),
        Some(status) => return Err(StreamError::new(format!("Unhandled stop reason: {status}"))),
    })
}
