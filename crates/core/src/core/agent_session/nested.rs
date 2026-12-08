use std::sync::Arc;

use futures::future::BoxFuture;
use pixy_agent::{
    AgentContext, RunToolCallOptions, ToolCallHooks, ToolUpdateSink, run_tool_call,
    types::{AgentTool, AgentToolCall, AgentToolCallOutcome, AgentToolResult},
};
use pixy_ai::types::{AssistantMessage, InputContent};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::core::{
    extensions::{
        ExecuteToolOptions, ToolExecutionEndEvent, ToolExecutionStartEvent,
        ToolExecutionUpdateEvent, ToolInvocation,
    },
    nested_tool_calls::{
        NestedToolCallHost, NestedToolCallOptions, NestedToolExecutionEvent, NestedUpdateSink,
    },
};

use super::{session::Inner, types::AgentSessionEvent};

struct SessionNestedHost(Arc<Inner>, Option<Arc<AgentTool>>);

impl NestedToolCallHost for SessionNestedHost {
    fn get_tools(&self) -> Vec<Arc<AgentTool>> {
        match &self.1 {
            Some(tool) => vec![tool.clone()],
            None => self.0.tool_loadout().map_or_else(Vec::new, |loadout| {
                loadout
                    .callable_tools()
                    .iter()
                    .map(|entry| entry.tool.clone())
                    .collect()
            }),
        }
    }

    fn is_sequential(&self) -> bool {
        self.0.sequential_tool_execution()
    }

    fn run_tool_call(
        &self,
        tool_call: AgentToolCall,
        parent_tool_call_id: String,
        signal: Option<CancellationToken>,
        on_update: NestedUpdateSink,
    ) -> BoxFuture<'static, AgentToolCallOutcome> {
        let inner = self.0.clone();
        let tools = self.get_tools();
        Box::pin(async move {
            inner
                .run_nested_tool_call(&tool_call, &parent_tool_call_id, signal, on_update, &tools)
                .await
        })
    }

    fn emit(&self, event: NestedToolExecutionEvent) -> BoxFuture<'static, ()> {
        let inner = self.0.clone();
        Box::pin(async move { inner.emit_nested(event).await })
    }
}

fn invocation(tool_call_id: &str, tool_name: &str, parent: &Option<String>) -> ToolInvocation {
    ToolInvocation {
        tool_call_id: tool_call_id.to_owned(),
        tool_name: tool_name.to_owned(),
        parent_tool_call_id: parent.clone(),
    }
}

impl Inner {
    async fn emit_nested(&self, event: NestedToolExecutionEvent) {
        let event = match event {
            NestedToolExecutionEvent::Start {
                tool_call_id,
                tool_name,
                args,
                parent_tool_call_id,
            } => {
                let parent = Some(parent_tool_call_id);
                self.runner()
                    .emit(ToolExecutionStartEvent {
                        call: invocation(&tool_call_id, &tool_name, &parent),
                        args: args.clone(),
                    })
                    .await;
                AgentSessionEvent::ToolExecutionStart {
                    tool_call_id,
                    tool_name,
                    args,
                    parent_tool_call_id: parent,
                }
            }
            NestedToolExecutionEvent::Update {
                tool_call_id,
                tool_name,
                args,
                partial_result,
                parent_tool_call_id,
            } => {
                let parent = Some(parent_tool_call_id);
                self.runner()
                    .emit(ToolExecutionUpdateEvent {
                        call: invocation(&tool_call_id, &tool_name, &parent),
                        args: args.clone(),
                        partial_result: partial_result.clone(),
                    })
                    .await;
                AgentSessionEvent::ToolExecutionUpdate {
                    tool_call_id,
                    tool_name,
                    args,
                    partial_result,
                    parent_tool_call_id: parent,
                }
            }
            NestedToolExecutionEvent::End {
                tool_call_id,
                tool_name,
                result,
                is_error,
                duration_ms,
                parent_tool_call_id,
            } => {
                let parent = Some(parent_tool_call_id);
                self.runner()
                    .emit(ToolExecutionEndEvent {
                        call: invocation(&tool_call_id, &tool_name, &parent),
                        result: result.clone(),
                        is_error,
                        duration_ms,
                    })
                    .await;
                AgentSessionEvent::ToolExecutionEnd {
                    tool_call_id,
                    tool_name,
                    result,
                    is_error,
                    duration_ms,
                    parent_tool_call_id: parent,
                }
            }
        };
        self.emit(event);
    }

    pub(super) async fn execute_nested_tool_call(
        self: &Arc<Self>,
        parent_id: &str,
        name: &str,
        args: Value,
        options: ExecuteToolOptions,
        tool: Option<Arc<AgentTool>>,
    ) -> AgentToolCallOutcome {
        let runner = self.state.lock().nested_calls.clone();
        runner
            .execute(
                Arc::new(SessionNestedHost(self.clone(), tool)),
                parent_id,
                name,
                args,
                NestedToolCallOptions {
                    signal: options.signal,
                    on_update: options.on_update,
                },
            )
            .await
    }

    async fn run_nested_tool_call(
        self: &Arc<Self>,
        tool_call: &AgentToolCall,
        parent_id: &str,
        signal: Option<CancellationToken>,
        on_update: NestedUpdateSink,
        tools: &[Arc<AgentTool>],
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
        let sink: ToolUpdateSink = Arc::new(move |partial| {
            let on_update = on_update.clone();
            Box::pin(async move {
                on_update(partial).await;
                Ok(())
            })
        });
        run_tool_call(
            tool_call.clone(),
            RunToolCallOptions {
                tools,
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
