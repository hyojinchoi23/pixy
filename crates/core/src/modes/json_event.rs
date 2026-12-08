use pixy_agent::types::AgentMessage;
use pixy_ai::types::{
    AssistantContent, AssistantMessageEvent, Message, SharedAssistantMessage, StopReason,
};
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

pub enum SessionEventSnapshot<'a> {
    Event(&'a AgentSessionEvent),
    MessageStart { assistant: Option<Value> },
    MessageUpdate(AssistantUpdate<'a>),
}

pub struct AssistantUpdate<'a> {
    pub usage: Value,
    pub delta: AssistantDelta<'a>,
}

#[derive(serde::Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AssistantDelta<'a> {
    Start,
    TextStart {
        content_index: usize,
    },
    TextDelta {
        content_index: usize,
        delta: &'a str,
    },
    TextEnd {
        content_index: usize,
        content: &'a str,
    },
    ThinkingStart {
        content_index: usize,
    },
    ThinkingDelta {
        content_index: usize,
        delta: &'a str,
    },
    ThinkingEnd {
        content_index: usize,
        content: &'a str,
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
        delta: &'a str,
    },
    #[serde(rename = "toolcall_end")]
    ToolCallEnd {
        content_index: usize,
        tool_call: Value,
    },
    Done {
        reason: StopReason,
        message: Value,
    },
    Error {
        reason: StopReason,
        error: Value,
    },
}

impl<'a> AssistantUpdate<'a> {
    fn capture(
        message: &AgentMessage,
        event: &'a AssistantMessageEvent,
    ) -> Result<Self, JsonEventError> {
        let usage = assistant_usage(message)?;
        let delta = match event {
            AssistantMessageEvent::Start { .. } => AssistantDelta::Start,
            AssistantMessageEvent::TextStart { content_index, .. } => AssistantDelta::TextStart {
                content_index: *content_index,
            },
            AssistantMessageEvent::TextDelta {
                content_index,
                delta,
                ..
            } => AssistantDelta::TextDelta {
                content_index: *content_index,
                delta,
            },
            AssistantMessageEvent::TextEnd {
                content_index,
                content,
                ..
            } => AssistantDelta::TextEnd {
                content_index: *content_index,
                content,
            },
            AssistantMessageEvent::ThinkingStart { content_index, .. } => {
                AssistantDelta::ThinkingStart {
                    content_index: *content_index,
                }
            }
            AssistantMessageEvent::ThinkingDelta {
                content_index,
                delta,
                ..
            } => AssistantDelta::ThinkingDelta {
                content_index: *content_index,
                delta,
            },
            AssistantMessageEvent::ThinkingEnd {
                content_index,
                content,
                ..
            } => AssistantDelta::ThinkingEnd {
                content_index: *content_index,
                content,
            },
            AssistantMessageEvent::ToolCallStart {
                content_index,
                partial,
            } => {
                let (id, tool_name) = tool_call_identity(partial, *content_index)?;
                AssistantDelta::ToolCallStart {
                    content_index: *content_index,
                    id,
                    tool_name,
                }
            }
            AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta,
                ..
            } => AssistantDelta::ToolCallDelta {
                content_index: *content_index,
                delta,
            },
            AssistantMessageEvent::ToolCallEnd {
                content_index,
                tool_call,
                ..
            } => AssistantDelta::ToolCallEnd {
                content_index: *content_index,
                tool_call: value_of(tool_call)?,
            },
            AssistantMessageEvent::Done { reason, message } => AssistantDelta::Done {
                reason: *reason,
                message: value_of(message)?,
            },
            AssistantMessageEvent::Error { reason, error } => AssistantDelta::Error {
                reason: *reason,
                error: value_of(error)?,
            },
        };
        Ok(Self { usage, delta })
    }

    fn wire(&self) -> Result<Value, JsonEventError> {
        Ok(Value::Object(object([
            ("type", json!("message_update")),
            ("usage", self.usage.clone()),
            ("assistantMessageEvent", value_of(&self.delta)?),
        ])))
    }
}

fn tool_call_identity(
    partial: &SharedAssistantMessage,
    content_index: usize,
) -> Result<(String, String), JsonEventError> {
    partial
        .read(|message| match message.content.get(content_index) {
            Some(AssistantContent::ToolCall(call)) => Some((call.id.clone(), call.name.clone())),
            _ => None,
        })
        .ok_or(JsonEventError::NotToolCall(content_index))
}

fn assistant_usage(message: &AgentMessage) -> Result<Value, JsonEventError> {
    match message {
        AgentMessage::Llm(Message::Assistant(message)) => value_of(&message.usage),
        AgentMessage::Partial(message) => message.read(|message| value_of(&message.usage)),
        _ => Err(JsonEventError::NotAssistantMessage),
    }
}

pub fn is_snapshot_assistant(message: &AgentMessage) -> bool {
    message.is_assistant()
        || matches!(message, AgentMessage::Custom(value) if value["role"] == "assistant")
}

fn message_start_wire(message: Value) -> Value {
    Value::Object(object([
        ("type", json!("message_start")),
        ("message", message),
    ]))
}

pub fn capture_session_event(
    event: &AgentSessionEvent,
) -> Result<(SessionEventSnapshot<'_>, Value), JsonEventError> {
    match event {
        AgentSessionEvent::MessageStart { message } => {
            let captured = value_of(message)?;
            let assistant = is_snapshot_assistant(message).then(|| captured.clone());
            Ok((
                SessionEventSnapshot::MessageStart { assistant },
                message_start_wire(captured),
            ))
        }
        AgentSessionEvent::MessageUpdate {
            message,
            assistant_message_event,
        } => {
            let update = AssistantUpdate::capture(message, assistant_message_event)?;
            let wire = update.wire()?;
            Ok((SessionEventSnapshot::MessageUpdate(update), wire))
        }
        _ => Ok((SessionEventSnapshot::Event(event), to_json_event(event)?)),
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
        AgentSessionEvent::MessageStart { message } => message_start_wire(value_of(message)?),
        AgentSessionEvent::MessageUpdate {
            message,
            assistant_message_event,
        } => AssistantUpdate::capture(message, assistant_message_event)?.wire()?,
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
