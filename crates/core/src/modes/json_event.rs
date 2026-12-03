use pixy_agent::types::AgentMessage;
use pixy_ai::types::{AssistantContent, AssistantMessageEvent, Message};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::{
    core::{
        agent_session::{
            AgentSessionEvent, CompactionEventReason, SummarizationSource, thinking_level_name,
        },
        compaction::CompactionResult,
    },
    utils::json::stringify_compact,
};

#[derive(Debug, Error)]
pub enum JsonEventError {
    #[error("message_update message is not an assistant message")]
    NotAssistantMessage,
    #[error("toolcall_start content at index {0} is not a tool call")]
    NotToolCall(usize),
    #[error("{0}")]
    Serialize(#[from] serde_json::Error),
}

fn value_of(value: &impl serde::Serialize) -> Result<Value, JsonEventError> {
    Ok(serde_json::to_value(value)?)
}

fn reason_name(reason: CompactionEventReason) -> &'static str {
    match reason {
        CompactionEventReason::Manual => "manual",
        CompactionEventReason::Threshold => "threshold",
        CompactionEventReason::Overflow => "overflow",
    }
}

fn to_json_assistant_message_event(event: &AssistantMessageEvent) -> Result<Value, JsonEventError> {
    let mut wire = Map::new();
    let index = |content_index: &usize| ("contentIndex", json!(content_index));
    let (kind, fields): (&str, Vec<(&str, Value)>) = match event {
        AssistantMessageEvent::Start { .. } => ("start", Vec::new()),
        AssistantMessageEvent::TextStart { content_index, .. } => {
            ("text_start", vec![index(content_index)])
        }
        AssistantMessageEvent::TextDelta {
            content_index,
            delta,
            ..
        } => (
            "text_delta",
            vec![index(content_index), ("delta", json!(delta))],
        ),
        AssistantMessageEvent::TextEnd {
            content_index,
            content,
            ..
        } => (
            "text_end",
            vec![index(content_index), ("content", json!(content))],
        ),
        AssistantMessageEvent::ThinkingStart { content_index, .. } => {
            ("thinking_start", vec![index(content_index)])
        }
        AssistantMessageEvent::ThinkingDelta {
            content_index,
            delta,
            ..
        } => (
            "thinking_delta",
            vec![index(content_index), ("delta", json!(delta))],
        ),
        AssistantMessageEvent::ThinkingEnd {
            content_index,
            content,
            ..
        } => (
            "thinking_end",
            vec![index(content_index), ("content", json!(content))],
        ),
        AssistantMessageEvent::ToolCallStart {
            content_index,
            partial,
        } => {
            let (id, name) = partial
                .read(|message| match message.content.get(*content_index) {
                    Some(AssistantContent::ToolCall(call)) => {
                        Some((call.id.clone(), call.name.clone()))
                    }
                    _ => None,
                })
                .ok_or(JsonEventError::NotToolCall(*content_index))?;
            (
                "toolcall_start",
                vec![
                    index(content_index),
                    ("id", Value::String(id)),
                    ("toolName", Value::String(name)),
                ],
            )
        }
        AssistantMessageEvent::ToolCallDelta {
            content_index,
            delta,
            ..
        } => (
            "toolcall_delta",
            vec![index(content_index), ("delta", json!(delta))],
        ),
        AssistantMessageEvent::ToolCallEnd {
            content_index,
            tool_call,
            ..
        } => (
            "toolcall_end",
            vec![index(content_index), ("toolCall", value_of(tool_call)?)],
        ),
        AssistantMessageEvent::Done { reason, message } => (
            "done",
            vec![
                ("reason", value_of(reason)?),
                ("message", value_of(message)?),
            ],
        ),
        AssistantMessageEvent::Error { reason, error } => (
            "error",
            vec![("reason", value_of(reason)?), ("error", value_of(error)?)],
        ),
    };
    wire.insert("type".into(), json!(kind));
    for (name, value) in fields {
        wire.insert(name.into(), value);
    }
    Ok(Value::Object(wire))
}

fn assistant_usage(message: &AgentMessage) -> Result<Value, JsonEventError> {
    match message {
        AgentMessage::Llm(Message::Assistant(message)) => value_of(&message.usage),
        AgentMessage::Partial(message) => message.read(|message| value_of(&message.usage)),
        _ => Err(JsonEventError::NotAssistantMessage),
    }
}

pub fn compaction_result_value(result: &CompactionResult) -> Result<Value, JsonEventError> {
    let mut wire = object([
        ("summary", json!(result.summary)),
        ("firstKeptEntryId", json!(result.first_kept_entry_id)),
        ("tokensBefore", json!(result.tokens_before)),
    ]);
    if let Some(tokens) = result.estimated_tokens_after {
        wire.insert("estimatedTokensAfter".into(), json!(tokens));
    }
    if let Some(usage) = &result.usage {
        wire.insert("usage".into(), value_of(usage)?);
    }
    if let Some(details) = &result.details {
        wire.insert("details".into(), details.clone());
    }
    Ok(Value::Object(wire))
}

fn with_parent(mut wire: Map<String, Value>, parent_tool_call_id: &Option<String>) -> Value {
    if let Some(parent) = parent_tool_call_id {
        wire.insert("parentToolCallId".into(), Value::String(parent.clone()));
    }
    Value::Object(wire)
}

fn object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Wire form of a session event for the JSON and RPC stdout protocols. A `message_update` loses its
/// cumulative message and `partial` snapshots: `message_start` provides the initial message, deltas
/// build it, and `message_end` provides the final one. Usage, tool-call ids and tool names stay
/// because their size is constant.
pub fn to_json_event(event: &AgentSessionEvent) -> Result<Value, JsonEventError> {
    Ok(match event {
        AgentSessionEvent::AgentStart => json!({"type": "agent_start"}),
        AgentSessionEvent::AgentEnd {
            messages,
            will_retry,
        } => json!({
            "type": "agent_end",
            "messages": value_of(messages)?,
            "willRetry": will_retry,
        }),
        AgentSessionEvent::TurnStart => json!({"type": "turn_start"}),
        AgentSessionEvent::TurnEnd {
            message,
            tool_results,
        } => json!({
            "type": "turn_end",
            "message": value_of(message)?,
            "toolResults": value_of(tool_results)?,
        }),
        AgentSessionEvent::MessageStart { message } => {
            json!({"type": "message_start", "message": value_of(message)?})
        }
        AgentSessionEvent::MessageUpdate {
            message,
            assistant_message_event,
        } => json!({
            "type": "message_update",
            "usage": assistant_usage(message)?,
            "assistantMessageEvent": to_json_assistant_message_event(assistant_message_event)?,
        }),
        AgentSessionEvent::MessageEnd { message } => {
            json!({"type": "message_end", "message": value_of(message)?})
        }
        AgentSessionEvent::ToolExecutionStart {
            tool_call_id,
            tool_name,
            args,
            parent_tool_call_id,
        } => with_parent(
            object([
                ("type", json!("tool_execution_start")),
                ("toolCallId", json!(tool_call_id)),
                ("toolName", json!(tool_name)),
                ("args", args.clone()),
            ]),
            parent_tool_call_id,
        ),
        AgentSessionEvent::ToolExecutionUpdate {
            tool_call_id,
            tool_name,
            args,
            partial_result,
            parent_tool_call_id,
        } => with_parent(
            object([
                ("type", json!("tool_execution_update")),
                ("toolCallId", json!(tool_call_id)),
                ("toolName", json!(tool_name)),
                ("args", args.clone()),
                ("partialResult", value_of(partial_result)?),
            ]),
            parent_tool_call_id,
        ),
        AgentSessionEvent::ToolExecutionEnd {
            tool_call_id,
            tool_name,
            result,
            is_error,
            duration_ms,
            parent_tool_call_id,
        } => {
            let mut wire = object([
                ("type", json!("tool_execution_end")),
                ("toolCallId", json!(tool_call_id)),
                ("toolName", json!(tool_name)),
                ("result", value_of(result)?),
                ("isError", json!(is_error)),
            ]);
            if let Some(duration_ms) = duration_ms {
                wire.insert("durationMs".into(), json!(duration_ms));
            }
            with_parent(wire, parent_tool_call_id)
        }
        AgentSessionEvent::AgentSettled { aborted } => {
            json!({"type": "agent_settled", "aborted": aborted})
        }
        AgentSessionEvent::QueueUpdate {
            steering,
            follow_up,
        } => json!({"type": "queue_update", "steering": steering, "followUp": follow_up}),
        AgentSessionEvent::CompactionStart { reason } => {
            json!({"type": "compaction_start", "reason": reason_name(*reason)})
        }
        AgentSessionEvent::CompactionEnd {
            reason,
            result,
            aborted,
            will_retry,
            error_message,
        } => {
            let mut wire = object([
                ("type", json!("compaction_end")),
                ("reason", json!(reason_name(*reason))),
            ]);
            if let Some(result) = result {
                wire.insert("result".into(), compaction_result_value(result)?);
            }
            wire.insert("aborted".into(), json!(aborted));
            wire.insert("willRetry".into(), json!(will_retry));
            if let Some(message) = error_message {
                wire.insert("errorMessage".into(), json!(message));
            }
            Value::Object(wire)
        }
        AgentSessionEvent::EntryAppended { entry } => {
            json!({"type": "entry_appended", "entry": (**entry).clone()})
        }
        AgentSessionEvent::SessionInfoChanged { name } => match name {
            Some(name) => json!({"type": "session_info_changed", "name": name}),
            None => json!({"type": "session_info_changed"}),
        },
        AgentSessionEvent::ThinkingLevelChanged { level } => {
            json!({"type": "thinking_level_changed", "level": thinking_level_name(*level)})
        }
        AgentSessionEvent::AutoRetryStart {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => json!({
            "type": "auto_retry_start",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        }),
        AgentSessionEvent::AutoRetryEnd {
            success,
            attempt,
            final_error,
        } => {
            let mut wire = object([
                ("type", json!("auto_retry_end")),
                ("success", json!(success)),
                ("attempt", json!(attempt)),
            ]);
            if let Some(error) = final_error {
                wire.insert("finalError".into(), json!(error));
            }
            Value::Object(wire)
        }
        AgentSessionEvent::SummarizationRetryScheduled {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => json!({
            "type": "summarization_retry_scheduled",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        }),
        AgentSessionEvent::SummarizationRetryAttemptStart { source } => match source {
            SummarizationSource::BranchSummary => {
                json!({"type": "summarization_retry_attempt_start", "source": "branchSummary"})
            }
            SummarizationSource::Compaction(reason) => json!({
                "type": "summarization_retry_attempt_start",
                "source": "compaction",
                "reason": reason_name(*reason),
            }),
        },
        AgentSessionEvent::SummarizationRetryFinished => {
            json!({"type": "summarization_retry_finished"})
        }
        AgentSessionEvent::BashExecutionUpdate { id, delta } => {
            let mut wire = object([("type", json!("bash_execution_update"))]);
            if let Some(id) = id {
                wire.insert("id".into(), json!(id));
            }
            wire.insert("delta".into(), json!(delta));
            Value::Object(wire)
        }
    })
}

/// One output line of the JSON protocol, without the trailing newline.
pub fn stringify_json_event(event: &AgentSessionEvent) -> Result<String, JsonEventError> {
    Ok(stringify_compact(&to_json_event(event)?)?)
}
