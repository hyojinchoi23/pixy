use std::sync::Arc;

use pixy_ai::utils::event_stream::now_ms;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::core::{
    bash_executor::{BashExecutorOptions, BashResult, ChunkCallback, execute_bash_with_operations},
    messages::AgentMessage as CoreMessage,
    session_manager::SessionStorage,
    tools::bash::{BashOperations, create_local_bash_operations},
};

use super::{
    session::{AgentSession, Inner},
    types::AgentSessionEvent,
};

#[derive(Clone, Default)]
pub struct ExecuteBashOptions {
    pub exclude_from_context: Option<bool>,
    pub id: Option<String>,
    pub operations: Option<Arc<dyn BashOperations>>,
}

struct BashRegistration {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for BashRegistration {
    fn drop(&mut self) {
        self.inner
            .state
            .lock()
            .bash_cancels
            .retain(|(id, _)| *id != self.id);
    }
}

fn bash_message(command: &str, result: &BashResult, exclude_from_context: Option<bool>) -> Value {
    let mut message = Map::new();
    message.insert("role".into(), json!("bashExecution"));
    message.insert("command".into(), json!(command));
    message.insert("output".into(), json!(result.output));
    if let Some(code) = result.exit_code {
        message.insert("exitCode".into(), json!(code));
    }
    message.insert("cancelled".into(), json!(result.cancelled));
    message.insert("truncated".into(), json!(result.truncated));
    if let Some(path) = &result.full_output_path {
        message.insert("fullOutputPath".into(), json!(path));
    }
    if let Some(error) = &result.full_output_error {
        message.insert("fullOutputError".into(), json!(error));
    }
    message.insert("timestamp".into(), json!(now_ms()));
    if let Some(exclude) = exclude_from_context {
        message.insert("excludeFromContext".into(), json!(exclude));
    }
    Value::Object(message)
}

impl AgentSession {
    pub async fn execute_bash(
        &self,
        command: &str,
        on_chunk: Option<ChunkCallback>,
        options: ExecuteBashOptions,
    ) -> Result<BashResult, String> {
        let inner = &self.inner;
        let cancel = CancellationToken::new();
        let registration = {
            let mut state = inner.state.lock();
            state.next_bash_id += 1;
            let id = state.next_bash_id;
            state.bash_cancels.push((id, cancel.clone()));
            BashRegistration {
                inner: inner.clone(),
                id,
            }
        };

        let (prefix, shell_path) = {
            let settings = inner.settings.lock();
            (
                settings.get_shell_command_prefix().map(str::to_owned),
                settings
                    .get_shell_path()
                    .ok()
                    .flatten()
                    .map(|path| path.to_string_lossy().into_owned()),
            )
        };
        let resolved = match prefix.as_deref().filter(|prefix| !prefix.is_empty()) {
            Some(prefix) => format!("{prefix}\n{command}"),
            None => command.to_owned(),
        };
        let operations: Arc<dyn BashOperations> = match options.operations.clone() {
            Some(operations) => operations,
            None => Arc::new(create_local_bash_operations(
                inner.environment.clone(),
                shell_path,
            )),
        };
        let cwd = inner.session_manager.lock().get_cwd().to_owned();
        let weak = Arc::downgrade(inner);
        let update_id = options.id.clone();
        let on_chunk_callback: ChunkCallback = Arc::new(move |delta: &str| {
            if let Some(callback) = &on_chunk {
                callback(delta);
            }
            if let Some(inner) = weak.upgrade() {
                inner.emit(AgentSessionEvent::BashExecutionUpdate {
                    id: update_id.clone(),
                    delta: delta.to_owned(),
                });
            }
        });

        let result = execute_bash_with_operations(
            &inner.environment,
            &resolved,
            &cwd,
            &*operations,
            BashExecutorOptions {
                on_chunk: Some(on_chunk_callback),
                signal: Some(cancel),
                output_file_system: None,
            },
        )
        .await
        .map_err(|error| error.message());
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                drop(registration);
                return Err(error);
            }
        };
        self.record_bash_result(command, &result, options.exclude_from_context);
        drop(registration);
        Ok(result)
    }

    pub fn record_bash_result(
        &self,
        command: &str,
        result: &BashResult,
        exclude_from_context: Option<bool>,
    ) {
        let message = bash_message(command, result, exclude_from_context);
        let streaming = self.inner.state.lock().is_agent_run_active;
        if streaming {
            self.inner.state.lock().pending_bash_messages.push(message);
        } else {
            let _ = self
                .inner
                .session_manager
                .lock()
                .append_message(CoreMessage::new(message));
            self.inner.refresh_finalized_context();
        }
    }

    pub fn abort_bash(&self) {
        let cancels: Vec<CancellationToken> = self
            .inner
            .state
            .lock()
            .bash_cancels
            .iter()
            .map(|(_, cancel)| cancel.clone())
            .collect();
        for cancel in cancels {
            cancel.cancel();
        }
    }

    pub fn is_bash_running(&self) -> bool {
        !self.inner.state.lock().bash_cancels.is_empty()
    }

    pub fn has_pending_bash_messages(&self) -> bool {
        !self.inner.state.lock().pending_bash_messages.is_empty()
    }
}

impl Inner {
    pub(super) fn flush_pending_bash_messages(&self) {
        let pending = std::mem::take(&mut self.state.lock().pending_bash_messages);
        if pending.is_empty() {
            return;
        }
        for message in pending {
            let _ = self
                .session_manager
                .lock()
                .append_message(CoreMessage::new(message));
        }
        self.refresh_finalized_context();
    }
}
