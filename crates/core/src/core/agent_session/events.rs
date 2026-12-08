use std::sync::Arc;

use pixy_agent::types::{AgentEvent, AgentMessage, CancellationToken};
use pixy_ai::{
    types::{Message, StopReason, StreamError},
    utils::event_stream::now_ms,
};
use serde_json::{Value, json};

use crate::core::{
    compaction::combine_usage,
    extensions::{
        AgentEndEvent, AgentSettledEvent, AgentStartEvent, MessageEndEvent, MessageStartEvent,
        MessageUpdateEvent, ToolExecutionEndEvent, ToolExecutionStartEvent,
        ToolExecutionUpdateEvent, ToolInvocation, TurnStartEvent,
    },
    messages::AgentMessage as CoreMessage,
};

use super::{
    convert::{as_assistant, from_core, from_value, message_ptr, message_text, role, to_core},
    meter::METER_ROLE,
    session::Inner,
    types::AgentSessionEvent,
};

impl Inner {
    pub(super) fn subscribe_agent(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let listener: pixy_agent::AgentListener =
            Arc::new(move |(event, _signal): (AgentEvent, CancellationToken)| {
                let weak = weak.clone();
                Box::pin(async move {
                    match weak.upgrade() {
                        Some(inner) => inner.handle_agent_event(event).await,
                        None => Ok(()),
                    }
                })
            });
        let unsubscribe = self.agent.subscribe(listener);
        *self.unsubscribe_agent.lock() = Some(Box::new(unsubscribe));
    }

    pub(super) async fn handle_agent_event(
        self: &Arc<Self>,
        event: AgentEvent,
    ) -> Result<(), StreamError> {
        let mut event = event;
        if matches!(event, AgentEvent::AgentStart) {
            self.state.lock().entry_ids_by_message.clear();
        }
        if matches!(event, AgentEvent::AgentStart) && self.state.lock().agent_run_abort_requested {
            self.agent.abort();
        }
        if let AgentEvent::MessageStart { message } = &event
            && role(message) == "user"
        {
            self.on_user_message_start(message);
            if let Some(normalized) = self.normalize_queued_message(message).await {
                event = AgentEvent::MessageStart {
                    message: normalized,
                };
            }
        }
        if let AgentEvent::MessageStart { message } = &event
            && role(message) == "toolResult"
            && let Some(enriched) = self.enrich_tool_result(message)
        {
            event = AgentEvent::MessageStart { message: enriched };
        }
        if let AgentEvent::MessageEnd { message } = &event
            && let Some(ptr) = message_ptr(message)
            && let Some(normalized) = self.state.lock().normalized_queued_messages.remove(&ptr)
        {
            self.agent.replace_message(message, normalized.clone());
            event = AgentEvent::MessageEnd {
                message: normalized,
            };
        }
        let received = match &event {
            AgentEvent::MessageEnd { message } => Some(message.clone()),
            _ => None,
        };
        if let Some(received) = &received
            && let Some(enriched) = self.enriched_for(received)
        {
            self.agent.replace_message(received, enriched.clone());
            event = AgentEvent::MessageEnd { message: enriched };
        }
        if matches!(
            event,
            AgentEvent::TurnEnd { .. } | AgentEvent::AgentEnd { .. }
        ) {
            event = self.apply_replacements(event);
        }

        let replacement = self.emit_extension_event(&event).await;
        if let (AgentEvent::MessageEnd { message }, Some(replacement)) = (&event, &replacement) {
            self.agent.replace_message(message, replacement.clone());
        }
        if let (Some(received), AgentEvent::MessageEnd { message }) = (&received, &event) {
            let effective = replacement.clone().unwrap_or_else(|| message.clone());
            if let Some(ptr) = message_ptr(received)
                && message_ptr(&effective) != Some(ptr)
            {
                self.state
                    .lock()
                    .replaced_messages
                    .insert(ptr, (received.clone(), effective));
            }
        }

        let public = self.to_session_event(&event, replacement.as_ref());
        self.emit(public);

        let mut persisted = Ok(());
        if let AgentEvent::MessageEnd { message } = &event {
            let effective = replacement.unwrap_or_else(|| message.clone());
            persisted = self.persist_message(message, &effective);
        }
        if matches!(event, AgentEvent::AgentEnd { .. }) {
            let mut state = self.state.lock();
            state.nested_calls.clear();
            state.replaced_messages.clear();
        }
        if matches!(event, AgentEvent::TurnEnd { .. }) {
            self.flush_pending_custom_messages();
        }
        persisted
    }

    fn on_user_message_start(&self, message: &AgentMessage) {
        self.state.lock().overflow_recovery_attempted = false;
        let text = message_text(message);
        let queue_changed = {
            let mut state = self.state.lock();
            if let Some(index) = state
                .steering_messages
                .iter()
                .position(|item| *item == text)
            {
                state.steering_messages.remove(index);
                true
            } else if let Some(index) = state
                .follow_up_messages
                .iter()
                .position(|item| *item == text)
            {
                state.follow_up_messages.remove(index);
                true
            } else {
                false
            }
        };
        if queue_changed {
            self.emit_queue_update();
        }
    }

    pub(super) fn emit_queue_update(&self) {
        let (steering, follow_up) = {
            let state = self.state.lock();
            (
                state.steering_messages.clone(),
                state.follow_up_messages.clone(),
            )
        };
        self.emit(AgentSessionEvent::QueueUpdate {
            steering,
            follow_up,
        });
    }

    fn to_session_event(
        &self,
        event: &AgentEvent,
        replacement: Option<&AgentMessage>,
    ) -> AgentSessionEvent {
        match event {
            AgentEvent::AgentStart => AgentSessionEvent::AgentStart,
            AgentEvent::AgentEnd { messages } => AgentSessionEvent::AgentEnd {
                messages: messages.clone(),
                will_retry: self.will_retry_after_agent_end(messages),
            },
            AgentEvent::TurnStart => AgentSessionEvent::TurnStart,
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => AgentSessionEvent::TurnEnd {
                message: message.clone(),
                tool_results: tool_results.clone(),
            },
            AgentEvent::MessageStart { message } => AgentSessionEvent::MessageStart {
                message: message.clone(),
            },
            AgentEvent::MessageUpdate {
                message,
                assistant_message_event,
            } => AgentSessionEvent::MessageUpdate {
                message: message.clone(),
                assistant_message_event: assistant_message_event.clone(),
            },
            AgentEvent::MessageEnd { message } => AgentSessionEvent::MessageEnd {
                message: replacement.unwrap_or(message).clone(),
            },
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => AgentSessionEvent::ToolExecutionStart {
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                args: args.clone(),
                parent_tool_call_id: None,
            },
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
            } => AgentSessionEvent::ToolExecutionUpdate {
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                args: args.clone(),
                partial_result: partial_result.clone(),
                parent_tool_call_id: None,
            },
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
                duration_ms,
            } => AgentSessionEvent::ToolExecutionEnd {
                tool_call_id: tool_call_id.clone(),
                tool_name: tool_name.clone(),
                result: result.clone(),
                is_error: *is_error,
                duration_ms: *duration_ms,
                parent_tool_call_id: None,
            },
        }
    }

    async fn emit_extension_event(self: &Arc<Self>, event: &AgentEvent) -> Option<AgentMessage> {
        match event {
            AgentEvent::AgentStart => {
                self.state.lock().turn_index = 0;
                self.runner().emit(AgentStartEvent).await;
            }
            AgentEvent::AgentEnd { messages } => {
                self.runner()
                    .emit(AgentEndEvent {
                        messages: messages.iter().map(to_core).collect(),
                    })
                    .await;
            }
            AgentEvent::TurnStart => {
                let turn_index = self.state.lock().turn_index;
                self.runner()
                    .emit(TurnStartEvent {
                        turn_index,
                        timestamp: now_ms(),
                    })
                    .await;
            }
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => {
                let dispatched = message_ptr(message)
                    .is_some_and(|ptr| self.state.lock().boundary_dispatched.remove(&ptr));
                if as_assistant(message).is_some() && !dispatched {
                    self.dispatch_turn_end_boundary(message, tool_results).await;
                }
                self.state.lock().turn_index += 1;
            }
            AgentEvent::MessageStart { message } => {
                self.runner()
                    .emit(MessageStartEvent {
                        message: to_core(message),
                    })
                    .await;
            }
            AgentEvent::MessageUpdate {
                message,
                assistant_message_event,
            } => {
                self.runner()
                    .emit(MessageUpdateEvent {
                        message: to_core(message),
                        assistant_message_event: assistant_message_event.clone(),
                    })
                    .await;
            }
            AgentEvent::MessageEnd { message } => {
                let replacement = self
                    .runner()
                    .emit_message_end(MessageEndEvent {
                        message: to_core(message),
                    })
                    .await?;
                return from_core(&normalize_replacement(replacement));
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                self.runner()
                    .emit(ToolExecutionStartEvent {
                        call: invocation(tool_call_id, tool_name),
                        args: args.clone(),
                    })
                    .await;
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
            } => {
                self.runner()
                    .emit(ToolExecutionUpdateEvent {
                        call: invocation(tool_call_id, tool_name),
                        args: args.clone(),
                        partial_result: partial_result.clone(),
                    })
                    .await;
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
                duration_ms,
            } => {
                self.runner()
                    .emit(ToolExecutionEndEvent {
                        call: invocation(tool_call_id, tool_name),
                        result: result.clone(),
                        is_error: *is_error,
                        duration_ms: *duration_ms,
                    })
                    .await;
            }
        }
        None
    }

    pub(super) fn persist_message(
        &self,
        original: &AgentMessage,
        effective: &AgentMessage,
    ) -> Result<(), StreamError> {
        let message_role = role(effective);
        let value = serde_json::to_value(effective).unwrap_or(Value::Null);
        let core = CoreMessage::new(value.clone());
        let result = {
            let mut manager = self.session_manager.lock();
            match message_role.as_str() {
                "custom" => manager.append_custom_message_entry(
                    value["customType"].as_str().unwrap_or_default(),
                    value["content"].clone(),
                    value["display"].as_bool().unwrap_or(false),
                    value
                        .get("details")
                        .filter(|details| !details.is_null())
                        .cloned(),
                ),
                "system"
                | "user"
                | "developer"
                | "assistant"
                | "toolResult"
                | METER_ROLE
                | crate::core::host_context::HOST_CONTEXT_ROLE => manager.append_message(core),
                _ => return Ok(()),
            }
        };
        let entry_id = result.map_err(|error| StreamError::new(error.to_string()))?;
        for ptr in [message_ptr(original), message_ptr(effective)]
            .into_iter()
            .flatten()
        {
            self.state
                .lock()
                .entry_ids_by_message
                .insert(ptr, entry_id.clone());
        }
        if let Some(assistant) = as_assistant(effective) {
            let recovered_attempt = {
                let mut state = self.state.lock();
                state.last_assistant_message = Some(assistant.clone());
                if !matches!(
                    assistant.stop_reason,
                    StopReason::Error | StopReason::Length
                ) {
                    state.overflow_recovery_attempted = false;
                }
                if assistant.stop_reason != StopReason::Error && state.retry_attempt > 0 {
                    Some(std::mem::take(&mut state.retry_attempt))
                } else {
                    None
                }
            };
            if let Some(attempt) = recovered_attempt {
                self.emit(AgentSessionEvent::AutoRetryEnd {
                    success: true,
                    attempt,
                    final_error: None,
                });
            }
        }
        Ok(())
    }

    fn enrich_tool_result(&self, message: &AgentMessage) -> Option<AgentMessage> {
        let ptr = message_ptr(message)?;
        let mut value = serde_json::to_value(message).ok()?;
        if !self.attach_nested_record(&mut value) {
            return None;
        }
        let enriched = from_value(value)?;
        self.state
            .lock()
            .replaced_messages
            .insert(ptr, (message.clone(), enriched.clone()));
        Some(enriched)
    }

    fn enriched_for(&self, message: &AgentMessage) -> Option<AgentMessage> {
        let ptr = message_ptr(message)?;
        self.state
            .lock()
            .replaced_messages
            .get(&ptr)
            .map(|(_, replacement)| replacement.clone())
    }

    pub(super) fn effective_message(&self, message: &AgentMessage) -> AgentMessage {
        self.enriched_for(message)
            .unwrap_or_else(|| message.clone())
    }

    pub(super) fn effective_llm(&self, message: &Message) -> Message {
        match self.effective_message(&AgentMessage::Llm(message.clone())) {
            AgentMessage::Llm(effective) => effective,
            _ => message.clone(),
        }
    }

    fn apply_replacements(&self, event: AgentEvent) -> AgentEvent {
        match event {
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => AgentEvent::TurnEnd {
                message: self.effective_message(&message),
                tool_results: tool_results
                    .iter()
                    .map(|result| self.effective_llm(result))
                    .collect(),
            },
            AgentEvent::AgentEnd { messages } => AgentEvent::AgentEnd {
                messages: messages
                    .iter()
                    .map(|message| self.effective_message(message))
                    .collect(),
            },
            other => other,
        }
    }

    fn attach_nested_record(&self, value: &mut Value) -> bool {
        let Some(id) = value["toolCallId"].as_str().map(str::to_owned) else {
            return false;
        };
        let summary = self.state.lock().nested_calls.take_record(&id);
        let Some(summary) = summary else {
            return false;
        };
        if let Some(calls) = summary.calls {
            value["nestedCalls"] = calls;
        }
        if let Some(usage) = summary.usage {
            let combined = match value.get("usage").and_then(|usage| {
                serde_json::from_value::<pixy_ai::types::Usage>(usage.clone()).ok()
            }) {
                Some(existing) => combine_usage(&existing, &usage),
                None => usage,
            };
            value["usage"] = serde_json::to_value(combined).unwrap_or(Value::Null);
        }
        true
    }

    pub(super) async fn emit_agent_settled(self: &Arc<Self>) {
        if let Some(warmer) = &self.cache_warmer {
            warmer.on_agent_settled();
        }
        let aborted = {
            let mut state = self.state.lock();
            state.is_agent_run_active = false;
            state.is_emitting_agent_settled = true;
            state.agent_run_abort_requested
        };
        self.runner().emit(AgentSettledEvent { aborted }).await;
        self.emit(AgentSessionEvent::AgentSettled { aborted });
        let deferred = {
            let mut state = self.state.lock();
            state.is_emitting_agent_settled = false;
            let deferred = std::mem::take(&mut state.deferred_settled_actions);
            state.draining_deferred_actions += usize::from(!deferred.is_empty());
            deferred
        };
        if deferred.is_empty() {
            self.resolve_idle_wait_if_idle();
            return;
        }
        let _draining = DeferredActionsGuard(self);
        let session = super::session::AgentSession::from_inner(self.clone());
        for action in deferred {
            action(session.clone()).await;
        }
    }
}

struct DeferredActionsGuard<'a>(&'a Inner);

impl Drop for DeferredActionsGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock().draining_deferred_actions -= 1;
        self.0.resolve_idle_wait_if_idle();
    }
}

fn invocation(tool_call_id: &str, tool_name: &str) -> ToolInvocation {
    ToolInvocation {
        tool_call_id: tool_call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        parent_tool_call_id: None,
    }
}

fn normalize_replacement(replacement: CoreMessage) -> CoreMessage {
    let needs_content = matches!(
        replacement["role"].as_str(),
        Some("user" | "assistant" | "toolResult" | "custom")
    ) && replacement["content"].is_null();
    if !needs_content {
        return replacement;
    }
    let mut value = (*replacement).clone();
    value["content"] = json!([]);
    CoreMessage::new(value)
}
