use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use futures::future::poll_fn;
use pixy_agent::*;
use pixy_ai::{
    types::{Message, Model, StopReason, StreamError, StreamHooks},
    utils::identity::{ClientAttribution, UserAgentMode, UserAgentName},
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::support::*;

pub(super) fn new_agent(stream: StreamFn, initial: AgentInitialState) -> Agent {
    Agent::new(AgentOptions {
        stream_fn: Some(stream),
        initial_state: Some(Arc::new(initial)),
        ..Default::default()
    })
    .unwrap()
}

fn unused() -> StreamFn {
    Arc::new(|_, _, _| panic!("unexpected provider request"))
}

fn named(name: &str) -> Arc<AgentTool> {
    Arc::new(tool(name, json!({"type":"object"}), immediate()))
}

fn initial_prompt() -> AgentInitialState {
    AgentInitialState {
        system_prompt: Some("You are helpful.".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn uses_host_default_stream() {
    let (stream, requests) = scripted(vec![answer("done")]);
    let mut fallback = DefaultStreamFn::default();
    fallback.set_default_stream_fn(Some(stream));
    let agent = Agent::new(AgentOptions {
        default_stream_fn: fallback,
        ..Default::default()
    })
    .unwrap();
    agent.prompt("hello").await.unwrap();
    assert_eq!(lock(&requests).len(), 1);
}

#[test]
fn default_state() {
    let agent = new_agent(unused(), AgentInitialState::default());
    let state = agent.state();
    assert_eq!(state.model.id, "unknown");
    assert_eq!(state.thinking_level, ThinkingLevel::Off);
    assert!(
        state.tools.is_empty() && state.messages.is_empty() && state.pending_tool_calls.is_empty()
    );
    assert!(!state.is_streaming);
    assert!(state.streaming_message.is_none() && state.error_message.is_none());
}

#[test]
fn published_histories_preserve_their_own_messages_after_clear() {
    let agent = new_agent(unused(), AgentInitialState::default());
    agent.set_messages(vec![user("first")]);
    let first = agent.start_published_history();
    agent.set_messages(vec![user("first"), user("second")]);
    let second = agent.start_published_history();

    agent.set_messages(Vec::new());

    assert_eq!(json!(first.capture()), json!([user("first")]));
    assert_eq!(
        json!(second.capture()),
        json!([user("first"), user("second")])
    );
}

#[test]
fn custom_initial_state() {
    let model = model_named("custom");
    let agent = new_agent(
        unused(),
        AgentInitialState {
            system_prompt: Some("You are a helpful assistant.".into()),
            model: Some(model.clone()),
            thinking_level: Some(ThinkingLevel::Low),
            ..Default::default()
        },
    );
    let state = agent.state();
    assert!(Arc::ptr_eq(&state.model, &model));
    assert_eq!(state.thinking_level, ThinkingLevel::Low);
    assert_eq!(
        json!(state.messages),
        json!([{"role":"system","content":"You are a helpful assistant.","timestamp":0}])
    );
}

#[test]
fn initial_prompt_and_tools_are_in_transcript() {
    let agent = new_agent(
        unused(),
        AgentInitialState {
            tools: vec![named("echo")],
            ..initial_prompt()
        },
    );
    let message = json!(agent.state().messages[0]);
    assert_eq!(message["role"], "system");
    assert_eq!(message["content"], "You are helpful.");
    assert_eq!(message["toolsAdded"][0]["name"], "echo");
}

fn tool_fields(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| match message {
            Message::System(message) => vec![
                format!(
                    "+{}",
                    message
                        .tools_added
                        .iter()
                        .map(|tool| tool.name.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                format!(
                    "-{}",
                    message
                        .tools_removed
                        .iter()
                        .map(|tool| tool.name.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            ],
            _ => Vec::new(),
        })
        .collect()
}

#[tokio::test]
async fn tool_loadout_change_is_declared_once() {
    let (stream, requests) = scripted(vec![answer("done"), answer("done"), answer("done")]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            tools: vec![named("first")],
            ..initial_prompt()
        },
    );
    agent.prompt("one").await.unwrap();
    let second = named("second");
    agent.set_tools(vec![second.clone()]);
    agent.prompt("two").await.unwrap();
    agent.prompt("three").await.unwrap();
    let requests: Vec<_> = lock(&requests)
        .iter()
        .map(|request| tool_fields(&request.context.messages))
        .collect();
    assert_eq!(
        requests,
        [
            vec!["+first", "-"],
            vec!["+first", "-", "+second", "-first"],
            vec!["+first", "-", "+second", "-first"],
        ]
    );
    let state = agent.state();
    let update = json!(state.messages[3]);
    assert_eq!(
        update,
        json!({
            "role":"system","content":"","toolsAdded":[second.declaration()],"toolsRemoved":[{"name":"first"}],
            "timestamp":update["timestamp"],
        })
    );
    assert!(update["timestamp"].is_number());
    assert!(
        json!(state.messages[0])["toolsAdded"][0]
            .get("execute")
            .is_none()
    );
}

#[tokio::test]
async fn merges_tool_changes_into_pending_system_message() {
    let (stream, requests) = scripted(vec![answer("done")]);
    let agent = new_agent(stream, initial_prompt());
    let echo = named("echo");
    agent.set_tools(vec![echo.clone()]);
    let mut pending = json!({"role":"system","content":"","sections":{"skills":"<skills>x</skills>"},"timestamp":1});
    agent
        .prompt(vec![decode(pending.clone()), user("hi")])
        .await
        .unwrap();
    let request = &lock(&requests)[0];
    assert_eq!(
        request
            .context
            .messages
            .iter()
            .filter(|message| matches!(message, Message::System(_)))
            .count(),
        2
    );
    pending["toolsAdded"] = json!([echo.declaration()]);
    assert_eq!(json!(agent.state().messages[1]), pending);
}

#[tokio::test]
async fn rewrites_conflicting_pending_tool_declarations() {
    let (stream, _) = scripted(vec![answer("done")]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            tools: vec![named("first")],
            ..initial_prompt()
        },
    );
    let mut pending =
        json!({"role":"system","content":"","sections":{"note":"<note>x</note>"},"timestamp":1});
    let clean = pending.clone();
    pending["toolsAdded"] = json!([named("second").declaration()]);
    pending["toolsRemoved"] = json!([{"name":"first"}]);
    agent
        .prompt(vec![decode(pending), user("hi")])
        .await
        .unwrap();
    let state = agent.state();
    assert_eq!(json!(state.messages[1]), clean);
    let tools = pixy_ai::utils::transcript::get_current_tools(
        state.messages.iter().filter_map(AgentMessage::as_llm),
    );
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["first"]
    );
}

#[test]
fn reset_replays_system_baseline() {
    let agent = new_agent(
        unused(),
        AgentInitialState {
            tools: vec![named("echo")],
            messages: vec![user("old")],
            ..initial_prompt()
        },
    );
    agent.reset().unwrap();
    let state = agent.state();
    assert_eq!(roles(&state.messages), ["system"]);
    let baseline = json!(state.messages[0]);
    assert_eq!(baseline["content"], "You are helpful.");
    assert_eq!(baseline["toolsAdded"][0]["name"], "echo");
}

#[tokio::test]
async fn subscribers_see_events_and_can_unsubscribe() {
    let (stream, _) = scripted(vec![answer("done"), answer("done")]);
    let agent = new_agent(stream, AgentInitialState::default());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let unsubscribe = agent.subscribe(Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }));
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    agent.set_thinking_level(ThinkingLevel::Low);
    assert_eq!(agent.state().thinking_level, ThinkingLevel::Low);
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    agent.prompt("hi").await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 8);
    unsubscribe();
    agent.prompt("bye").await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 8);
}

#[tokio::test]
async fn stream_failure_emits_full_lifecycle() {
    let stream: StreamFn =
        Arc::new(|_, _, _| Box::pin(async { Err(StreamError::new("provider exploded")) }));
    let agent = new_agent(stream, AgentInitialState::default());
    let events = Events::default();
    let sink = events.sink();
    let _unsubscribe = agent.subscribe(Arc::new(move |(event, _)| sink(event)));
    agent.prompt("go").await.unwrap();
    assert_eq!(
        events.kinds(),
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
    let state = agent.state();
    let last = json!(state.messages.last());
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["stopReason"], "error");
    assert_eq!(last["errorMessage"], "provider exploded");
    assert_eq!(state.error_message.as_deref(), Some("provider exploded"));
}

async fn await_end_listener(on_idle: bool) {
    let (stream, _) = scripted(vec![answer("done")]);
    let agent = new_agent(stream, AgentInitialState::default());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let finished = Arc::new(AtomicBool::new(false));
    let (ready, gate, done) = (entered.clone(), release.clone(), finished.clone());
    let _unsubscribe = agent.subscribe(Arc::new(move |(event, _)| {
        let (ready, gate, done) = (ready.clone(), gate.clone(), done.clone());
        Box::pin(async move {
            if matches!(event, AgentEvent::AgentEnd { .. }) {
                ready.notify_one();
                gate.notified().await;
                done.store(true, Ordering::SeqCst);
            }
            Ok(())
        })
    }));
    let active = agent.clone();
    let mut prompt = tokio::spawn(async move { active.prompt("go").await.unwrap() });
    entered.notified().await;
    assert!(agent.state().is_streaming && !finished.load(Ordering::SeqCst));
    if on_idle {
        let mut idle = Box::pin(agent.wait_for_idle());
        poll_fn(|cx| {
            assert!(std::future::Future::poll(idle.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        release.notify_one();
        idle.await;
    } else {
        poll_fn(|cx| {
            assert!(std::future::Future::poll(std::pin::Pin::new(&mut prompt), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        release.notify_one();
    }
    prompt.await.unwrap();
    assert!(finished.load(Ordering::SeqCst) && !agent.state().is_streaming);
}

#[tokio::test]
async fn prompt_waits_for_async_end_listener() {
    await_end_listener(false).await;
}

#[tokio::test]
async fn wait_for_idle_waits_for_async_end_listener() {
    await_end_listener(true).await;
}

#[tokio::test]
async fn subscribers_receive_active_abort_signal() {
    let (stream, _) = scripted(vec![answer("done")]);
    let agent = new_agent(stream, AgentInitialState::default());
    let received = Arc::new(Mutex::new(None::<CancellationToken>));
    let seen = received.clone();
    let active = agent.clone();
    let unsubscribe = agent.subscribe(Arc::new(move |(event, signal)| {
        if matches!(event, AgentEvent::AgentStart) {
            assert!(!signal.is_cancelled());
            assert!(!active.signal().unwrap().is_cancelled());
            *lock(&seen) = Some(signal);
            active.abort();
        }
        Box::pin(async { Ok(()) })
    }));
    agent.prompt("go").await.unwrap();
    assert!(lock(&received).as_ref().unwrap().is_cancelled());
    assert!(agent.signal().is_none());
    unsubscribe();
}

async fn late_tool_updates(parallel: bool) {
    let late = Arc::new(Mutex::new(None::<AgentToolUpdateCallback>));
    let release = Arc::new(Notify::new());
    let settled = Arc::new(Notify::new());
    let (stored, gate) = (late.clone(), release.clone());
    let execute: ToolExecute = Arc::new(move |input| {
        let (stored, gate) = (stored.clone(), gate.clone());
        Box::pin(async move {
            if input.tool_call_id == "second" {
                gate.notified().await;
            } else {
                if !parallel {
                    (input.on_update)(result("during"));
                }
                *lock(&stored) = Some(input.on_update);
            }
            Ok(result("done"))
        })
    });
    let ids: &[&str] = if parallel {
        &["first", "second"]
    } else {
        &["first"]
    };
    let (stream, _) = scripted(vec![calls(ids), answer("done")]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            tools: vec![Arc::new(echo(execute))],
            ..Default::default()
        },
    );
    let events = Events::default();
    let sink = events.sink();
    let ready = settled.clone();
    let _unsubscribe = agent.subscribe(Arc::new(move |(event, _)| {
        let output = sink(event.clone());
        if matches!(event, AgentEvent::ToolExecutionEnd { tool_call_id, .. } if tool_call_id == "first") {
            ready.notify_one();
        }
        output
    }));
    let active = agent.clone();
    let run = tokio::spawn(async move { active.prompt("go").await.unwrap() });
    settled.notified().await;
    if !parallel {
        agent.wait_for_idle().await;
    }
    let before = events.all().len();
    let callback = lock(&late).take().unwrap();
    callback(result("late"));
    tokio::task::yield_now().await;
    assert_eq!(events.all().len(), before);
    release.notify_one();
    run.await.unwrap();
    assert_eq!(
        events.matching("tool_execution_update").len(),
        usize::from(!parallel)
    );
}

#[tokio::test]
async fn ignores_updates_after_tool_settles() {
    late_tool_updates(false).await;
}

#[tokio::test]
async fn ignores_settled_parallel_tool_updates_while_peer_runs() {
    late_tool_updates(true).await;
}

#[test]
fn replacing_the_selected_model_requires_the_expected_one() {
    let agent = new_agent(unused(), AgentInitialState::default());
    let old = model_named("old");
    let chosen = model_named("chosen");
    assert!(!agent.replace_selected_model(&old, model_named("refreshed")));
    agent.set_model(old.clone());
    agent.set_model(chosen.clone());
    assert!(!agent.replace_selected_model(&old, model_named("refreshed")));
    assert!(Arc::ptr_eq(&agent.selected_model().unwrap(), &chosen));
    let refreshed = model_named("chosen");
    assert!(agent.replace_selected_model(&chosen, refreshed.clone()));
    assert!(Arc::ptr_eq(&agent.selected_model().unwrap(), &refreshed));
}

#[test]
fn state_mutators_copy_top_level_collections() {
    let agent = new_agent(unused(), AgentInitialState::default());
    let model = model_named("new");
    agent.set_model(model.clone());
    agent.set_thinking_level(ThinkingLevel::High);
    let mut tools = vec![named("echo")];
    agent.set_tools(tools.clone());
    tools.clear();
    let mut messages = vec![user("first")];
    agent.set_messages(messages.clone());
    messages.clear();
    assert_eq!(agent.state().tools.len(), 1);
    assert_eq!(agent.state().messages.len(), 1);
    assert!(Arc::ptr_eq(&agent.state().model, &model));
    assert_eq!(agent.state().thinking_level, ThinkingLevel::High);
    let new_message = user("second");
    let mut snapshot = agent.state().messages;
    snapshot.push(new_message.clone());
    agent.set_messages(snapshot);
    let state = agent.state();
    assert_eq!(state.messages.len(), 2);
    if let (Some(Message::User(left)), Some(Message::User(right))) =
        (new_message.as_llm(), state.messages[1].as_llm())
    {
        assert!(Arc::ptr_eq(left, right));
    } else {
        panic!("expected appended user message");
    }
    agent.reset().unwrap();
    assert!(agent.state().messages.is_empty());
}

#[test]
fn steering_queue_does_not_append_to_transcript() {
    let agent = new_agent(unused(), AgentInitialState::default());
    agent.steer(user("steering"));
    assert!(agent.state().messages.is_empty());
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "steering");
}

#[test]
fn follow_up_queue_does_not_append_to_transcript() {
    let agent = new_agent(unused(), AgentInitialState::default());
    agent.follow_up(user("follow-up"));
    assert!(agent.state().messages.is_empty());
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "follow-up");
}

#[test]
fn can_abort_an_idle_agent() {
    let agent = new_agent(unused(), AgentInitialState::default());
    agent.abort();
    assert!(agent.signal().is_none());
}

enum BusyAction {
    Reset,
    Prompt,
    Continue,
}

async fn rejects_busy_operation(action: BusyAction) {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let agent = {
        let (ready, gate) = (entered.clone(), release.clone());
        new_agent(
            Arc::new(move |_, _, _| {
                let (ready, gate) = (ready.clone(), gate.clone());
                Box::pin(async move {
                    ready.notify_one();
                    gate.notified().await;
                    Ok(finish_response(answer("done")))
                })
            }),
            AgentInitialState::default(),
        )
    };
    let active = agent.clone();
    let run = tokio::spawn(async move { active.prompt("first").await.unwrap() });
    entered.notified().await;
    assert!(agent.state().is_streaming);
    assert_eq!(roles(&agent.state().messages), ["user"]);
    let (error, expected) = match action {
        BusyAction::Reset => (
            agent.reset().unwrap_err(),
            "Agent is already processing. Wait for completion before resetting.",
        ),
        BusyAction::Prompt => (
            agent.prompt("second").await.unwrap_err(),
            "Agent is already processing a prompt. Use steer() or followUp() to queue messages, or wait for completion.",
        ),
        BusyAction::Continue => (
            agent.r#continue().await.unwrap_err(),
            "Agent is already processing. Wait for completion before continuing.",
        ),
    };
    assert_eq!(error.message, expected);
    assert!(agent.state().is_streaming);
    assert_eq!(roles(&agent.state().messages), ["user"]);
    release.notify_one();
    run.await.unwrap();
    assert!(!agent.state().is_streaming);
    assert_eq!(roles(&agent.state().messages), ["user", "assistant"]);
}

#[tokio::test]
async fn rejects_reset_during_run_without_corrupting_transcript() {
    rejects_busy_operation(BusyAction::Reset).await;
}

#[tokio::test]
async fn rejects_prompt_during_run() {
    rejects_busy_operation(BusyAction::Prompt).await;
}

#[tokio::test]
async fn rejects_continue_during_run() {
    rejects_busy_operation(BusyAction::Continue).await;
}

#[tokio::test]
async fn continue_runs_follow_up_after_assistant_tail() {
    let (stream, requests) = scripted(vec![answer("done")]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            messages: vec![Arc::new(answer("previous")).into()],
            ..Default::default()
        },
    );
    agent.follow_up(user("queued follow-up"));
    agent.r#continue().await.unwrap();
    assert_eq!(lock(&requests)[0].users(), ["queued follow-up"]);
    assert!(agent.state().messages.last().unwrap().is_assistant());
}

async fn steering_for_tail(mode: QueueMode, assistant_tail: bool) {
    let count = if mode == QueueMode::All { 1 } else { 2 };
    let (stream, requests) = scripted(vec![answer("done"); count]);
    let tail = if assistant_tail {
        Arc::new(answer("previous")).into()
    } else {
        user("previous")
    };
    let agent = new_agent(
        stream,
        AgentInitialState {
            messages: vec![tail],
            ..Default::default()
        },
    );
    agent.set_steering_mode(mode);
    agent.steer(user("first"));
    agent.steer(user("second"));
    agent.r#continue().await.unwrap();
    let requests = lock(&requests);
    assert_eq!(requests.len(), count);
    let first = requests[0].users();
    assert!(first.contains(&"first".into()));
    assert_eq!(first.contains(&"second".into()), mode == QueueMode::All);
    if mode == QueueMode::OneAtATime {
        assert!(requests[1].users().contains(&"second".into()));
    }
}

#[tokio::test]
async fn continue_assistant_tail_drains_one_steering_per_turn() {
    steering_for_tail(QueueMode::OneAtATime, true).await;
}

#[tokio::test]
async fn continue_assistant_tail_can_drain_all_steering() {
    steering_for_tail(QueueMode::All, true).await;
}

#[tokio::test]
async fn legacy_prepare_next_turn_receives_signal() {
    let (stream, requests) = scripted(vec![calls(&["one"]), answer("done")]);
    let seen = Arc::new(AtomicBool::new(false));
    let called = seen.clone();
    let agent = new_agent(
        stream,
        AgentInitialState {
            tools: vec![Arc::new(echo(immediate()))],
            ..Default::default()
        },
    );
    agent.update_options(|options| {
        options.prepare_next_turn = Some(Arc::new(move |signal| {
            called.store(
                signal.is_some_and(|signal| !signal.is_cancelled()),
                Ordering::SeqCst,
            );
            Box::pin(async { Ok(None) })
        }))
    });
    agent.prompt("go").await.unwrap();
    assert_eq!(lock(&requests).len(), 2);
    assert!(seen.load(Ordering::SeqCst));
}

#[tokio::test]
async fn finish_turn_receives_context_and_active_signal() {
    let (stream, requests) = scripted(vec![calls(&["one"])]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            tools: vec![Arc::new(echo(immediate()))],
            ..Default::default()
        },
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    agent.update_options(|options| {
        options.hooks.finish_turn = Some(Arc::new(move |(turn, signal)| {
            assert_eq!(
                roles(&turn.context.messages),
                ["system", "user", "assistant", "toolResult"]
            );
            assert!(signal.is_some_and(|signal| !signal.is_cancelled()));
            called.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Some(AgentTurnDecision::End)) })
        }))
    });
    agent.prompt("go").await.unwrap();
    assert_eq!(lock(&requests).len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

async fn rejects_empty_queued_continue(system_only: bool) {
    let initial = if system_only {
        initial_prompt()
    } else {
        AgentInitialState::default()
    };
    let agent = new_agent(unused(), initial);
    agent.steer(user("steering"));
    agent.follow_up(user("follow-up"));
    assert_eq!(
        agent.r#continue().await.unwrap_err().message,
        "No messages to continue from"
    );
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "steering");
    agent.clear_steering_queue();
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "follow-up");
}

#[tokio::test]
async fn rejects_empty_queued_continue_without_draining() {
    rejects_empty_queued_continue(false).await;
}

#[tokio::test]
async fn rejects_system_only_queued_continue_without_draining() {
    rejects_empty_queued_continue(true).await;
}

async fn continuation_defers_follow_up(tool_tail: bool) {
    let (stream, requests) = scripted(vec![answer("first"), answer("second")]);
    let mut messages = vec![user("previous")];
    if tool_tail {
        messages.push(Arc::new(calls(&["id"])).into());
        messages.push(decode(
            json!({"role":"toolResult","toolCallId":"id","toolName":"echo",
            "content":[],"isError":false,"timestamp":1}),
        ));
    }
    let agent = new_agent(
        stream,
        AgentInitialState {
            messages,
            ..Default::default()
        },
    );
    agent.follow_up(user("follow-up"));
    agent.r#continue().await.unwrap();
    let requests = lock(&requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].users(), ["previous"]);
    assert_eq!(requests[1].users(), ["previous", "follow-up"]);
}

#[tokio::test]
async fn continue_defers_follow_up_after_user_tail() {
    continuation_defers_follow_up(false).await;
}

#[tokio::test]
async fn continue_defers_follow_up_after_tool_result_tail() {
    continuation_defers_follow_up(true).await;
}

#[tokio::test]
async fn continue_user_tail_drains_one_steering_per_turn() {
    steering_for_tail(QueueMode::OneAtATime, false).await;
}

#[tokio::test]
async fn continue_user_tail_can_drain_all_steering() {
    steering_for_tail(QueueMode::All, false).await;
}

#[tokio::test]
async fn continuation_prioritizes_steering_before_follow_up() {
    let (stream, requests) = scripted(vec![answer("first"), answer("second")]);
    let agent = new_agent(
        stream,
        AgentInitialState {
            messages: vec![user("previous")],
            ..Default::default()
        },
    );
    agent.follow_up(user("follow-up"));
    agent.steer(user("steering"));
    agent.r#continue().await.unwrap();
    let requests = lock(&requests);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].users(), ["previous", "steering"]);
    assert_eq!(requests[1].users(), ["previous", "steering", "follow-up"]);
}

async fn keeps_queue_on_exit(reason: StopReason, decision: AgentTurnDecision) {
    let (stream, requests) = scripted(vec![assistant(vec![], reason)]);
    let agent = new_agent(stream, AgentInitialState::default());
    let active = agent.clone();
    let unsubscribe = agent.subscribe(Arc::new(move |(event, _)| {
        if matches!(event, AgentEvent::MessageStart { message } if message.is_assistant()) {
            active.steer(user("during response"));
            active.follow_up(user("follow-up"));
        }
        Box::pin(async { Ok(()) })
    }));
    agent.update_options(|options| {
        options.hooks.finish_turn = Some(Arc::new(move |_| {
            Box::pin(async move { Ok(Some(decision)) })
        }))
    });
    agent.prompt("go").await.unwrap();
    assert_eq!(lock(&requests).len(), 1);
    assert_eq!(
        text(&json!(agent.peek_queued_messages()[0])),
        "during response"
    );
    agent.clear_steering_queue();
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "follow-up");
    unsubscribe();
}

#[tokio::test]
async fn error_keeps_queues_despite_explicit_continue() {
    keeps_queue_on_exit(StopReason::Error, AgentTurnDecision::Continue).await;
}

#[tokio::test]
async fn aborted_keeps_queues_despite_explicit_continue() {
    keeps_queue_on_exit(StopReason::Aborted, AgentTurnDecision::Continue).await;
}

#[tokio::test]
async fn action_end_keeps_queued_messages() {
    keeps_queue_on_exit(StopReason::Stop, AgentTurnDecision::End).await;
}

#[test]
fn previews_queue_without_draining() {
    let agent = new_agent(unused(), AgentInitialState::default());
    assert!(!agent.has_queued_messages());
    agent.steer(user("first"));
    agent.steer(user("second"));
    agent.follow_up(user("follow-up"));
    assert!(agent.has_queued_messages());
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "first");
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "first");
    agent.clear_steering_queue();
    assert_eq!(text(&json!(agent.peek_queued_messages()[0])), "follow-up");
    agent.clear_all_queues();
    assert!(!agent.has_queued_messages());
}

struct Observer(Arc<Mutex<Vec<Value>>>);

impl StreamHooks for Observer {
    fn on_provider_stream_event<'a>(
        &'a self,
        event: &'a Value,
        _model: &'a Model,
    ) -> futures::future::BoxFuture<'a, Result<(), StreamError>> {
        lock(&self.0).push(event.clone());
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn provider_stream_event_observer_is_forwarded() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let agent = new_agent(
        Arc::new(|model, _, options| {
            Box::pin(async move {
                options
                    .stream
                    .hooks
                    .unwrap()
                    .on_provider_stream_event(&json!({"request_cost":0.01}), &model)
                    .await?;
                Ok(finish_response(answer("done")))
            })
        }),
        AgentInitialState::default(),
    );
    agent.update_options(|options| {
        options.stream_options.stream.hooks = Some(Arc::new(Observer(seen.clone())))
    });
    agent.prompt("go").await.unwrap();
    assert_eq!(*lock(&seen), [json!({"request_cost":0.01})]);
}

#[tokio::test]
async fn forwards_session_id_and_updates() {
    let (stream, requests) = scripted(vec![answer("done"), answer("done")]);
    let agent = new_agent(stream, AgentInitialState::default());
    agent.update_options(|options| {
        options.stream_options.stream.session_id = Some("session-abc".into())
    });
    agent.prompt("first").await.unwrap();
    agent.update_options(|options| {
        options.stream_options.stream.session_id = Some("session-def".into())
    });
    agent.prompt("second").await.unwrap();
    let requests = lock(&requests);
    let ids: Vec<_> = requests
        .iter()
        .map(|request| request.options.stream.session_id.as_deref().unwrap())
        .collect();
    assert_eq!(ids, ["session-abc", "session-def"]);
}

#[tokio::test]
async fn merges_request_identity_over_product_defaults() {
    let (stream, requests) = scripted(vec![answer("done"); 4]);
    let agent = new_agent(stream, AgentInitialState::default());
    agent.prompt("first").await.unwrap();
    agent.update_options(|options| {
        let identity = &mut options.stream_options.stream.identity;
        identity.user_agent = Some(UserAgentMode::Named(UserAgentName::Short));
        identity.attribution = Some(ClientAttribution {
            name: "acme".into(),
            url: "https://acme.example".into(),
            categories: vec![],
        });
    });
    agent.prompt("second").await.unwrap();
    agent.update_options(|options| options.stream_options.stream.identity.attribution = None);
    agent.prompt("third").await.unwrap();
    agent.update_options(|options| options.disable_attribution = true);
    agent.prompt("fourth").await.unwrap();
    let requests = lock(&requests);
    let identity = |index: usize| &requests[index].options.stream.identity;
    let first = identity(0).attribution.as_ref().unwrap();
    let (name, url, categories) = DEFAULT_AGENT_IDENTITY;
    assert_eq!((&*first.name, &*first.url), (name, url));
    assert_eq!(first.categories.as_slice(), categories);
    assert!(identity(0).user_agent.is_none());
    let second = identity(1).attribution.as_ref().unwrap();
    assert_eq!(
        (&*second.name, &*second.url),
        ("acme", "https://acme.example")
    );
    assert!(matches!(
        identity(1).user_agent,
        Some(UserAgentMode::Named(UserAgentName::Short))
    ));
    assert_eq!(identity(2).attribution.as_ref().unwrap().name, name);
    assert!(matches!(
        identity(2).user_agent,
        Some(UserAgentMode::Named(UserAgentName::Short))
    ));
    assert!(identity(3).attribution.is_none());
}

#[tokio::test]
async fn isolates_transcript_and_queues_between_sessions() {
    let (first_stream, first_requests) = scripted(vec![answer("left reply")]);
    let (second_stream, second_requests) = scripted(vec![answer("right reply")]);
    let first = new_agent(
        first_stream,
        AgentInitialState {
            system_prompt: Some("left system".into()),
            ..Default::default()
        },
    );
    let second = new_agent(
        second_stream,
        AgentInitialState {
            system_prompt: Some("right system".into()),
            ..Default::default()
        },
    );
    first.steer(user("left steering"));
    second.steer(user("right steering"));
    let (left, right) = tokio::join!(first.prompt("left"), second.prompt("right"));
    left.unwrap();
    right.unwrap();
    assert_eq!(first.system_prompt(), "left system");
    assert_eq!(second.system_prompt(), "right system");
    assert_eq!(lock(&first_requests)[0].users(), ["left", "left steering"]);
    assert_eq!(
        lock(&second_requests)[0].users(),
        ["right", "right steering"]
    );
    assert_eq!(text(&json!(first.state().messages[3])), "left reply");
    assert_eq!(text(&json!(second.state().messages[3])), "right reply");
}
