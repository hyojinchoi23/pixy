use std::{sync::Arc, time::Duration};

use pixy_ai::{
    types::{AssistantContent, AssistantMessage},
    utils::{
        overflow::is_context_overflow,
        retry::{is_retryable_assistant_error, retry_delay_ms},
    },
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use pixy_agent::types::AgentMessage;

use crate::core::virtual_models::{find_latest_response, is_virtual_model, message_thinking_level};

use super::{
    convert::message_ptr,
    session::{AgentSession, Inner},
    types::AgentSessionEvent,
};

impl AgentSession {
    pub fn abort_retry(&self) {
        let cancel = self.inner.state.lock().retry_cancel.clone();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }
}

impl Inner {
    pub(super) fn model_for_message(
        &self,
        message: &AssistantMessage,
    ) -> Option<Arc<pixy_ai::types::Model>> {
        let model = self.current_model()?;
        if is_virtual_model(&model.api) {
            return self
                .model_runtime
                .lock()
                .get_physical_model(&message.provider, &message.model)
                .map(|physical| physical.model.clone());
        }
        (model.provider == message.provider && model.id == message.model).then_some(model)
    }

    pub(super) fn routed_model(
        &self,
    ) -> Option<(
        Arc<pixy_ai::types::Model>,
        Option<pixy_ai::types::ThinkingLevel>,
    )> {
        let model = self.current_model()?;
        if !is_virtual_model(&model.api) {
            return None;
        }
        let messages: Vec<_> = self
            .agent
            .state()
            .messages
            .iter()
            .map(super::convert::to_core)
            .collect();
        let latest = find_latest_response(&messages)?;
        let physical = self
            .model_runtime
            .lock()
            .get_physical_model(&latest.provider, &latest.model)?;
        Some((physical.model.clone(), message_thinking_level(&latest)))
    }

    pub(super) fn limits_model(&self) -> Option<Arc<pixy_ai::types::Model>> {
        self.routed_model()
            .map(|(model, _)| model)
            .or_else(|| self.current_model())
    }

    pub(super) fn is_retryable_error(&self, message: &AssistantMessage) -> bool {
        let context_window = self
            .model_for_message(message)
            .or_else(|| self.current_model())
            .map_or(0, |model| model.context_window);
        if is_context_overflow(message, Some(context_window)) {
            return false;
        }
        is_retryable_assistant_error(message)
    }

    pub(super) fn will_retry_after_agent_end(&self, messages: &[AgentMessage]) -> bool {
        if self.state.lock().agent_run_abort_requested {
            return false;
        }
        let settings = self.settings.lock().get_retry_settings();
        if !settings.enabled || f64::from(self.state.lock().retry_attempt) >= settings.max_retries {
            return false;
        }
        for message in messages.iter().rev() {
            if let Some(assistant) = super::convert::as_assistant(message) {
                return self.is_retryable_error(&assistant);
            }
        }
        false
    }

    pub(super) fn finish_cancelled_retry(&self) {
        let attempt = {
            let mut state = self.state.lock();
            if state.retry_attempt == 0 {
                return;
            }
            std::mem::take(&mut state.retry_attempt)
        };
        self.emit(AgentSessionEvent::AutoRetryEnd {
            success: false,
            attempt,
            final_error: Some("Retry cancelled".to_owned()),
        });
    }

    pub(super) async fn prepare_retry(
        &self,
        message: &Arc<AssistantMessage>,
    ) -> Result<bool, String> {
        let settings = self.settings.lock().get_retry_settings();
        if !settings.enabled {
            return Ok(false);
        }
        let attempt = {
            let mut state = self.state.lock();
            state.retry_attempt += 1;
            if f64::from(state.retry_attempt) > settings.max_retries {
                state.retry_attempt -= 1;
                return Ok(false);
            }
            state.retry_attempt
        };
        let delay_ms = retry_delay_ms(
            settings.base_delay_ms,
            Some(settings.max_agent_delay_ms),
            attempt,
        );
        let cancel = CancellationToken::new();
        {
            let mut state = self.state.lock();
            state.retry_cancel = Some(cancel.clone());
            if state.agent_run_abort_requested {
                cancel.cancel();
            }
        }
        self.emit(AgentSessionEvent::AutoRetryStart {
            attempt,
            max_attempts: settings.max_retries as u32,
            delay_ms: delay_ms as u64,
            error_message: message
                .error_message
                .as_deref()
                .filter(|text| !text.is_empty())
                .unwrap_or("Unknown error")
                .to_owned(),
        });

        if let Err(error) = self.omit_recovery_attempt(message) {
            self.state.lock().retry_cancel = None;
            return Err(error);
        }

        let completed = tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            () = tokio::time::sleep(Duration::from_secs_f64((delay_ms / 1000.0).max(0.0))) => true,
        };
        self.state.lock().retry_cancel = None;
        if !completed {
            self.finish_cancelled_retry();
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn omit_recovery_attempt(
        &self,
        message: &Arc<AssistantMessage>,
    ) -> Result<(), String> {
        let tool_call_ids: Vec<&str> = message
            .content
            .iter()
            .filter_map(|block| match block {
                AssistantContent::ToolCall(call) => Some(call.id.as_str()),
                _ => None,
            })
            .collect();
        let target = AgentMessage::Llm(pixy_ai::types::Message::Assistant(Arc::clone(message)));
        let entry_id = self.find_persisted_message_entry_id(&target);
        let messages = self.agent.state().messages;
        let index = {
            let state = self.state.lock();
            messages.iter().position(|candidate| {
                message_ptr(candidate) == message_ptr(&target)
                    || entry_id.is_some()
                        && message_ptr(candidate)
                            .and_then(|ptr| state.entry_ids_by_message.get(&ptr))
                            == entry_id.as_ref()
            })
        };
        let mut tool_results: Vec<AgentMessage> = Vec::new();
        if let Some(index) = index {
            for candidate in &messages[index + 1..] {
                match candidate {
                    AgentMessage::Llm(pixy_ai::types::Message::Assistant(_)) => break,
                    AgentMessage::Llm(pixy_ai::types::Message::ToolResult(result))
                        if tool_call_ids.contains(&result.tool_call_id.as_str()) =>
                    {
                        tool_results.push(candidate.clone());
                    }
                    _ => {}
                }
            }
        }
        let targets: Vec<AgentMessage> = std::iter::once(target).chain(tool_results).collect();
        let target_ids: Vec<Option<String>> = targets
            .iter()
            .map(|target| self.find_persisted_message_entry_id(target))
            .collect();
        let unresolved = targets.iter().zip(&target_ids).any(|(target, id)| {
            id.is_none()
                && messages
                    .iter()
                    .any(|candidate| message_ptr(candidate) == message_ptr(target))
        });
        if unresolved {
            return Err(
                "Cannot persist recovery omission because a projected message has no source entry"
                    .to_owned(),
            );
        }
        for target_id in target_ids.into_iter().flatten() {
            let appended = self
                .session_manager
                .lock()
                .append_context_edit(&target_id, Value::Null);
            let edit_id = appended.map_err(|error| error.to_string())?;
            if let Some(entry) = self.find_entry(&edit_id) {
                self.emit(AgentSessionEvent::EntryAppended { entry });
            }
        }
        self.refresh_finalized_context();
        Ok(())
    }
}
