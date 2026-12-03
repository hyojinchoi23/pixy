use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::StreamExt;
use pixy_agent::*;
use pixy_ai::types::{AssistantContent, Message, StopReason, StreamError};
use serde_json::json;
use tokio::sync::Notify;

use super::support::*;

#[tokio::test]
async fn configured_default_stream() {
    let (stream, requests) = scripted(vec![answer("fallback")]);
    let mut config = simple_config();
    config.default_stream_fn.set_default_stream_fn(Some(stream));
    let stream = agent_loop(
        vec![user("hello")],
        AgentContext::default(),
        config,
        None,
        None,
    );
    assert_eq!(
        roles(&stream.result().await.unwrap()),
        ["user", "assistant"]
    );
    assert_eq!(lock(&requests).len(), 1);
}

#[tokio::test]
async fn emits_message_lifecycle() {
    let (stream, _) = scripted(vec![answer("hi")]);
    let mut events = agent_loop(
        vec![user("hello")],
        AgentContext::default(),
        simple_config(),
        None,
        Some(stream),
    );
    let mut kinds = Vec::new();
    while let Some(event) = events.next().await {
        kinds.push(json!(event)["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        roles(&events.result().await.unwrap()),
        ["user", "assistant"]
    );
    assert_eq!(
        kinds,
        [
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "turn_end",
            "agent_end"
        ]
    );
}

#[tokio::test]
async fn provider_context_comes_only_from_transcript() {
    let system = message("system", "Transcript prompt");
    let (stream, requests) = scripted(vec![answer("done")]);
    let log = Events::default();
    run_agent_loop(
        vec![system.clone(), user("hello")],
        AgentContext::default(),
        simple_config(),
        log.sink(),
        None,
        Some(stream),
    )
    .await
    .unwrap();
    let requests = lock(&requests);
    let value = json!(&requests[0].context);
    assert_eq!(
        value.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["messages"]
    );
    let (Some(Message::System(initial)), Message::System(actual)) =
        (system.as_llm(), &requests[0].context.messages[0])
    else {
        panic!("first message should be the original system message")
    };
    assert!(Arc::ptr_eq(initial, actual));
}

#[tokio::test]
async fn converts_custom_messages() {
    let custom = decode(json!({"role":"notification","text":"hide","timestamp":1}));
    let context = AgentContext {
        messages: vec![custom],
        tools: None,
    };
    let mut config = simple_config();
    config.hooks.convert_to_llm = Some(Arc::new(|messages| {
        Box::pin(async move {
            assert_eq!(roles(&messages), ["notification", "user"]);
            Ok(default_convert_to_llm(messages))
        })
    }));
    let (stream, requests) = scripted(vec![answer("done")]);
    run(config, context, stream).await;
    assert_eq!(lock(&requests)[0].users(), ["go"]);
    assert_eq!(lock(&requests)[0].context.messages.len(), 1);
}

#[tokio::test]
async fn transform_precedes_conversion() {
    let mut config = simple_config();
    config.hooks.transform_context = Some(Arc::new(|(mut messages, _)| {
        Box::pin(async move {
            assert_eq!(messages.len(), 5);
            Ok(messages.split_off(3))
        })
    }));
    config.hooks.convert_to_llm = Some(Arc::new(|messages| {
        Box::pin(async move {
            assert_eq!(roles(&messages), ["assistant", "user"]);
            Ok(default_convert_to_llm(messages))
        })
    }));
    let history = AgentContext {
        messages: vec![
            user("old1"),
            Arc::new(answer("reply1")).into(),
            user("old2"),
            Arc::new(answer("reply2")).into(),
        ],
        tools: None,
    };
    let (stream, requests) = scripted(vec![answer("done")]);
    run(config, history, stream).await;
    assert_eq!(lock(&requests)[0].context.messages.len(), 2);
}

#[tokio::test]
async fn tool_results_and_usage_override() {
    let execute: ToolExecute = Arc::new(|input| {
        Box::pin(async move {
            assert_eq!(input.args, json!({"value":"hello"}));
            let mut result = result("echoed: hello");
            result.usage = Some(decode(json!({
                "input":1,"output":2,"cacheRead":3,"cacheWrite":4,"totalTokens":10,
                "cost":{"input":0.1,"output":0.2,"cacheRead":0.3,"cacheWrite":0.4,"total":1.0},
            })));
            Ok(result)
        })
    });
    let mut config = simple_config();
    let usage = json!({
        "input":5,"output":6,"cacheRead":7,"cacheWrite":8,"totalTokens":26,
        "cost":{"input":0.5,"output":0.6,"cacheRead":0.7,"cacheWrite":0.8,"total":2.6},
    });
    let patched = usage.clone();
    config.hooks.tool_calls.after_tool_call = Some(Arc::new(move |(ctx, _)| {
        assert_eq!(ctx.result.usage.unwrap().total_tokens, 10);
        let usage = decode(patched.clone());
        Box::pin(async move {
            Ok(Some(AgentToolResult {
                usage: Some(usage),
                ..Default::default()
            }))
        })
    }));
    let (stream, _) = scripted(vec![calls(&["hello"]), answer("done")]);
    let (events, messages) = run(config, context(echo(execute)), stream).await;
    assert_eq!(events.tool_ids("tool_execution_start"), ["hello"]);
    assert_eq!(events.matching("tool_execution_end")[0]["isError"], false);
    assert_eq!(results(&messages)[0]["usage"], usage);
}

#[tokio::test(start_paused = true)]
async fn duration_excludes_hooks_and_blocked_calls() {
    let execute = Arc::new(|_: ToolExecution| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok(result("done"))
        }) as futures::future::BoxFuture<'static, _>
    });
    let mut config = simple_config();
    config.hooks.tool_calls.before_tool_call = Some(Arc::new(|ctx, _| {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(
                (ctx.tool_call.id == "blocked").then(|| BeforeToolCallResult {
                    block: true,
                    reason: Some("no".into()),
                    terminate: None,
                }),
            )
        })
    }));
    let (stream, _) = scripted(vec![calls(&["ran", "blocked"]), answer("done")]);
    let (_, messages) = run(config, context(echo(execute)), stream).await;
    let results = results(&messages);
    assert!((25..100).contains(&results[0]["durationMs"].as_u64().unwrap()));
    assert_eq!(results[1]["isError"], true);
    assert!(results[1].get("durationMs").is_none());
}

#[tokio::test]
async fn never_executes_truncated_call() {
    let mut response = calls(&["hel"]);
    response.stop_reason = StopReason::Length;
    let (stream, requests) = scripted(vec![response, answer("done")]);
    let (events, messages) = run(simple_config(), context(echo(failing_tool())), stream).await;
    let end = events.matching("tool_execution_end");
    assert_eq!(end[0]["isError"], true);
    assert!(text(&end[0]["result"]).contains("output token limit"));
    assert_eq!(lock(&requests).len(), 2);
    assert_eq!(roles(&messages).last().unwrap(), "assistant");
}

#[tokio::test]
async fn before_hook_mutates_validated_arguments_without_revalidation() {
    let mut config = simple_config();
    config.hooks.tool_calls.before_tool_call = Some(Arc::new(|ctx, _| {
        assert_eq!(ctx.args, json!({"value":"hello"}));
        ctx.args["value"] = json!(123);
        Box::pin(async { Ok(None) })
    }));
    let execute: ToolExecute = Arc::new(|input| {
        Box::pin(async move {
            assert_eq!(input.args["value"], 123);
            Ok(result("done"))
        })
    });
    let (stream, _) = scripted(vec![calls(&["hello"]), answer("done")]);
    let (events, _) = run(config, context(echo(execute)), stream).await;
    assert_eq!(events.matching("tool_execution_end")[0]["isError"], false);
}

#[tokio::test]
async fn prepares_arguments_before_validation() {
    let execute: ToolExecute = Arc::new(|input| {
        Box::pin(async move {
            assert_eq!(
                input.args,
                json!({"edits":[{"oldText":"before","newText":"after"}]})
            );
            Ok(result("edited"))
        })
    });
    let mut edit = tool(
        "edit",
        json!({
            "type":"object","properties":{"edits":{"type":"array","items":{"type":"object","properties":{
                "oldText":{"type":"string"},"newText":{"type":"string"}},"required":["oldText","newText"]
            }}},"required":["edits"]
        }),
        execute,
    );
    edit.prepare_arguments = Some(Arc::new(|args| {
        Ok(json!({
            "edits":[{"oldText":args["oldText"],"newText":args["newText"]}]
        }))
    }));
    let (stream, _) = scripted(vec![
        assistant(
            vec![call(
                "edit-1",
                "edit",
                json!({"oldText":"before","newText":"after"}),
            )],
            StopReason::ToolUse,
        ),
        answer("done"),
    ]);
    let (events, _) = run(simple_config(), context(edit), stream).await;
    assert_eq!(events.matching("tool_execution_end")[0]["isError"], false);
}

#[tokio::test]
async fn parallel_completion_events_precede_source_order_messages() {
    let release = Arc::new(Notify::new());
    let release_tool = release.clone();
    let execute: ToolExecute = Arc::new(move |input| {
        let release = release_tool.clone();
        Box::pin(async move {
            if input.tool_call_id == "first" {
                release.notified().await;
            }
            Ok(result(&input.tool_call_id))
        })
    });
    let observe: AgentEventSink = Arc::new(move |event| {
        if matches!(event, AgentEvent::ToolExecutionEnd { tool_call_id, .. } if tool_call_id == "second")
        {
            release.notify_one();
        }
        Box::pin(async { Ok(()) })
    });
    let (stream, _) = scripted(vec![calls(&["first", "second"]), answer("done")]);
    let (events, messages) = run_with(
        simple_config(),
        context(echo(execute)),
        stream,
        None,
        Some(observe),
    )
    .await;
    assert_eq!(events.tool_ids("tool_execution_start"), ["first", "second"]);
    assert_eq!(events.tool_ids("tool_execution_end"), ["second", "first"]);
    assert_eq!(
        results(&messages)
            .iter()
            .map(|message| message["toolCallId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    let all = events.all();
    let second_end = all
        .iter()
        .rposition(|event| event["type"] == "tool_execution_end")
        .unwrap();
    let first_result = all
        .iter()
        .position(|event| {
            event["type"] == "message_start" && event["message"]["role"] == "toolResult"
        })
        .unwrap();
    assert!(second_end < first_result);
}

#[tokio::test]
async fn steering_is_injected_after_all_tools() {
    let finished = Arc::new(AtomicUsize::new(0));
    let tools = finished.clone();
    let execute: ToolExecute = Arc::new(move |input| {
        tools.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(result(&input.tool_call_id)) })
    });
    let mut config = simple_config();
    config.tool_execution = ToolExecutionMode::Sequential;
    config.hooks.get_steering_messages = Some(Arc::new(move |()| {
        let messages = match finished.swap(0, Ordering::SeqCst) {
            0 => Vec::new(),
            2 => vec![user("steer")],
            count => panic!("steering polled after only {count} tools"),
        };
        Box::pin(async { Ok(messages) })
    }));
    let (stream, requests) = scripted(vec![calls(&["first", "second"]), answer("done")]);
    let (_, messages) = run(config, context(echo(execute)), stream).await;
    assert_eq!(
        roles(&messages),
        [
            "system",
            "user",
            "assistant",
            "toolResult",
            "toolResult",
            "user",
            "assistant"
        ]
    );
    assert_eq!(lock(&requests)[1].users(), ["go", "steer"]);
}

async fn execution_order(modes: &[Option<ToolExecutionMode>], sequential: bool) {
    let tools: Vec<_> = modes
        .iter()
        .enumerate()
        .map(|(index, mode)| {
            let mut tool = tool(&format!("tool{index}"), json!({}), immediate());
            tool.execution_mode = *mode;
            Arc::new(tool)
        })
        .collect();
    let response = assistant(
        vec![
            call("a", "tool0", json!({})),
            call(
                "b",
                if modes.len() > 1 { "tool1" } else { "tool0" },
                json!({}),
            ),
        ],
        StopReason::ToolUse,
    );
    let (stream, _) = scripted(vec![response, answer("done")]);
    let context = AgentContext {
        messages: vec![],
        tools: Some(tools),
    };
    let (events, _) = run(simple_config(), context, stream).await;
    let ordered: Vec<_> = events
        .all()
        .into_iter()
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some("tool_execution_start" | "tool_execution_end")
            )
        })
        .collect();
    let pairs: Vec<_> = ordered
        .iter()
        .map(|event| {
            (
                event["type"].as_str().unwrap(),
                event["toolCallId"].as_str().unwrap(),
            )
        })
        .collect();
    let first_starts = [("tool_execution_start", "a"), ("tool_execution_start", "b")];
    if sequential {
        assert_eq!(
            pairs,
            [
                first_starts[0],
                ("tool_execution_end", "a"),
                first_starts[1],
                ("tool_execution_end", "b")
            ]
        );
    } else {
        assert_eq!(
            pairs,
            [
                first_starts[0],
                first_starts[1],
                ("tool_execution_end", "a"),
                ("tool_execution_end", "b")
            ]
        );
    }
}

#[tokio::test]
async fn tool_override_forces_sequential_execution() {
    execution_order(&[Some(ToolExecutionMode::Sequential)], true).await;
}

#[tokio::test]
async fn one_sequential_tool_serializes_whole_batch() {
    execution_order(
        &[
            Some(ToolExecutionMode::Parallel),
            Some(ToolExecutionMode::Sequential),
        ],
        true,
    )
    .await;
}

#[tokio::test]
async fn parallel_tools_execute_concurrently() {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let tools: Vec<_> = ["tool0", "tool1"]
        .into_iter()
        .map(|name| {
            let barrier = barrier.clone();
            let mut tool = tool(
                name,
                json!({}),
                Arc::new(move |_| {
                    let barrier = barrier.clone();
                    Box::pin(async move {
                        barrier.wait().await;
                        Ok(result("done"))
                    })
                }),
            );
            tool.execution_mode = Some(ToolExecutionMode::Parallel);
            Arc::new(tool)
        })
        .collect();
    let response = assistant(
        vec![call("a", "tool0", json!({})), call("b", "tool1", json!({}))],
        StopReason::ToolUse,
    );
    let (stream, _) = scripted(vec![response, answer("done")]);
    let (events, _) = tokio::time::timeout(
        Duration::from_secs(1),
        run(
            simple_config(),
            AgentContext {
                messages: vec![],
                tools: Some(tools),
            },
            stream,
        ),
    )
    .await
    .unwrap();
    assert_eq!(events.tool_ids("tool_execution_start"), ["a", "b"]);
    assert_eq!(events.matching("tool_execution_end").len(), 2);
}

async fn abort_batch(mode: ToolExecutionMode) {
    let signal = CancellationToken::new();
    let mut config = simple_config();
    config.tool_execution = mode;
    let hook_signal = signal.clone();
    let execute: ToolExecute = if mode == ToolExecutionMode::Parallel {
        config.hooks.tool_calls.before_tool_call = Some(Arc::new(move |ctx, _| {
            if ctx.tool_call.id == "second" {
                hook_signal.cancel();
            }
            Box::pin(async { Ok(None) })
        }));
        failing_tool()
    } else {
        Arc::new(move |input| {
            assert_eq!(input.tool_call_id, "first");
            hook_signal.cancel();
            Box::pin(async { Ok(result("first")) })
        })
    };
    let (stream, _) = scripted(vec![
        calls(&["first", "second", "third"]),
        assistant(vec![], StopReason::Aborted),
    ]);
    let (events, messages) =
        run_with(config, context(echo(execute)), stream, Some(signal), None).await;
    assert_eq!(
        events.tool_ids("tool_execution_start"),
        ["first", "second", "third"]
    );
    assert_eq!(events.matching("tool_execution_end").len(), 3);
    let results = results(&messages);
    assert_eq!(
        results
            .iter()
            .map(|item| item["toolCallId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["first", "second", "third"]
    );
    let skip = usize::from(mode == ToolExecutionMode::Sequential);
    assert!(
        results[skip..]
            .iter()
            .all(|item| item["isError"] == true && text(item) == "Operation aborted")
    );
}

#[tokio::test]
async fn sequential_abort_answers_every_call() {
    abort_batch(ToolExecutionMode::Sequential).await;
}

#[tokio::test]
async fn parallel_preflight_abort_answers_every_call() {
    abort_batch(ToolExecutionMode::Parallel).await;
}

#[tokio::test]
async fn finish_hook_runs_after_tool_messages_before_turn_end() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let log = order.clone();
    let mut config = simple_config();
    config.hooks.finish_turn = Some(Arc::new(move |(turn, _)| {
        assert_eq!(turn.tool_results.len(), 1);
        assert_eq!(roles(&turn.context.messages).last().unwrap(), "toolResult");
        lock(&log).push("finishTurn");
        Box::pin(async { Ok(Some(AgentTurnDecision::End)) })
    }));
    let log = order.clone();
    let observe: AgentEventSink = Arc::new(move |event| {
        match event {
            AgentEvent::MessageEnd { message }
                if matches!(message.as_llm(), Some(Message::ToolResult(_))) =>
            {
                lock(&log).push("message_end:toolResult")
            }
            AgentEvent::TurnEnd { .. } => lock(&log).push("turn_end"),
            _ => {}
        }
        Box::pin(async { Ok(()) })
    });
    let (stream, _) = scripted(vec![calls(&["hello"])]);
    run_with(
        config,
        context(echo(immediate())),
        stream,
        None,
        Some(observe),
    )
    .await;
    assert_eq!(
        *lock(&order),
        ["message_end:toolResult", "finishTurn", "turn_end"]
    );
}

fn counted_empty(count: Arc<AtomicUsize>) -> PollMessages {
    Arc::new(move |()| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(Vec::new()) })
    })
}

async fn hard_exit(reason: StopReason) {
    let mut config = simple_config();
    let steering = Arc::new(AtomicUsize::new(0));
    let follow_up = Arc::new(AtomicUsize::new(0));
    let order = Arc::new(Mutex::new(Vec::new()));
    let log = order.clone();
    config.hooks.get_steering_messages = Some(counted_empty(steering.clone()));
    config.hooks.get_follow_up_messages = Some(counted_empty(follow_up.clone()));
    config.hooks.finish_turn = Some(Arc::new(move |(turn, _)| {
        assert_eq!(json!(turn.message)["stopReason"], json!(reason));
        lock(&log).push("finishTurn");
        Box::pin(async { Ok(Some(AgentTurnDecision::Continue)) })
    }));
    let log = order.clone();
    let observe: AgentEventSink = Arc::new(move |event| {
        if let AgentEvent::TurnEnd { .. } = event {
            lock(&log).push("turn_end");
        }
        Box::pin(async { Ok(()) })
    });
    let (stream, requests) = scripted(vec![assistant(Vec::new(), reason)]);
    run_with(config, AgentContext::default(), stream, None, Some(observe)).await;
    assert_eq!(*lock(&order), ["finishTurn", "turn_end"]);
    assert_eq!(lock(&requests).len(), 1);
    assert_eq!(steering.load(Ordering::SeqCst), 1);
    assert_eq!(follow_up.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn error_response_finishes_without_continuing() {
    hard_exit(StopReason::Error).await;
}

#[tokio::test]
async fn aborted_response_finishes_without_continuing() {
    hard_exit(StopReason::Aborted).await;
}

#[tokio::test]
async fn action_end_skips_queue_polls_and_next_turn() {
    let mut config = simple_config();
    let steering = Arc::new(AtomicUsize::new(0));
    config.hooks.get_steering_messages = Some(counted_empty(steering.clone()));
    config.hooks.get_follow_up_messages =
        Some(Arc::new(|()| panic!("follow-up should not be polled")));
    config.hooks.prepare_next_turn = Some(Arc::new(|_| panic!("no next turn")));
    config.hooks.finish_turn = Some(Arc::new(|_| {
        Box::pin(async { Ok(Some(AgentTurnDecision::End)) })
    }));
    let (stream, requests) = scripted(vec![answer("first")]);
    run(config, AgentContext::default(), stream).await;
    assert_eq!(lock(&requests).len(), 1);
    assert_eq!(steering.load(Ordering::SeqCst), 1);
}

fn once_on_poll(trigger: usize, text: &'static str) -> PollMessages {
    let count = AtomicUsize::new(0);
    Arc::new(move |()| {
        let count = count.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move {
            Ok(if count == trigger {
                vec![user(text)]
            } else {
                vec![]
            })
        })
    })
}

enum Continuation {
    ContextOnly,
    Tools,
    Steering,
    FollowUp,
}

async fn continuation(cause: Continuation) {
    let mut config = simple_config();
    let count = Arc::new(AtomicUsize::new(0));
    let count_hook = count.clone();
    config.hooks.finish_turn = Some(Arc::new(move |_| {
        let previous = count_hook.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok((previous == 0).then_some(AgentTurnDecision::Continue)) })
    }));
    let mut first = answer("first");
    let mut ctx = AgentContext::default();
    let second_user = match cause {
        Continuation::ContextOnly => None,
        Continuation::Tools => {
            ctx = context(echo(immediate()));
            first = calls(&["tool"]);
            None
        }
        Continuation::Steering => {
            config.hooks.get_steering_messages = Some(once_on_poll(2, "steering"));
            Some("steering")
        }
        Continuation::FollowUp => {
            config.hooks.get_follow_up_messages = Some(once_on_poll(1, "follow-up"));
            Some("follow-up")
        }
    };
    let (stream, requests) = scripted(vec![first, answer("second")]);
    run(config, ctx, stream).await;
    let requests = lock(&requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    let users = requests[1].users();
    assert_eq!(
        users,
        std::iter::once("go").chain(second_user).collect::<Vec<_>>()
    );
    if matches!(cause, Continuation::Tools) {
        assert!(matches!(
            requests[1].context.messages.last(),
            Some(Message::ToolResult(_))
        ));
    }
}

#[tokio::test]
async fn explicit_continue_makes_one_context_only_request() {
    continuation(Continuation::ContextOnly).await;
}

#[tokio::test]
async fn tool_result_request_satisfies_explicit_continue() {
    continuation(Continuation::Tools).await;
}

#[tokio::test]
async fn steering_request_satisfies_explicit_continue() {
    continuation(Continuation::Steering).await;
}

#[tokio::test]
async fn follow_up_request_satisfies_explicit_continue() {
    continuation(Continuation::FollowUp).await;
}

#[tokio::test]
async fn prepare_request_sees_pending_messages_and_replaces_state() {
    let mut config = simple_config();
    config.hooks.get_steering_messages = Some(once_on_poll(1, "steering"));
    let events = Events::default();
    let sink = events.sink();
    let replacement = model_named("replacement");
    let next_model = replacement.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    let called = seen.clone();
    config.hooks.prepare_request = Some(Arc::new(move |(request, _)| {
        called.fetch_add(1, Ordering::SeqCst);
        let messages = json!(request.context.messages);
        assert_eq!(text(&messages[1]), "steering");
        let next_model = next_model.clone();
        Box::pin(async {
            Ok(Some(AgentRequestUpdate {
                context: Some(AgentContext {
                    messages: vec![user("canonical")],
                    tools: None,
                }),
                model: Some(next_model),
                thinking_level: Some(ThinkingLevel::High),
            }))
        })
    }));
    let (stream, requests) = scripted(vec![answer("done")]);
    run_agent_loop(
        vec![user("initial")],
        AgentContext::default(),
        config,
        sink,
        None,
        Some(stream),
    )
    .await
    .unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let end = events.matching("message_end");
    let request = &lock(&requests)[0];
    assert_eq!(text(&end[1]["message"]), "steering");
    assert!(Arc::ptr_eq(&request.model, &replacement));
    assert_eq!(request.users(), ["canonical"]);
    assert_eq!(request.options.reasoning, Some(ThinkingLevel::High));
}

#[tokio::test]
async fn prepare_request_does_not_poll_steering() {
    let available = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));
    let prepares = Arc::new(AtomicUsize::new(0));
    let mut config = simple_config();
    let queue = available.clone();
    let poll_count = polls.clone();
    config.hooks.get_steering_messages = Some(Arc::new(move |()| {
        poll_count.fetch_add(1, Ordering::SeqCst);
        let pending = queue.swap(false, Ordering::SeqCst);
        Box::pin(async move { Ok(if pending { vec![user("late")] } else { vec![] }) })
    }));
    let prepare_count = prepares.clone();
    config.hooks.prepare_request = Some(Arc::new(move |_| {
        if prepare_count.fetch_add(1, Ordering::SeqCst) == 0 {
            available.store(true, Ordering::SeqCst);
        }
        Box::pin(async { Ok(None) })
    }));
    let (stream, requests) = scripted(vec![answer("first"), answer("second")]);
    run(config, AgentContext::default(), stream).await;
    let requests = lock(&requests);
    assert_eq!(requests[0].users(), ["go"]);
    assert_eq!(requests[1].users(), ["go", "late"]);
    assert_eq!(polls.load(Ordering::SeqCst), 3);
    assert_eq!(prepares.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn prepare_next_turn_replaces_context_model_and_reasoning() {
    let mut config = simple_config();
    let prepares = Arc::new(AtomicUsize::new(0));
    let prepared = prepares.clone();
    config.hooks.prepare_next_turn = Some(Arc::new(move |(mut turn, _)| {
        prepared.fetch_add(1, Ordering::SeqCst);
        assert_eq!(turn.tool_results.len(), 1);
        turn.context.messages.retain(AgentMessage::is_system);
        Box::pin(async move {
            Ok(Some(AgentLoopTurnUpdate {
                context: Some(turn.context),
                model: Some(model_named("next")),
                thinking_level: Some(ThinkingLevel::High),
                messages: vec![message("system", "updated guidance")],
            }))
        })
    }));
    let (stream, requests) = scripted(vec![calls(&["tool"]), answer("done")]);
    let (_, transcript) = run(config, context(echo(immediate())), stream).await;
    let requests = lock(&requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(prepares.load(Ordering::SeqCst), 1);
    assert_eq!(requests[1].model.id, "next");
    assert_eq!(requests[1].options.reasoning, Some(ThinkingLevel::High));
    assert_eq!(
        json!(requests[1].context.messages[1])["content"],
        "updated guidance"
    );
    assert_eq!(requests[1].users().len(), 0);
    assert_eq!(results(&transcript).len(), 1);
}

#[tokio::test]
async fn steering_queued_during_next_turn_preparation_is_included() {
    let queued = Arc::new(AtomicBool::new(false));
    let queue = queued.clone();
    let mut config = simple_config();
    config.hooks.get_steering_messages = Some(Arc::new(move |()| {
        let pending = queue.swap(false, Ordering::SeqCst);
        Box::pin(async move {
            Ok(if pending {
                vec![user("during preparation")]
            } else {
                vec![]
            })
        })
    }));
    config.hooks.prepare_next_turn = Some(Arc::new(move |_| {
        queued.store(true, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }));
    let (stream, requests) = scripted(vec![calls(&["tool"]), answer("done")]);
    run(config, context(echo(immediate())), stream).await;
    let requests = lock(&requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].users(), ["go", "during preparation"]);
}

#[tokio::test]
async fn action_end_receives_finalized_turn_and_stops() {
    let mut config = simple_config();
    let steering = Arc::new(AtomicUsize::new(0));
    config.hooks.get_steering_messages = Some(counted_empty(steering.clone()));
    config.hooks.get_follow_up_messages = Some(Arc::new(|()| panic!("no follow-up poll expected")));
    config.hooks.finish_turn = Some(Arc::new(|(turn, _)| {
        assert!(turn.message.is_assistant());
        assert_eq!(json!(turn.tool_results[0])["toolCallId"], "hello");
        assert_eq!(
            roles(&turn.context.messages),
            ["system", "user", "assistant", "toolResult"]
        );
        assert_eq!(
            roles(&turn.new_messages),
            ["system", "user", "assistant", "toolResult"]
        );
        Box::pin(async { Ok(Some(AgentTurnDecision::End)) })
    }));
    let execute: ToolExecute = Arc::new(|input| {
        Box::pin(async move {
            assert_eq!(input.args["value"], "hello");
            Ok(result("hello"))
        })
    });
    let (stream, requests) = scripted(vec![calls(&["hello"])]);
    let (events, messages) = run(config, context(echo(execute)), stream).await;
    assert_eq!(
        roles(&messages),
        ["system", "user", "assistant", "toolResult"]
    );
    assert_eq!(
        events.kinds(),
        [
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "tool_execution_start",
            "tool_execution_end",
            "message_start",
            "message_end",
            "turn_end",
            "agent_end"
        ]
    );
    assert_eq!(lock(&requests).len(), 1);
    assert_eq!(steering.load(Ordering::SeqCst), 1);
}

async fn terminate_batch(block: bool, mix: bool, after: bool) {
    let mut config = simple_config();
    let mut ids = vec!["terminating"];
    if mix || !block {
        ids.push("more");
    }
    if block {
        config.hooks.tool_calls.before_tool_call = Some(Arc::new(|ctx, _| {
            let block = ctx.tool_call.id == "terminating";
            Box::pin(async move {
                Ok(block.then(|| BeforeToolCallResult {
                    block: true,
                    reason: Some("blocked".into()),
                    terminate: Some(true),
                }))
            })
        }));
    }
    if after {
        config.hooks.tool_calls.after_tool_call = Some(Arc::new(|_| {
            Box::pin(async {
                Ok(Some(AgentToolResult {
                    terminate: Some(true),
                    ..Default::default()
                }))
            })
        }));
    }
    let execute = Arc::new(move |input: ToolExecution| {
        Box::pin(async move {
            assert!(!block || input.tool_call_id != "terminating");
            let mut result = result(&input.tool_call_id);
            result.terminate = Some(!after && !(mix && input.tool_call_id == "more"));
            Ok(result)
        }) as futures::future::BoxFuture<'static, _>
    });
    let mut answers = vec![calls(&ids)];
    if mix {
        answers.push(answer("continued"));
    }
    let (stream, requests) = scripted(answers);
    let (events, messages) = run(config, context(echo(execute)), stream).await;
    assert_eq!(lock(&requests).len(), if mix { 2 } else { 1 });
    assert_eq!(results(&messages).len(), ids.len());
    let outcomes = events.matching("tool_execution_end");
    let first = outcomes
        .iter()
        .find(|event| event["toolCallId"] == "terminating")
        .unwrap();
    assert_eq!(first["isError"], block);
    assert_eq!(first["result"]["terminate"], true);
    if block {
        assert_eq!(text(&first["result"]), "blocked");
    }
}

#[tokio::test]
async fn all_terminating_results_end_the_run() {
    terminate_batch(false, false, false).await;
}

#[tokio::test]
async fn blocked_tool_can_terminate_the_run() {
    terminate_batch(true, false, false).await;
}

#[tokio::test]
async fn terminating_block_does_not_end_a_mixed_batch() {
    terminate_batch(true, true, false).await;
}

#[tokio::test]
async fn parallel_batch_continues_if_a_result_does_not_terminate() {
    terminate_batch(false, true, false).await;
}

#[tokio::test]
async fn after_hook_can_terminate_a_batch() {
    terminate_batch(false, false, true).await;
}

#[test]
fn continue_rejects_empty_context() {
    let error = agent_loop_continue(AgentContext::default(), simple_config(), None, None)
        .err()
        .unwrap();
    assert_eq!(error.message, "Cannot continue: no messages in context");
}

#[tokio::test]
async fn continue_does_not_emit_history() {
    let (stream, requests) = scripted(vec![answer("done")]);
    let context = AgentContext {
        messages: vec![user("existing")],
        tools: None,
    };
    let mut run = agent_loop_continue(context, simple_config(), None, Some(stream))
        .ok()
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = run.next().await {
        events.push(json!(event));
    }
    assert_eq!(lock(&requests)[0].users(), ["existing"]);
    assert_eq!(roles(&run.result().await.unwrap()), ["assistant"]);
    assert!(
        events
            .iter()
            .all(|event| event["message"]["role"] != "user")
    );
}

#[tokio::test]
async fn continue_lets_converter_handle_custom_tail() {
    let custom = message("custom", "custom input");
    let mut config = simple_config();
    config.hooks.convert_to_llm = Some(Arc::new(|messages| {
        Box::pin(async move {
            assert_eq!(roles(&messages), ["custom"]);
            Ok(default_convert_to_llm(vec![user(text(&json!(
                messages[0]
            )))]))
        })
    }));
    let (stream, requests) = scripted(vec![answer("done")]);
    let history = AgentContext {
        messages: vec![custom],
        tools: None,
    };
    let run = agent_loop_continue(history, config, None, Some(stream))
        .ok()
        .unwrap();
    assert_eq!(roles(&run.result().await.unwrap()), ["assistant"]);
    assert_eq!(lock(&requests)[0].users(), ["custom input"]);
}

async fn single_call(
    call: &str,
    args: serde_json::Value,
    tools: &[Arc<AgentTool>],
    hooks: &ToolCallHooks,
    signal: Option<CancellationToken>,
) -> AgentToolCallOutcome {
    let AssistantContent::ToolCall(call) = super::support::call("id", call, args) else {
        unreachable!()
    };
    run_tool_call(
        call,
        RunToolCallOptions {
            tools,
            hooks,
            signal,
            on_update: None,
            assistant_message: Arc::new(answer("context")),
            context: &AgentContext::default(),
        },
    )
    .await
}

#[tokio::test]
async fn run_tool_call_validates_runs_hooks_and_returns_failures() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let log = order.clone();
    let execute: ToolExecute = Arc::new(move |input| {
        lock(&log).push("execute");
        Box::pin(async move {
            assert_eq!(input.args["value"], "adjusted");
            Ok(result("ran"))
        })
    });
    let mut tool = echo(execute);
    let log = order.clone();
    tool.prepare_arguments = Some(Arc::new(move |input| {
        lock(&log).push("prepare");
        Ok(input)
    }));
    let log = order.clone();
    let before_tool_call: BeforeToolCall = Arc::new(move |ctx, _| {
        lock(&log).push("before");
        if ctx.args["value"] == "block" {
            return Box::pin(async {
                Ok(Some(BeforeToolCallResult {
                    block: true,
                    reason: Some("no".into()),
                    terminate: None,
                }))
            });
        }
        assert_eq!(ctx.args["value"], "42");
        ctx.args["value"] = json!("adjusted");
        Box::pin(async { Ok(None) })
    });
    let log = order.clone();
    let after_tool_call: AfterToolCall = Arc::new(move |(ctx, _)| {
        lock(&log).push("after");
        assert_eq!(text(&json!(ctx.result)), "ran");
        Box::pin(async { Ok(Some(result("patched"))) })
    });
    let hooks = ToolCallHooks {
        before_tool_call: Some(before_tool_call),
        after_tool_call: Some(after_tool_call),
    };
    let tools = [Arc::new(tool)];
    let success = single_call("echo", json!({"value":42}), &tools, &hooks, None).await;
    assert_eq!(text(&json!(success.result)), "patched");
    assert!(!success.is_error);
    assert_eq!(*lock(&order), ["prepare", "before", "execute", "after"]);
    let blocked = single_call("echo", json!({"value":"block"}), &tools, &hooks, None).await;
    assert!(blocked.is_error);
    assert_eq!(text(&json!(blocked.result)), "no");
    let invalid = single_call("echo", json!({"value":{}}), &tools, &hooks, None).await;
    assert!(invalid.is_error);
    assert!(text(&json!(invalid.result)).contains("Validation failed for tool \"echo\""));
    let unknown = single_call("other", json!({}), &tools, &hooks, None).await;
    assert_eq!(text(&json!(unknown.result)), "Tool other not found");
    let signal = CancellationToken::new();
    signal.cancel();
    let stopped = single_call("echo", json!({}), &tools, &hooks, Some(signal)).await;
    assert_eq!(text(&json!(stopped.result)), "Operation aborted");
    assert_eq!(
        *lock(&order),
        [
            "prepare", "before", "execute", "after", "prepare", "before", "prepare"
        ]
    );
    let throwing = [Arc::new(echo(Arc::new(|_| {
        Box::pin(async { Err(StreamError::new("tool failed")) })
    })))];
    let failed = single_call(
        "echo",
        json!({"value":"valid"}),
        &throwing,
        &ToolCallHooks::default(),
        None,
    )
    .await;
    assert!(failed.is_error);
    assert_eq!(text(&json!(failed.result)), "tool failed");
}

#[tokio::test]
async fn after_hook_replaces_or_drops_structured_content() {
    let tools = [Arc::new(echo(Arc::new(|_| {
        Box::pin(async {
            let mut result = result("original");
            result.structured_content = Some(json!({"value":"original"}));
            Ok(result)
        })
    })))];
    for replacement in [Some(json!({"redacted":true})), None] {
        let next = replacement.clone();
        let hooks = ToolCallHooks {
            before_tool_call: None,
            after_tool_call: Some(Arc::new(move |_| {
                let mut result = result("changed");
                result.structured_content = next.clone();
                Box::pin(async { Ok(Some(result)) })
            })),
        };
        let outcome = single_call("echo", json!({"value":"valid"}), &tools, &hooks, None).await;
        assert_eq!(text(&json!(outcome.result)), "changed");
        assert_eq!(outcome.result.structured_content, replacement);
    }
}

#[tokio::test]
async fn coerces_integer_arguments_for_typed_rust_tools() {
    let execute: ToolExecute = Arc::new(|input| {
        Box::pin(async move {
            assert_eq!(input.args["count"].as_i64(), Some(42));
            Ok(result("done"))
        })
    });
    let tools = [Arc::new(tool(
        "count",
        json!({
            "type":"object", "properties":{"count":{"type":"integer"}}, "required":["count"]
        }),
        execute,
    ))];
    let outcome = single_call(
        "count",
        json!({"count":"42"}),
        &tools,
        &ToolCallHooks::default(),
        None,
    )
    .await;
    assert!(!outcome.is_error);
}
