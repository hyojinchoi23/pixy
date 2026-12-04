use serde_json::{Value, json};

use super::{
    format_google_prompt_block_error, is_thinking_part, map_stop_reason, retain_thought_signature,
    transport::GoogleSse,
};
use crate::{
    api::openai_responses_shared::json_stringify,
    models::calculate_cost,
    types::{
        AssistantContent, AssistantMessageEvent, Model, SharedAssistantMessage, StopReason,
        StreamError, StreamErrorKind, StreamOptions, TextContent, ThinkingContent, ToolCall,
    },
    utils::event_stream::{EventSender, now_ms},
};

#[derive(Clone, Copy)]
enum Current {
    Text(usize),
    Thinking(usize),
}

struct Consumer<'a> {
    model: &'a Model,
    output: &'a SharedAssistantMessage,
    events: &'a EventSender,
    tool_call_counter: u64,
}

fn count(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .unwrap_or(0)
}

impl Consumer<'_> {
    fn finish_block(&self, current: Current) {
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

    fn text_part(&self, part: &Value, text: &str, current: &mut Option<Current>) {
        let thinking = is_thinking_part(part);
        let reuse = matches!(
            (*current, thinking),
            (Some(Current::Thinking(_)), true) | (Some(Current::Text(_)), false)
        );
        if !reuse {
            if let Some(previous) = current.take() {
                self.finish_block(previous);
            }
            if thinking {
                let index = self.push_block(AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                }));
                *current = Some(Current::Thinking(index));
                self.events.push(AssistantMessageEvent::ThinkingStart {
                    content_index: index,
                    partial: self.output.clone(),
                });
            } else {
                let index = self.push_block(AssistantContent::Text(TextContent::from("")));
                *current = Some(Current::Text(index));
                self.events.push(AssistantMessageEvent::TextStart {
                    content_index: index,
                    partial: self.output.clone(),
                });
            }
        }
        let signature = part["thoughtSignature"].as_str();
        match *current {
            Some(Current::Thinking(index)) => {
                self.output.update(|output| {
                    if let Some(AssistantContent::Thinking(block)) = output.content.get_mut(index) {
                        block.thinking.push_str(text);
                        block.thinking_signature = retain_thought_signature(
                            block.thinking_signature.as_deref(),
                            signature,
                        );
                    }
                });
                self.events.push(AssistantMessageEvent::ThinkingDelta {
                    content_index: index,
                    delta: text.to_owned(),
                    partial: self.output.clone(),
                });
            }
            Some(Current::Text(index)) => {
                self.output.update(|output| {
                    if let Some(AssistantContent::Text(block)) = output.content.get_mut(index) {
                        block.text.push_str(text);
                        block.text_signature =
                            retain_thought_signature(block.text_signature.as_deref(), signature);
                    }
                });
                self.events.push(AssistantMessageEvent::TextDelta {
                    content_index: index,
                    delta: text.to_owned(),
                    partial: self.output.clone(),
                });
            }
            None => {}
        }
    }

    fn function_call(&mut self, part: &Value, call: &Value, current: &mut Option<Current>) {
        if let Some(previous) = current.take() {
            self.finish_block(previous);
        }
        let name = call["name"].as_str().filter(|name| !name.is_empty());
        let provided = call["id"].as_str().filter(|id| !id.is_empty());
        let duplicate = provided.is_some_and(|provided| {
            self.output.read(|output| {
                output.content.iter().any(
                    |block| matches!(block, AssistantContent::ToolCall(call) if call.id == provided),
                )
            })
        });
        let id = match provided {
            Some(provided) if !duplicate => provided.to_owned(),
            _ => {
                self.tool_call_counter += 1;
                format!(
                    "{}_{}_{}",
                    call["name"].as_str().unwrap_or("undefined"),
                    now_ms(),
                    self.tool_call_counter
                )
            }
        };
        let arguments = call
            .get("args")
            .filter(|args| !args.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let tool_call = ToolCall {
            id,
            name: name.unwrap_or_default().to_owned(),
            arguments,
            thought_signature: part["thoughtSignature"]
                .as_str()
                .filter(|signature| !signature.is_empty())
                .map(str::to_owned),
            namespace: None,
            arguments_error: None,
        };
        let delta = json_stringify(&tool_call.arguments);
        let block = AssistantContent::ToolCall(tool_call);
        let index = self.push_block(block.clone());
        self.events.push(AssistantMessageEvent::ToolCallStart {
            content_index: index,
            partial: self.output.clone(),
        });
        self.events.push(AssistantMessageEvent::ToolCallDelta {
            content_index: index,
            delta,
            partial: self.output.clone(),
        });
        self.events.push(AssistantMessageEvent::ToolCallEnd {
            content_index: index,
            tool_call: block,
            partial: self.output.clone(),
        });
    }

    fn usage(&self, metadata: &Value) {
        let prompt = count(&metadata["promptTokenCount"]);
        let cached = count(&metadata["cachedContentTokenCount"]);
        let candidates = count(&metadata["candidatesTokenCount"]);
        let thoughts = count(&metadata["thoughtsTokenCount"]);
        self.output.update(|output| {
            output.usage = Default::default();
            output.usage.input = prompt - cached;
            output.usage.output = candidates + thoughts;
            output.usage.cache_read = cached;
            output.usage.cache_write = 0;
            output.usage.reasoning = Some(thoughts);
            output.usage.total_tokens = count(&metadata["totalTokenCount"]);
            output.usage.cost = calculate_cost(self.model, &output.usage);
        });
    }
}

pub(in crate::api) async fn consume_stream(
    model: &Model,
    label: &str,
    output: &SharedAssistantMessage,
    events: &EventSender,
    mut sse: GoogleSse,
    options: &StreamOptions,
) -> Result<(), StreamError> {
    let signal = options.signal.as_ref();
    let mut consumer = Consumer {
        model,
        output,
        events,
        tool_call_counter: 0,
    };
    let mut current: Option<Current> = None;
    let mut received = 0_u64;
    let mut prompt_block_error: Option<String> = None;

    while let Some(chunk) = sse.next(signal).await? {
        if let Some(hooks) = &options.hooks {
            hooks.on_provider_stream_event(&chunk, model).await?;
        }
        received += 1;
        let feedback = &chunk["promptFeedback"];
        if feedback["blockReason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
            && prompt_block_error.is_none()
        {
            prompt_block_error = Some(format_google_prompt_block_error(label, feedback));
        }
        if let Some(response_id) = chunk["responseId"].as_str() {
            output.update(|output| {
                if output.response_id.as_deref().is_none_or(str::is_empty) {
                    output.response_id = Some(response_id.to_owned());
                }
            });
        }
        let candidate = chunk["candidates"]
            .as_array()
            .and_then(|candidates| candidates.first())
            .unwrap_or(&Value::Null);
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for part in parts {
                if let Some(text) = part["text"].as_str() {
                    consumer.text_part(part, text, &mut current);
                }
                if let Some(call) = part.get("functionCall").filter(|call| call.is_object()) {
                    consumer.function_call(part, call, &mut current);
                }
            }
        }

        if let Some(reason) = candidate["finishReason"]
            .as_str()
            .filter(|reason| !reason.is_empty())
        {
            let stop = map_stop_reason(reason)?;
            output.update(|output| {
                output.raw_stop_reason = Some(reason.to_owned());
                output.stop_reason = stop;
                if output
                    .content
                    .iter()
                    .any(|block| matches!(block, AssistantContent::ToolCall(_)))
                    && output.stop_reason == StopReason::Stop
                {
                    output.stop_reason = StopReason::ToolUse;
                }
            });
        }

        if chunk.get("usageMetadata").is_some_and(Value::is_object) {
            consumer.usage(&chunk["usageMetadata"]);
        }
    }

    if let Some(previous) = current.take() {
        consumer.finish_block(previous);
    }
    if signal.is_some_and(|signal| signal.is_cancelled()) {
        return Err(StreamError::new("Request was aborted"));
    }
    let (stop_reason, raw_stop_reason) =
        output.read(|output| (output.stop_reason, output.raw_stop_reason.clone()));
    if stop_reason == StopReason::Pending {
        if let Some(error) = prompt_block_error {
            return Err(StreamError::new(error));
        }
        let noun = if received == 1 { "chunk" } else { "chunks" };
        return Err(StreamError::new(format!(
            "{label} stream ended without a finish reason after receiving {received} {noun}"
        ))
        .with_kind(StreamErrorKind::Interrupted));
    }
    if matches!(stop_reason, StopReason::Aborted | StopReason::Error) {
        return Err(match raw_stop_reason {
            Some(reason) if !reason.is_empty() => {
                StreamError::new(format!("Provider stopped with: {reason}"))
                    .with_provider_stop(&reason, &["error", "malformed_response"])
            }
            _ => StreamError::new("An unknown error occurred"),
        });
    }
    Ok(())
}
