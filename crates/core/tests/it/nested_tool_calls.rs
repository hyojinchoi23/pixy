use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::{FutureExt, future::BoxFuture};
use parking_lot::Mutex;
use pixy_agent::types::{
    AgentTool, AgentToolCall, AgentToolCallOutcome, AgentToolResult, ToolExecute, ToolExecutionMode,
};
use pixy_ai::types::{InputContent, Tool, Usage, UsageCost};
use pixy_core::core::nested_tool_calls::{
    NESTED_CALL_LIMITS, NestedCallRecorder, NestedToolCallHost, NestedToolCallOptions,
    NestedToolCallRunner, NestedToolExecutionEvent, NestedUpdateSink,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn usage(input: i64, cost: f64) -> Usage {
    Usage {
        input,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: None,
        reasoning: None,
        image_output: None,
        total_tokens: input,
        cost: UsageCost {
            input: cost,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
            total: cost,
            total_from_provider: None,
        },
    }
}

fn tool(name: &str, execute: ToolExecute) -> AgentTool {
    AgentTool::new(
        Tool {
            name: name.to_owned(),
            description: name.to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
            constrained_sampling: None,
        },
        name,
        execute,
    )
}

type Tools = Arc<Mutex<Vec<Arc<AgentTool>>>>;

struct TestHost {
    tools: Tools,
    sequential: bool,
    events: Arc<Mutex<Vec<NestedToolExecutionEvent>>>,
}

impl NestedToolCallHost for TestHost {
    fn get_tools(&self) -> Vec<Arc<AgentTool>> {
        self.tools.lock().clone()
    }

    fn is_sequential(&self) -> bool {
        self.sequential
    }

    fn run_tool_call(
        &self,
        tool_call: AgentToolCall,
        _parent_tool_call_id: String,
        signal: Option<CancellationToken>,
        on_update: NestedUpdateSink,
    ) -> BoxFuture<'static, AgentToolCallOutcome> {
        let tool = self
            .tools
            .lock()
            .iter()
            .find(|candidate| candidate.declaration().name == tool_call.name)
            .cloned();
        Box::pin(async move {
            let Some(tool) = tool else {
                return AgentToolCallOutcome {
                    result: AgentToolResult {
                        content: Some(vec![InputContent::Text(
                            format!("Tool {} not found", tool_call.name).as_str().into(),
                        )]),
                        details: Some(json!({})),
                        ..Default::default()
                    },
                    tool_call,
                    is_error: true,
                    duration_ms: None,
                };
            };
            let result = (tool.execute)(pixy_agent::types::ToolExecution {
                tool_call_id: tool_call.id.clone(),
                args: tool_call.arguments.clone(),
                signal,
                on_update: Arc::new(move |partial| {
                    drop(on_update(partial));
                }),
            })
            .await
            .unwrap_or_default();
            let is_error = result.is_error == Some(true);
            AgentToolCallOutcome {
                tool_call,
                result,
                is_error,
                duration_ms: None,
            }
        })
    }

    fn emit(&self, event: NestedToolExecutionEvent) -> BoxFuture<'static, ()> {
        self.events.lock().push(event);
        Box::pin(async {})
    }
}

struct Harness {
    runner: Arc<NestedToolCallRunner>,
    host: Arc<dyn NestedToolCallHost>,
    events: Arc<Mutex<Vec<NestedToolExecutionEvent>>>,
}

fn create_runner(tools: Tools, sequential: bool) -> Harness {
    let events: Arc<Mutex<Vec<NestedToolExecutionEvent>>> = Arc::default();
    Harness {
        runner: Arc::new(NestedToolCallRunner::new()),
        host: Arc::new(TestHost {
            tools,
            sequential,
            events: events.clone(),
        }),
        events,
    }
}

fn empty_result() -> AgentToolResult {
    AgentToolResult {
        content: Some(Vec::new()),
        details: Some(json!({})),
        ..Default::default()
    }
}

fn event_row(event: &NestedToolExecutionEvent) -> (&'static str, String, String) {
    match event {
        NestedToolExecutionEvent::Start {
            tool_call_id,
            parent_tool_call_id,
            ..
        } => (
            "tool_execution_start",
            tool_call_id.clone(),
            parent_tool_call_id.clone(),
        ),
        NestedToolExecutionEvent::Update {
            tool_call_id,
            parent_tool_call_id,
            ..
        } => (
            "tool_execution_update",
            tool_call_id.clone(),
            parent_tool_call_id.clone(),
        ),
        NestedToolExecutionEvent::End {
            tool_call_id,
            parent_tool_call_id,
            ..
        } => (
            "tool_execution_end",
            tool_call_id.clone(),
            parent_tool_call_id.clone(),
        ),
    }
}

fn without_duration(mut call: Value) -> Value {
    assert!(
        call["durationMs"].is_u64(),
        "durationMs is a number: {call}"
    );
    call.as_object_mut()
        .expect("call object")
        .remove("durationMs");
    call
}

#[tokio::test]
async fn assigns_ids_below_the_caller_emits_events_with_the_parent_id_and_records_the_calls() {
    let echo = tool(
        "echo",
        Arc::new(|execution: pixy_agent::types::ToolExecution| {
            async move {
                (execution.on_update)(AgentToolResult {
                    content: Some(vec![InputContent::Text("partial".into())]),
                    details: Some(json!({})),
                    ..Default::default()
                });
                Ok(AgentToolResult {
                    content: Some(vec![InputContent::Text("ok".into())]),
                    details: Some(json!({})),
                    ..Default::default()
                })
            }
            .boxed()
        }),
    );
    let harness = create_runner(Arc::new(Mutex::new(vec![Arc::new(echo)])), false);
    let updates: Arc<Mutex<Vec<AgentToolResult>>> = Arc::default();

    let first = harness
        .runner
        .execute(
            harness.host.clone(),
            "call",
            "echo",
            json!({ "a": 1 }),
            NestedToolCallOptions {
                signal: None,
                on_update: Some({
                    let updates = updates.clone();
                    Arc::new(move |partial| updates.lock().push(partial))
                }),
            },
        )
        .await;
    let missing = harness
        .runner
        .execute(
            harness.host.clone(),
            "call",
            "missing",
            json!({}),
            NestedToolCallOptions::default(),
        )
        .await;

    assert_eq!(first.tool_call.id, "call/1");
    assert_eq!(missing.tool_call.id, "call/2");
    assert!(missing.is_error);
    assert_eq!(updates.lock().len(), 1);
    let rows: Vec<_> = harness.events.lock().iter().map(event_row).collect();
    let expected = [
        ("tool_execution_start", "call/1", "call"),
        ("tool_execution_update", "call/1", "call"),
        ("tool_execution_end", "call/1", "call"),
        ("tool_execution_start", "call/2", "call"),
        ("tool_execution_end", "call/2", "call"),
    ]
    .map(|(kind, id, parent)| (kind, id.to_owned(), parent.to_owned()));
    assert_eq!(rows, expected);
    let calls = harness
        .runner
        .take_record("call")
        .and_then(|summary| summary.calls)
        .expect("nested calls");
    assert_eq!(calls["complete"], json!(true));
    let records: Vec<Value> = calls["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .cloned()
        .map(without_duration)
        .collect();
    assert_eq!(
        records,
        vec![
            json!({ "id": "call/1", "name": "echo", "arguments": { "a": 1 }, "status": "ok" }),
            json!({
                "id": "call/2",
                "name": "missing",
                "arguments": {},
                "status": "error",
                "error": "Tool missing not found",
            }),
        ]
    );
    assert!(harness.runner.take_record("call").is_none());
    assert!(harness.runner.take_record("other").is_none());
}

#[tokio::test]
async fn records_calls_of_nested_tools_on_the_model_issued_call() {
    let leaf = tool("leaf", Arc::new(|_| async { Ok(empty_result()) }.boxed()));
    let tools: Tools = Arc::new(Mutex::new(vec![Arc::new(leaf)]));
    let harness = create_runner(tools.clone(), false);
    let runner = harness.runner.clone();
    let host = harness.host.clone();
    tools.lock().push(Arc::new(tool(
        "middle",
        Arc::new(move |execution: pixy_agent::types::ToolExecution| {
            let runner = runner.clone();
            let host = host.clone();
            async move {
                runner
                    .execute(
                        host,
                        &execution.tool_call_id,
                        "leaf",
                        json!({}),
                        NestedToolCallOptions::default(),
                    )
                    .await;
                Ok(empty_result())
            }
            .boxed()
        }),
    )));

    harness
        .runner
        .execute(
            harness.host.clone(),
            "call",
            "middle",
            json!({}),
            NestedToolCallOptions::default(),
        )
        .await;

    let calls = harness
        .runner
        .take_record("call")
        .and_then(|summary| summary.calls)
        .expect("nested calls");
    let ids: Vec<&str> = calls["calls"]
        .as_array()
        .expect("calls")
        .iter()
        .map(|call| call["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, ["call/1", "call/1/1"]);
}

#[tokio::test]
async fn sums_the_usage_of_nested_results_at_every_depth() {
    let leaf = tool(
        "leaf",
        Arc::new(|_| {
            async {
                Ok(AgentToolResult {
                    usage: Some(usage(10, 0.01)),
                    ..empty_result()
                })
            }
            .boxed()
        }),
    );
    let plain = tool("plain", Arc::new(|_| async { Ok(empty_result()) }.boxed()));
    let tools: Tools = Arc::new(Mutex::new(vec![Arc::new(leaf), Arc::new(plain)]));
    let harness = create_runner(tools.clone(), false);
    let runner = harness.runner.clone();
    let host = harness.host.clone();
    tools.lock().push(Arc::new(tool(
        "middle",
        Arc::new(move |execution: pixy_agent::types::ToolExecution| {
            let runner = runner.clone();
            let host = host.clone();
            async move {
                runner
                    .execute(
                        host,
                        &execution.tool_call_id,
                        "leaf",
                        json!({}),
                        NestedToolCallOptions::default(),
                    )
                    .await;
                Ok(AgentToolResult {
                    usage: Some(usage(5, 0.005)),
                    ..empty_result()
                })
            }
            .boxed()
        }),
    )));

    for (caller, name) in [
        ("call", "middle"),
        ("call", "leaf"),
        ("call", "plain"),
        ("free", "plain"),
    ] {
        harness
            .runner
            .execute(
                harness.host.clone(),
                caller,
                name,
                json!({}),
                NestedToolCallOptions::default(),
            )
            .await;
    }

    let summary = harness.runner.take_record("call").expect("summary");
    let total = summary.usage.expect("usage");
    assert_eq!(total.input, 25);
    assert!((total.cost.total - 0.025).abs() < 1e-10);
    let free = harness.runner.take_record("free").expect("free summary");
    assert_eq!(free.calls.expect("calls")["complete"], json!(true));
    assert!(free.usage.is_none());
}

#[tokio::test]
async fn serializes_concurrent_calls_to_sequential_tools() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active: Arc<Mutex<(usize, usize)>> = Arc::default();
    let make_tool = |name: &'static str| {
        let active = active.clone();
        let max_active = max_active.clone();
        let mut tool = tool(
            name,
            Arc::new(move |_| {
                let active = active.clone();
                let max_active = max_active.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    {
                        let mut max = max_active.lock();
                        let slot = if name == "sequential" {
                            &mut max.0
                        } else {
                            &mut max.1
                        };
                        *slot = (*slot).max(now);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    Ok(empty_result())
                }
                .boxed()
            }),
        );
        if name == "sequential" {
            tool.execution_mode = Some(ToolExecutionMode::Sequential);
        }
        Arc::new(tool)
    };
    let tools: Tools = Arc::new(Mutex::new(vec![
        make_tool("sequential"),
        make_tool("parallel"),
    ]));
    let harness = create_runner(tools, false);
    let run = |name: &'static str| {
        let runner = harness.runner.clone();
        let host = harness.host.clone();
        async move {
            runner
                .execute(
                    host,
                    "call",
                    name,
                    json!({}),
                    NestedToolCallOptions::default(),
                )
                .await
        }
    };

    futures::future::join_all([1, 2, 3].map(|_| run("sequential"))).await;
    futures::future::join_all([1, 2, 3].map(|_| run("parallel"))).await;

    assert_eq!(*max_active.lock(), (1, 3));
}

fn call(id: &str, arguments: Value) -> AgentToolCall {
    AgentToolCall {
        id: id.to_owned(),
        name: "t".to_owned(),
        arguments,
        thought_signature: None,
        namespace: None,
        arguments_error: None,
    }
}

#[test]
fn omits_oversized_arguments_and_drops_calls_beyond_the_limit() {
    let mut recorder = NestedCallRecorder::new();
    assert!(recorder.snapshot().is_none());
    let small = recorder.start(&call("a", json!({ "x": 1 })));
    recorder.finish(small, false, "");
    let snapshot = recorder.snapshot().expect("snapshot");
    assert_eq!(snapshot["complete"], json!(true));
    assert_eq!(
        without_duration(snapshot["calls"][0].clone()),
        json!({ "id": "a", "name": "t", "arguments": { "x": 1 }, "status": "ok" })
    );
    assert_eq!(snapshot["calls"].as_array().map(Vec::len), Some(1));

    let big = recorder.start(&call(
        "b",
        json!({ "text": "x".repeat(NESTED_CALL_LIMITS.max_argument_bytes_per_call) }),
    ));
    recorder.finish(big, true, &"e".repeat(1000));
    let snapshot = recorder.snapshot().expect("snapshot");
    assert_eq!(snapshot["complete"], json!(false));
    assert_eq!(snapshot["calls"][1]["id"], json!("b"));
    assert_eq!(snapshot["calls"][1]["status"], json!("error"));
    assert!(snapshot["calls"][1].get("arguments").is_none());
    assert!(
        snapshot["calls"][1]["argumentsBytes"]
            .as_u64()
            .expect("argumentsBytes") as usize
            > NESTED_CALL_LIMITS.max_argument_bytes_per_call
    );
    assert_eq!(
        snapshot["calls"][1]["error"].as_str().map(str::len),
        Some(NESTED_CALL_LIMITS.max_error_chars)
    );

    for index in 0..NESTED_CALL_LIMITS.max_calls {
        let record = recorder.start(&call(&format!("c{index}"), json!({})));
        recorder.finish(record, false, "");
    }
    assert_eq!(
        recorder.snapshot().expect("snapshot")["calls"]
            .as_array()
            .map(Vec::len),
        Some(NESTED_CALL_LIMITS.max_calls)
    );
}

#[test]
fn caps_the_total_argument_size_and_marks_unfinished_calls_incomplete() {
    let mut recorder = NestedCallRecorder::new();
    let chunk = json!({ "text": "x".repeat(7000) });
    let records: Vec<_> = (0..6)
        .map(|index| recorder.start(&call(&format!("c{index}"), chunk.clone())))
        .collect();
    let snapshot = recorder.snapshot().expect("snapshot");
    let calls = snapshot["calls"].as_array().expect("calls");
    assert_eq!(
        calls
            .iter()
            .filter(|entry| entry.get("arguments").is_some())
            .count(),
        4
    );
    assert!(calls.iter().all(|entry| entry["status"] == "unfinished"));
    assert_eq!(snapshot["complete"], json!(false));
    assert_eq!(records.len(), 6);
}
