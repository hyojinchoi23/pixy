use std::{collections::HashMap, sync::Arc, time::Instant};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_agent::types::{
    AgentTool, AgentToolCall, AgentToolCallOutcome, AgentToolResult, AgentToolUpdateCallback,
    ToolExecutionMode,
};
use pixy_ai::types::{InputContent, Usage};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::usage_totals::combine_usage;

pub struct NestedCallLimits {
    pub max_calls: usize,
    pub max_argument_bytes_per_call: usize,
    pub max_argument_bytes_total: usize,
    pub max_error_chars: usize,
}

pub const NESTED_CALL_LIMITS: NestedCallLimits = NestedCallLimits {
    max_calls: 256,
    max_argument_bytes_per_call: 8 * 1024,
    max_argument_bytes_total: 32 * 1024,
    max_error_chars: 500,
};

pub struct NestedCallSummary {
    pub calls: Option<Value>,
    pub usage: Option<Usage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NestedCallRecordId(usize);

pub struct NestedCallRecorder {
    calls: Vec<Map<String, Value>>,
    started_at: Vec<Option<Instant>>,
    complete: bool,
    argument_bytes: usize,
    usage: Option<Usage>,
}

impl Default for NestedCallRecorder {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            started_at: Vec::new(),
            complete: true,
            argument_bytes: 0,
            usage: None,
        }
    }
}

impl NestedCallRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start(&mut self, tool_call: &AgentToolCall) -> Option<NestedCallRecordId> {
        if self.calls.len() >= NESTED_CALL_LIMITS.max_calls {
            self.complete = false;
            return None;
        }
        let mut record = Map::new();
        record.insert("id".into(), json!(tool_call.id));
        record.insert("name".into(), json!(tool_call.name));
        record.insert("status".into(), json!("unfinished"));
        let arguments = if tool_call.arguments.is_null() {
            Value::Object(Map::new())
        } else {
            tool_call.arguments.clone()
        };
        let text = serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".into());
        let bytes = text.len();
        if bytes > NESTED_CALL_LIMITS.max_argument_bytes_per_call
            || self.argument_bytes + bytes > NESTED_CALL_LIMITS.max_argument_bytes_total
        {
            record.insert("argumentsBytes".into(), json!(bytes));
            self.complete = false;
        } else {
            record.insert("arguments".into(), arguments);
            self.argument_bytes += bytes;
        }
        self.calls.push(record);
        self.started_at.push(Some(Instant::now()));
        Some(NestedCallRecordId(self.calls.len() - 1))
    }

    pub fn finish(&mut self, record: Option<NestedCallRecordId>, is_error: bool, error_text: &str) {
        let Some(NestedCallRecordId(index)) = record else {
            return;
        };
        let elapsed = self.started_at[index]
            .take()
            .map_or(0, |started| started.elapsed().as_millis() as u64);
        let record = &mut self.calls[index];
        record.insert(
            "status".into(),
            json!(if is_error { "error" } else { "ok" }),
        );
        record.insert("durationMs".into(), json!(elapsed));
        if is_error && !error_text.is_empty() {
            let units: Vec<u16> = error_text
                .encode_utf16()
                .take(NESTED_CALL_LIMITS.max_error_chars)
                .collect();
            let truncated = String::from_utf16_lossy(&units);
            record.insert("error".into(), json!(truncated));
        }
    }

    pub fn add_usage(&mut self, usage: &Usage) {
        self.usage = Some(match &self.usage {
            Some(current) => combine_usage(current, usage),
            None => usage.clone(),
        });
    }

    pub fn total_usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }

    pub fn snapshot(&self) -> Option<Value> {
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

#[derive(Clone, Default)]
pub struct NestedToolCallOptions {
    pub signal: Option<CancellationToken>,
    pub on_update: Option<AgentToolUpdateCallback>,
}

#[derive(Clone, Debug)]
pub enum NestedToolExecutionEvent {
    Start {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        parent_tool_call_id: String,
    },
    Update {
        tool_call_id: String,
        tool_name: String,
        args: Value,
        partial_result: AgentToolResult,
        parent_tool_call_id: String,
    },
    End {
        tool_call_id: String,
        tool_name: String,
        result: AgentToolResult,
        is_error: bool,
        duration_ms: Option<u64>,
        parent_tool_call_id: String,
    },
}

pub type NestedUpdateSink = Arc<dyn Fn(AgentToolResult) -> BoxFuture<'static, ()> + Send + Sync>;

pub trait NestedToolCallHost: Send + Sync {
    fn get_tools(&self) -> Vec<Arc<AgentTool>>;
    fn is_sequential(&self) -> bool;
    fn run_tool_call(
        &self,
        tool_call: AgentToolCall,
        parent_tool_call_id: String,
        signal: Option<CancellationToken>,
        on_update: NestedUpdateSink,
    ) -> BoxFuture<'static, AgentToolCallOutcome>;
    fn emit(&self, event: NestedToolExecutionEvent) -> BoxFuture<'static, ()>;
}

struct CallScope {
    recorder: Arc<Mutex<NestedCallRecorder>>,
    next_id: usize,
    holds_queue: bool,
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

#[derive(Default)]
pub struct NestedToolCallRunner {
    scopes: Mutex<HashMap<String, CallScope>>,
    queue: Arc<tokio::sync::Mutex<()>>,
}

impl NestedToolCallRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn execute(
        &self,
        host: Arc<dyn NestedToolCallHost>,
        caller_id: &str,
        name: &str,
        args: Value,
        options: NestedToolCallOptions,
    ) -> AgentToolCallOutcome {
        let (recorder, call_id, holds_queue) = {
            let mut scopes = self.scopes.lock();
            let scope = scopes
                .entry(caller_id.to_owned())
                .or_insert_with(|| CallScope {
                    recorder: Arc::new(Mutex::new(NestedCallRecorder::new())),
                    next_id: 1,
                    holds_queue: false,
                });
            let id = format!("{caller_id}/{}", scope.next_id);
            scope.next_id += 1;
            (scope.recorder.clone(), id, scope.holds_queue)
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
        host.emit(NestedToolExecutionEvent::Start {
            tool_call_id: call_id.clone(),
            tool_name: name.to_owned(),
            args: arguments.clone(),
            parent_tool_call_id: caller_id.to_owned(),
        })
        .await;

        let exclusive = !holds_queue
            && (host.is_sequential()
                || host
                    .get_tools()
                    .iter()
                    .find(|tool| tool.declaration().name == name)
                    .is_some_and(|tool| {
                        tool.execution_mode == Some(ToolExecutionMode::Sequential)
                    }));
        let guard = if exclusive {
            Some(self.queue.clone().lock_owned().await)
        } else {
            None
        };
        self.scopes.lock().insert(
            call_id.clone(),
            CallScope {
                recorder: recorder.clone(),
                next_id: 1,
                holds_queue: holds_queue || exclusive,
            },
        );
        let sink_host = host.clone();
        let sink_call = tool_call.clone();
        let sink_parent = caller_id.to_owned();
        let on_update = options.on_update.clone();
        let sink: NestedUpdateSink = Arc::new(move |partial| {
            if let Some(on_update) = &on_update {
                on_update(partial.clone());
            }
            sink_host.emit(NestedToolExecutionEvent::Update {
                tool_call_id: sink_call.id.clone(),
                tool_name: sink_call.name.clone(),
                args: sink_call.arguments.clone(),
                partial_result: partial,
                parent_tool_call_id: sink_parent.clone(),
            })
        });
        let outcome = host
            .run_tool_call(tool_call, caller_id.to_owned(), options.signal, sink)
            .await;
        self.scopes.lock().remove(&call_id);
        drop(guard);

        {
            let mut recorder = recorder.lock();
            recorder.finish(record, outcome.is_error, &text_of(&outcome.result));
            if let Some(usage) = &outcome.result.usage {
                recorder.add_usage(usage);
            }
        }
        host.emit(NestedToolExecutionEvent::End {
            tool_call_id: call_id,
            tool_name: name.to_owned(),
            result: outcome.result.clone(),
            is_error: outcome.is_error,
            duration_ms: outcome.duration_ms,
            parent_tool_call_id: caller_id.to_owned(),
        })
        .await;
        outcome
    }

    pub fn take_record(&self, tool_call_id: &str) -> Option<NestedCallSummary> {
        let scope = self.scopes.lock().remove(tool_call_id)?;
        let recorder = scope.recorder.lock();
        Some(NestedCallSummary {
            calls: recorder.snapshot(),
            usage: recorder.total_usage().cloned(),
        })
    }

    pub fn clear(&self) {
        self.scopes.lock().clear();
    }
}
