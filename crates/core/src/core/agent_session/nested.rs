use std::{collections::HashMap, sync::Arc, time::Instant};

use parking_lot::Mutex;
use pixy_agent::{
    AgentContext, RunToolCallOptions, ToolCallHooks, ToolUpdateSink, run_tool_call,
    types::{AgentToolCall, AgentToolCallOutcome, AgentToolResult, AgentToolUpdateCallback},
};
use pixy_ai::types::{AssistantMessage, InputContent, Usage};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::core::{
    compaction::combine_usage,
    extensions::{
        ExecuteToolOptions, ToolExecutionEndEvent, ToolExecutionStartEvent,
        ToolExecutionUpdateEvent, ToolInvocation,
    },
};

use super::{session::Inner, types::AgentSessionEvent};

pub(super) const MAX_CALLS: usize = 256;
pub(super) const MAX_ARGUMENT_BYTES_PER_CALL: usize = 8 * 1024;
pub(super) const MAX_ARGUMENT_BYTES_TOTAL: usize = 32 * 1024;
pub(super) const MAX_ERROR_CHARS: usize = 500;

#[derive(Default)]
pub(super) struct Recorder {
    calls: Vec<Map<String, Value>>,
    started_at: Vec<Option<Instant>>,
    complete: bool,
    argument_bytes: usize,
    usage: Option<Usage>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            complete: true,
            ..Self::default()
        }
    }

    fn start(&mut self, call: &AgentToolCall) -> Option<usize> {
        if self.calls.len() >= MAX_CALLS {
            self.complete = false;
            return None;
        }
        let mut record = Map::new();
        record.insert("id".into(), json!(call.id));
        record.insert("name".into(), json!(call.name));
        record.insert("status".into(), json!("unfinished"));
        let text = serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into());
        let bytes = text.len();
        if bytes > MAX_ARGUMENT_BYTES_PER_CALL
            || self.argument_bytes + bytes > MAX_ARGUMENT_BYTES_TOTAL
        {
            record.insert("argumentsBytes".into(), json!(bytes));
            self.complete = false;
        } else {
            record.insert("arguments".into(), call.arguments.clone());
            self.argument_bytes += bytes;
        }
        self.calls.push(record);
        self.started_at.push(Some(Instant::now()));
        Some(self.calls.len() - 1)
    }

    fn finish(&mut self, index: Option<usize>, is_error: bool, error_text: &str) {
        let Some(index) = index else { return };
        let record = &mut self.calls[index];
        record.insert(
            "status".into(),
            json!(if is_error { "error" } else { "ok" }),
        );
        let elapsed = self.started_at[index]
            .take()
            .map_or(0, |started| started.elapsed().as_millis() as u64);
        record.insert("durationMs".into(), json!(elapsed));
        if is_error && !error_text.is_empty() {
            let truncated: String = error_text.chars().take(MAX_ERROR_CHARS).collect();
            record.insert("error".into(), json!(truncated));
        }
    }

    fn add_usage(&mut self, usage: &Usage) {
        self.usage = Some(match &self.usage {
            Some(current) => combine_usage(current, usage),
            None => usage.clone(),
        });
    }

    fn snapshot(&self) -> Option<Value> {
        if self.calls.is_empty() && self.complete {
            return None;
        }
        let complete =
            self.complete && self.calls.iter().all(|call| call["status"] != "unfinished");
        Some(json!({
            "calls": self.calls.iter().cloned().map(Value::Object).collect::<Vec<_>>(),
            "complete": complete,
        }))
    }
}

pub(super) struct CallScope {
    recorder: Arc<Mutex<Recorder>>,
    next_id: usize,
    holds_queue: bool,
}

#[derive(Default)]
pub(super) struct NestedCalls {
    scopes: HashMap<String, CallScope>,
    queue: Arc<tokio::sync::Mutex<()>>,
}

pub(super) struct NestedSummary {
    pub calls: Option<Value>,
    pub usage: Option<Usage>,
}

impl NestedCalls {
    pub(super) fn take_record(&mut self, tool_call_id: &str) -> Option<NestedSummary> {
        let scope = self.scopes.remove(tool_call_id)?;
        let recorder = scope.recorder.lock();
        Some(NestedSummary {
            calls: recorder.snapshot(),
            usage: recorder.usage.clone(),
        })
    }

    pub(super) fn clear(&mut self) {
        self.scopes.clear();
    }
}

fn text_of(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn invocation(tool_call_id: &str, tool_name: &str, parent: &Option<String>) -> ToolInvocation {
    ToolInvocation {
        tool_call_id: tool_call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        parent_tool_call_id: parent.clone(),
    }
}

impl Inner {
    async fn emit_nested(&self, event: AgentSessionEvent) {
        match &event {
            AgentSessionEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id,
            } => {
                self.runner()
                    .emit(ToolExecutionStartEvent {
                        call: invocation(tool_call_id, tool_name, parent_tool_call_id),
                        args: args.clone(),
                    })
                    .await;
            }
            AgentSessionEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                args,
                partial_result,
                parent_tool_call_id,
            } => {
                self.runner()
                    .emit(ToolExecutionUpdateEvent {
                        call: invocation(tool_call_id, tool_name, parent_tool_call_id),
                        args: args.clone(),
                        partial_result: partial_result.clone(),
                    })
                    .await;
            }
            AgentSessionEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
                duration_ms,
                parent_tool_call_id,
            } => {
                self.runner()
                    .emit(ToolExecutionEndEvent {
                        call: invocation(tool_call_id, tool_name, parent_tool_call_id),
                        result: result.clone(),
                        is_error: *is_error,
                        duration_ms: *duration_ms,
                    })
                    .await;
            }
            _ => {}
        }
        self.emit(event);
    }

    pub(super) async fn execute_nested_tool_call(
        self: &Arc<Self>,
        parent_id: &str,
        name: &str,
        args: Value,
        options: ExecuteToolOptions,
    ) -> AgentToolCallOutcome {
        let (recorder, call_id, holds_queue, queue) = {
            let mut state = self.state.lock();
            let nested = &mut state.nested_calls;
            let queue = nested.queue.clone();
            let scope = nested
                .scopes
                .entry(parent_id.to_owned())
                .or_insert_with(|| CallScope {
                    recorder: Arc::new(Mutex::new(Recorder::new())),
                    next_id: 1,
                    holds_queue: false,
                });
            let id = format!("{parent_id}/{}", scope.next_id);
            scope.next_id += 1;
            (scope.recorder.clone(), id, scope.holds_queue, queue)
        };
        let arguments = if args.is_null() {
            Value::Object(Map::new())
        } else {
            args
        };
        let tool_call = AgentToolCall {
            id: call_id.clone(),
            name: name.to_owned(),
            arguments: arguments.clone(),
            thought_signature: None,
            namespace: None,
            arguments_error: None,
        };
        let record = recorder.lock().start(&tool_call);
        self.emit_nested(AgentSessionEvent::ToolExecutionStart {
            tool_call_id: call_id.clone(),
            tool_name: name.to_owned(),
            args: arguments.clone(),
            parent_tool_call_id: Some(parent_id.to_owned()),
        })
        .await;

        let tools = self.callable_tools(None);
        let sequential = self.sequential_tool_execution();
        let exclusive = !holds_queue
            && (sequential
                || tools
                    .iter()
                    .find(|tool| tool.declaration().name == name)
                    .is_some_and(|tool| {
                        tool.execution_mode
                            == Some(pixy_agent::types::ToolExecutionMode::Sequential)
                    }));
        let guard = if exclusive {
            Some(queue.lock_owned().await)
        } else {
            None
        };
        self.state.lock().nested_calls.scopes.insert(
            call_id.clone(),
            CallScope {
                recorder: recorder.clone(),
                next_id: 1,
                holds_queue: holds_queue || exclusive,
            },
        );
        let outcome = self
            .run_nested_tool_call(
                &tool_call,
                parent_id,
                tools,
                options.signal.clone(),
                options.on_update.clone(),
            )
            .await;
        self.state.lock().nested_calls.scopes.remove(&call_id);
        drop(guard);

        {
            let mut recorder = recorder.lock();
            recorder.finish(record, outcome.is_error, &text_of(&outcome.result));
            if let Some(usage) = &outcome.result.usage {
                recorder.add_usage(usage);
            }
        }
        self.emit_nested(AgentSessionEvent::ToolExecutionEnd {
            tool_call_id: call_id,
            tool_name: name.to_owned(),
            result: outcome.result.clone(),
            is_error: outcome.is_error,
            duration_ms: outcome.duration_ms,
            parent_tool_call_id: Some(parent_id.to_owned()),
        })
        .await;
        outcome
    }

    async fn run_nested_tool_call(
        self: &Arc<Self>,
        tool_call: &AgentToolCall,
        parent_id: &str,
        tools: Vec<Arc<pixy_agent::types::AgentTool>>,
        signal: Option<CancellationToken>,
        on_update: Option<AgentToolUpdateCallback>,
    ) -> AgentToolCallOutcome {
        let Some(assistant) = self.find_last_assistant_message() else {
            return AgentToolCallOutcome {
                tool_call: tool_call.clone(),
                result: AgentToolResult {
                    content: Some(vec![InputContent::Text(
                        "No assistant message issued this call".into(),
                    )]),
                    details: Some(Value::Object(Map::new())),
                    ..Default::default()
                },
                is_error: true,
                duration_ms: None,
            };
        };
        let state = self.agent.state();
        let context = AgentContext {
            messages: state.messages,
            tools: Some(state.tools),
        };
        let hooks = self.tool_call_hooks(Some(parent_id.to_owned()));
        let weak = Arc::downgrade(self);
        let call = tool_call.clone();
        let parent = parent_id.to_owned();
        let sink: ToolUpdateSink = Arc::new(move |partial| {
            let weak = weak.clone();
            let call = call.clone();
            let parent = parent.clone();
            let on_update = on_update.clone();
            Box::pin(async move {
                if let Some(on_update) = &on_update {
                    on_update(partial.clone());
                }
                if let Some(inner) = weak.upgrade() {
                    inner
                        .emit_nested(AgentSessionEvent::ToolExecutionUpdate {
                            tool_call_id: call.id.clone(),
                            tool_name: call.name.clone(),
                            args: call.arguments.clone(),
                            partial_result: partial,
                            parent_tool_call_id: Some(parent),
                        })
                        .await;
                }
                Ok(())
            })
        });
        run_tool_call(
            tool_call.clone(),
            RunToolCallOptions {
                tools: &tools,
                assistant_message: assistant,
                context: &context,
                hooks: &hooks,
                signal,
                on_update: Some(sink),
            },
        )
        .await
    }

    pub(super) fn find_last_assistant_message(&self) -> Option<Arc<AssistantMessage>> {
        self.agent
            .state()
            .messages
            .iter()
            .rev()
            .find_map(super::convert::as_assistant)
    }

    pub(super) fn sequential_tool_execution(&self) -> bool {
        let mut sequential = false;
        self.agent.update_options(|options| {
            sequential = options.tool_execution == pixy_agent::types::ToolExecutionMode::Sequential;
        });
        sequential
    }

    pub(super) fn tool_call_hooks(self: &Arc<Self>, parent_id: Option<String>) -> ToolCallHooks {
        let before_weak = Arc::downgrade(self);
        let before_parent = parent_id.clone();
        let before: pixy_agent::types::BeforeToolCall = Arc::new(move |context, _signal| {
            let weak = before_weak.clone();
            let parent = before_parent.clone();
            Box::pin(async move {
                match weak.upgrade() {
                    Some(inner) => inner.before_tool_call(context, parent).await,
                    None => Ok(None),
                }
            })
        });
        let after_weak = Arc::downgrade(self);
        let after: pixy_agent::types::AfterToolCall = Arc::new(move |(context, _signal)| {
            let weak = after_weak.clone();
            let parent = parent_id.clone();
            Box::pin(async move {
                match weak.upgrade() {
                    Some(inner) => inner.after_tool_call(context, parent).await,
                    None => Ok(None),
                }
            })
        });
        ToolCallHooks {
            before_tool_call: Some(before),
            after_tool_call: Some(after),
        }
    }
}
