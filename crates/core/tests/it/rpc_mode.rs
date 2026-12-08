use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, UNIX_EPOCH},
};

use parking_lot::Mutex;
use pixy_core::{
    core::{
        agent_session::AgentSession,
        agent_session_runtime::{ConversationChanged, ConversationKey},
        agent_session_services::AgentSessionRuntimeDiagnostic,
        extensions::{
            AskAnswer, AskQuestion, CommandOptions, DialogOptions, ExtensionContext, InputEvent,
            InputEventResult, InputSource, MessageContent, SendUserMessageOptions,
            SessionShutdownEvent, SessionStartEvent, StreamingBehavior, UiRequest,
        },
    },
    modes::{
        json_event::SessionEventSnapshot,
        print_mode::ShutdownSignal,
        rpc::{
            rpc_mode::{
                HostedRpc, HostedSnapshot, RpcRequest, run_hosted_rpc_mode,
                run_hosted_rpc_mode_with_question_sources,
            },
            rpc_types::{
                AgentMessage, RpcQuestionSources, RpcStatePatch, RpcUiQuestion, RpcUiResolution,
            },
        },
    },
};
use serde_json::{Map, Value, json};
use tokio::{
    sync::{Notify, mpsc},
    time::{self, Instant},
};
use uuid::Uuid;

use crate::{
    rpc_support::{ExitMarking, RpcRun, eventually, slow_reply},
    runtime_support::{FakeProcess, MemorySink, RuntimeSetup, create_runtime_fixture, text_step},
    session_support::{Factory, factory},
};

async fn fixture(
    setup: RuntimeSetup,
    steps: Vec<pixy_ai::providers::faux::FauxResponseStep>,
) -> crate::runtime_support::RuntimeFixture {
    let fixture = create_runtime_fixture(setup).await;
    fixture.faux.set_responses(steps);
    fixture
}

fn with_extensions(extension_factories: Vec<Factory>) -> RuntimeSetup {
    RuntimeSetup {
        extension_factories,
        ..Default::default()
    }
}

fn prompt_responses(run: &RpcRun, id: &str) -> Vec<Value> {
    run.records()
        .into_iter()
        .filter(|record| {
            record["id"] == id && record["type"] == "response" && record["command"] == "prompt"
        })
        .collect()
}

#[tokio::test]
async fn emits_one_failure_response_when_prompt_preflight_rejects() {
    let setup = RuntimeSetup {
        without_auth: true,
        ..Default::default()
    };
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    run.send(json!({"id": "b1", "type": "prompt", "message": "Hello"}))
        .await;

    eventually("the failure response", || {
        !prompt_responses(&run, "b1").is_empty()
    })
    .await;
    let responses = prompt_responses(&run, "b1");
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["success"], false);
    assert!(
        responses[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("No API key found for faux."),
        "{}",
        responses[0]
    );
    assert!(
        responses[0]["error"]
            .as_str()
            .unwrap()
            .contains("Use /login to log into a provider via OAuth or API key. See:")
    );
}

#[tokio::test]
async fn emits_one_started_response_when_prompt_preflight_succeeds() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![text_step("done")]).await);
    run.started().await;

    run.send(json!({"id": "b2", "type": "prompt", "message": "Hello"}))
        .await;

    eventually("the started response", || {
        !prompt_responses(&run, "b2").is_empty()
    })
    .await;
    assert_eq!(
        prompt_responses(&run, "b2"),
        [
            json!({"id": "b2", "type": "response", "command": "prompt", "success": true, "data": {"disposition": "started"}})
        ]
    );
}

#[tokio::test]
async fn reports_extension_commands_and_intercepted_input_as_handled_without_starting_a_run() {
    let setup = RuntimeSetup {
        without_auth: true,
        ..with_extensions(vec![factory(|api| {
            api.register_command(
                "handled",
                CommandOptions {
                    description: None,
                    get_argument_completions: None,
                    handler: Arc::new(|_| Box::pin(async { Ok(()) })),
                },
            )?;
            api.on_sync::<InputEvent>(|event, _ctx| {
                Ok((event.text == "handled input").then_some(InputEventResult::Handled))
            })?;
            Ok(())
        })])
    };
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    for (id, message) in [("command", "/handled"), ("input", "handled input")] {
        run.send(json!({"id": id, "type": "prompt", "message": message}))
            .await;
        eventually("the handled response", || {
            !prompt_responses(&run, id).is_empty()
        })
        .await;
        assert_eq!(
            prompt_responses(&run, id),
            [
                json!({"id": id, "type": "response", "command": "prompt", "success": true, "data": {"disposition": "handled"}})
            ]
        );
    }
    assert_eq!(run.count_type("agent_start"), 0);
}

#[tokio::test]
async fn emits_one_success_response_when_prompt_is_queued_during_streaming() {
    let mut run = RpcRun::start(
        fixture(
            RuntimeSetup::default(),
            vec![slow_reply("one", 100), text_step("two")],
        )
        .await,
    );
    run.started().await;
    run.send(json!({"id": "b3-start", "type": "prompt", "message": "Start"}))
        .await;
    eventually("the first prompt response", || {
        !prompt_responses(&run, "b3-start").is_empty()
    })
    .await;

    run.send(json!({"id": "b3", "type": "prompt", "message": "Queue this", "streamingBehavior": "followUp"}))
        .await;

    eventually("the queued response", || {
        !prompt_responses(&run, "b3").is_empty()
    })
    .await;
    assert_eq!(
        prompt_responses(&run, "b3"),
        [
            json!({"id": "b3", "type": "response", "command": "prompt", "success": true, "data": {"disposition": "queued"}})
        ]
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
}

async fn handled_even_when_an_extension_queues_another_message(kind: &'static str) {
    let deliver_as = if kind == "steer" {
        StreamingBehavior::Steer
    } else {
        StreamingBehavior::FollowUp
    };
    let setup = with_extensions(vec![factory(move |api| {
        let handle = api.clone();
        api.on_sync::<InputEvent>(move |event, _ctx| {
            if event.text == "A" && event.source == InputSource::Rpc {
                handle.send_user_message(
                    MessageContent::Text("B".into()),
                    SendUserMessageOptions {
                        deliver_as: Some(deliver_as),
                        expand_prompt_templates: None,
                    },
                )?;
                return Ok(Some(InputEventResult::Handled));
            }
            Ok(None)
        })?;
        Ok(())
    })]);
    let mut run = RpcRun::start(
        fixture(
            setup,
            vec![slow_reply("one", 500), text_step("two"), text_step("three")],
        )
        .await,
    );
    run.started().await;
    run.send(json!({"id": "start", "type": "prompt", "message": "Start"}))
        .await;
    eventually("the start response", || {
        !prompt_responses(&run, "start").is_empty()
    })
    .await;

    run.send(json!({"id": "A", "type": kind, "message": "A"}))
        .await;

    eventually("the handled response and queue update", || {
        let records = run.records();
        records.contains(&json!({"id": "A", "type": "response", "command": kind, "success": true, "data": {"disposition": "handled"}}))
            && records.contains(&json!({
                "type": "queue_update",
                "steering": if kind == "steer" { json!(["B"]) } else { json!([]) },
                "followUp": if kind == "follow_up" { json!(["B"]) } else { json!([]) },
            }))
    })
    .await;
    let answers = run
        .records()
        .into_iter()
        .filter(|record| record["type"] == "response" && record["id"] == "A")
        .count();
    assert_eq!(answers, 1);
}

#[tokio::test]
async fn reports_steer_as_handled_even_when_an_extension_queues_another_message() {
    handled_even_when_an_extension_queues_another_message("steer").await;
}

#[tokio::test]
async fn reports_follow_up_as_handled_even_when_an_extension_queues_another_message() {
    handled_even_when_an_extension_queues_another_message("follow_up").await;
}

async fn queued_after_input_transformation(kind: &'static str) {
    let setup = with_extensions(vec![factory(|api| {
        api.on_sync::<InputEvent>(|event, _ctx| {
            Ok((event.text == "A").then(|| InputEventResult::Transform {
                text: "B".into(),
                images: None,
            }))
        })?;
        Ok(())
    })]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    run.send(json!({"id": "A", "type": kind, "message": "A"}))
        .await;

    eventually("the queued response and queue update", || {
        let records = run.records();
        records.contains(&json!({"id": "A", "type": "response", "command": kind, "success": true, "data": {"disposition": "queued"}}))
            && records.contains(&json!({
                "type": "queue_update",
                "steering": if kind == "steer" { json!(["B"]) } else { json!([]) },
                "followUp": if kind == "follow_up" { json!(["B"]) } else { json!([]) },
            }))
    })
    .await;
}

#[tokio::test]
async fn reports_steer_as_queued_after_input_transformation() {
    queued_after_input_transformation("steer").await;
}

#[tokio::test]
async fn reports_follow_up_as_queued_after_input_transformation() {
    queued_after_input_transformation("follow_up").await;
}

#[tokio::test]
async fn returns_and_clears_queued_steering_and_follow_up_messages() {
    let mut run = RpcRun::start(
        fixture(
            RuntimeSetup::default(),
            vec![slow_reply("one", 500), text_step("two")],
        )
        .await,
    );
    run.started().await;
    run.send(json!({"id": "clear-start", "type": "prompt", "message": "Start"}))
        .await;
    eventually("the first prompt response", || {
        !prompt_responses(&run, "clear-start").is_empty()
    })
    .await;
    run.send(json!({"id": "clear-steering", "type": "prompt", "message": "Change direction", "streamingBehavior": "steer"}))
        .await;
    eventually("the steering response", || {
        !prompt_responses(&run, "clear-steering").is_empty()
    })
    .await;
    assert_eq!(
        prompt_responses(&run, "clear-steering")[0]["data"],
        json!({"disposition": "queued"})
    );
    run.send(json!({"id": "clear-follow-up", "type": "prompt", "message": "Summarize when finished", "streamingBehavior": "followUp"}))
        .await;
    eventually("the follow-up response", || {
        !prompt_responses(&run, "clear-follow-up").is_empty()
    })
    .await;

    run.send(json!({"id": "clear", "type": "clear_queue"}))
        .await;

    eventually("the clear response", || run.response("clear").is_some()).await;
    assert_eq!(
        run.response("clear").unwrap(),
        json!({
            "id": "clear",
            "type": "response",
            "command": "clear_queue",
            "success": true,
            "data": {"steering": ["Change direction"], "followUp": ["Summarize when finished"]},
        })
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(run.count_type("agent_start"), 1);
}

#[tokio::test]
async fn answers_unknown_commands_with_the_request_id() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;

    run.send(json!({
        "id": "test",
        "type": "foobar",
        "arguments": {"type": "new_session"},
    }))
    .await;

    eventually("the unknown command response", || {
        run.response("test").is_some()
    })
    .await;
    assert_eq!(
        run.response("test").unwrap(),
        json!({"id": "test", "type": "response", "command": "foobar", "success": false, "error": "Unknown command: foobar"})
    );
    assert_eq!(run.count_type("conversation_changed"), 0);
}

#[tokio::test]
async fn answers_unparseable_lines_without_stopping() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;

    run.send_line("not json").await;
    run.send_line("{\"id\": \"after\", \"type\": \"foobar\"}")
        .await;

    eventually("both responses", || {
        run.response("after").is_some() && run.count_type("response") == 2
    })
    .await;
    let parse = run
        .records()
        .into_iter()
        .find(|record| record["command"] == "parse")
        .unwrap();
    assert_eq!(
        parse,
        json!({"type": "response", "command": "parse", "success": false, "error": "Failed to parse command: Unexpected token 'o', \"not json\" is not valid JSON"})
    );
}

#[tokio::test]
async fn words_a_trailing_comma_in_an_object_like_v8() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;

    run.send_line("{\"a\":1,}").await;
    run.send_line("[1,]").await;

    eventually("both parse failures", || run.count_type("response") == 2).await;
    let errors: Vec<String> = run
        .records()
        .iter()
        .map(|record| record["error"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        errors,
        [
            "Failed to parse command: Expected double-quoted property name in JSON at position 7 (line 1 column 8)",
            "Failed to parse command: Unexpected token ']', \"[1,]\" is not valid JSON",
        ]
    );
}

fn shutdown_requesting_extension(
    shutdown: Arc<Mutex<Option<ExtensionContext>>>,
    slow_command: bool,
) -> Factory {
    factory(move |api| {
        let shutdown = shutdown.clone();
        api.on_sync::<SessionStartEvent>(move |_event, ctx| {
            *shutdown.lock() = Some(ctx.clone());
            Ok(None)
        })?;
        if slow_command {
            api.register_command(
                "slow",
                CommandOptions {
                    description: None,
                    get_argument_completions: None,
                    handler: Arc::new(|_| {
                        Box::pin(async {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            Ok(())
                        })
                    }),
                },
            )?;
        } else {
            api.register_command(
                "quit-now",
                CommandOptions {
                    description: None,
                    get_argument_completions: None,
                    handler: Arc::new(|(_, ctx)| {
                        Box::pin(async move {
                            ctx.session.shutdown()?;
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            Ok(())
                        })
                    }),
                },
            )?;
        }
        Ok(())
    })
}

#[tokio::test]
async fn shuts_down_an_idle_session_when_an_extension_requests_shutdown_asynchronously() {
    let shutdown = Arc::new(Mutex::new(None));
    let setup = with_extensions(vec![shutdown_requesting_extension(shutdown.clone(), true)]);
    let run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    eventually("the session start handler", || shutdown.lock().is_some()).await;
    assert!(run.process.exits().is_empty());
    shutdown.lock().as_ref().unwrap().shutdown().unwrap();

    eventually("the exit", || run.process.exits() == [0]).await;
    assert_eq!(run.task.await.unwrap(), 0);
}

fn exit_marking(
    fixture: crate::runtime_support::RuntimeFixture,
) -> (RpcRun, Arc<FakeProcess>, Arc<MemorySink>) {
    let sink = Arc::new(MemorySink::default());
    let fake = Arc::new(FakeProcess::default());
    let process = Arc::new(ExitMarking {
        fake: fake.clone(),
        sink: sink.clone(),
    });
    (
        RpcRun::start_with(fixture, sink.clone(), fake.clone(), process),
        fake,
        sink,
    )
}

fn response_and_exit_order(run: &RpcRun, id: &str) -> Vec<&'static str> {
    run.records()
        .iter()
        .filter_map(|record| {
            if record["id"] == id {
                Some("response")
            } else if record["type"] == "exit" {
                Some("exit")
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn writes_the_command_response_before_shutting_down_for_a_shutdown_requested_by_an_extension_command()
 {
    let setup = with_extensions(vec![shutdown_requesting_extension(
        Arc::new(Mutex::new(None)),
        false,
    )]);
    let (mut run, fake, _sink) = exit_marking(fixture(setup, vec![]).await);
    run.started().await;

    run.send(json!({"id": "q", "type": "prompt", "message": "/quit-now"}))
        .await;

    eventually("the exit", || fake.exits().len() == 1).await;
    assert_eq!(response_and_exit_order(&run, "q"), ["response", "exit"]);
}

#[tokio::test]
async fn waits_for_a_command_that_arrives_before_an_idle_shutdown_request_is_processed() {
    let shutdown = Arc::new(Mutex::new(None));
    let setup = with_extensions(vec![shutdown_requesting_extension(shutdown.clone(), true)]);
    let (mut run, fake, _sink) = exit_marking(fixture(setup, vec![]).await);
    run.started().await;
    eventually("the session start handler", || shutdown.lock().is_some()).await;

    shutdown.lock().as_ref().unwrap().shutdown().unwrap();
    run.send(json!({"id": "s", "type": "prompt", "message": "/slow"}))
        .await;

    eventually("the exit", || fake.exits().len() == 1).await;
    assert_eq!(response_and_exit_order(&run, "s"), ["response", "exit"]);
}

struct SlowDispose {
    started: Arc<AtomicUsize>,
    release: Arc<Notify>,
}

fn slow_dispose() -> (Factory, SlowDispose) {
    let started = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let (counter, gate) = (started.clone(), release.clone());
    let extension = factory(move |api| {
        let (counter, gate) = (counter.clone(), gate.clone());
        api.on::<SessionShutdownEvent>(move |_event, _ctx| {
            let (counter, gate) = (counter.clone(), gate.clone());
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                gate.notified().await;
                Ok(None)
            })
        })?;
        Ok(())
    });
    (extension, SlowDispose { started, release })
}

async fn started_with_slow_dispose() -> (RpcRun, SlowDispose) {
    let (extension, slow) = slow_dispose();
    let run = RpcRun::start(fixture(with_extensions(vec![extension]), vec![]).await);
    run.started().await;
    (run, slow)
}

#[tokio::test]
async fn lets_a_shutdown_started_by_stdin_eof_finish_when_one_sigterm_follows() {
    let (mut run, slow) = started_with_slow_dispose().await;

    run.close_input();
    eventually("the dispose", || slow.started.load(Ordering::SeqCst) == 1).await;
    assert_eq!(run.process.listener_count(ShutdownSignal::Sigterm), 1);
    run.process.emit(ShutdownSignal::Sigterm);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(run.process.exits().is_empty());

    slow.release.notify_one();
    eventually("the exit", || run.process.exits() == [0]).await;
    assert_eq!(run.process.exits().len(), 1);
}

#[tokio::test]
async fn lets_a_shutdown_started_by_sigterm_finish_when_stdin_eof_follows() {
    let (mut run, slow) = started_with_slow_dispose().await;

    run.process.emit(ShutdownSignal::Sigterm);
    eventually("the dispose", || slow.started.load(Ordering::SeqCst) == 1).await;
    run.close_input();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(run.process.exits().is_empty());

    slow.release.notify_one();
    eventually("the exit", || run.process.exits() == [143]).await;
    assert_eq!(run.process.exits().len(), 1);
    assert_eq!(slow.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn kills_tracked_shell_trees_after_dispose_on_stdin_eof() {
    let (mut run, slow) = started_with_slow_dispose().await;

    run.close_input();
    eventually("the dispose", || slow.started.load(Ordering::SeqCst) == 1).await;
    assert_eq!(run.process.kills(), 0);

    slow.release.notify_one();
    eventually("the exit", || run.process.exits() == [0]).await;
    assert_eq!(run.process.kills(), 1);
}

#[tokio::test]
async fn exits_at_once_on_a_repeated_signal_during_shutdown() {
    let (mut run, slow) = started_with_slow_dispose().await;

    run.close_input();
    eventually("the dispose", || slow.started.load(Ordering::SeqCst) == 1).await;
    run.process.emit(ShutdownSignal::Sigterm);
    run.process.emit(ShutdownSignal::Sigterm);

    assert_eq!(run.process.exits(), [143]);
}

#[tokio::test]
async fn sighup_exits_with_129_after_the_dispose() {
    let (run, slow) = started_with_slow_dispose().await;

    run.process.emit(ShutdownSignal::Sighup);
    eventually("the dispose", || slow.started.load(Ordering::SeqCst) == 1).await;
    slow.release.notify_one();

    eventually("the exit", || run.process.exits() == [129]).await;
    assert_eq!(run.task.await.unwrap(), 129);
}

#[tokio::test]
async fn one_process_runs_two_independent_rpc_sessions() {
    let mut first = RpcRun::start(fixture(RuntimeSetup::default(), vec![text_step("one")]).await);
    let mut second = RpcRun::start(fixture(RuntimeSetup::default(), vec![text_step("two")]).await);
    first.started().await;
    second.started().await;

    first
        .send(json!({"id": "a", "type": "prompt", "message": "hi"}))
        .await;
    eventually("the first run to settle", || {
        first.count_type("agent_settled") == 1
    })
    .await;
    let first_state = first.data(json!({"type": "get_state"})).await;
    let second_state = second.data(json!({"type": "get_state"})).await;

    assert_eq!(first_state["messageCount"], 3);
    assert_eq!(second_state["messageCount"], 0);
    assert_ne!(first_state["sessionId"], second_state["sessionId"]);
    assert_eq!(second.count_type("agent_start"), 0);
}

fn start_marker_extension(starts: Arc<Mutex<Vec<String>>>) -> Factory {
    factory(move |api| {
        let (starts, appender) = (starts.clone(), api.clone());
        api.on_sync::<SessionStartEvent>(move |event, _ctx| {
            let reason = match event.reason {
                pixy_core::core::extensions::SessionStartReason::Startup => "startup",
                pixy_core::core::extensions::SessionStartReason::Reload => "reload",
                pixy_core::core::extensions::SessionStartReason::New => "new",
                pixy_core::core::extensions::SessionStartReason::Resume => "resume",
                pixy_core::core::extensions::SessionStartReason::Fork => "fork",
            };
            let marker = format!("{reason}:{}", starts.lock().len());
            starts.lock().push(marker.clone());
            appender.append_entry("start-marker", Some(json!(marker)))?;
            Ok(None)
        })?;
        Ok(())
    })
}

fn streamed_start_entries(run: &RpcRun) -> Vec<String> {
    run.records()
        .iter()
        .filter(|record| record["type"] == "entry_appended")
        .map(|record| &record["entry"])
        .filter(|entry| entry["type"] == "custom" && entry["customType"] == "start-marker")
        .map(|entry| entry["data"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn start_marked() -> (RpcRun, Arc<Mutex<Vec<String>>>) {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let setup = with_extensions(vec![start_marker_extension(starts.clone())]);
    let run = RpcRun::start(fixture(setup, vec![text_step("reply")]).await);
    run.started().await;
    (run, starts)
}

async fn prompt_once(run: &mut RpcRun) -> String {
    run.data(json!({"type": "prompt", "message": "hello"}))
        .await;
    eventually("the agent to settle", || {
        run.count_type("agent_settled") == 1
    })
    .await;
    let entries = run.data(json!({"type": "get_entries"})).await;
    entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn expect_one_start(
    run: &mut RpcRun,
    starts: &Arc<Mutex<Vec<String>>>,
    command: Value,
    reason: &str,
) {
    let before = starts.lock().len();
    let data = run.data(command).await;
    assert_eq!(data["cancelled"], false);
    let marker = format!("{reason}:{before}");
    assert_eq!(starts.lock()[before..], *std::slice::from_ref(&marker));
    let streamed: Vec<String> = streamed_start_entries(run)
        .into_iter()
        .filter(|entry| *entry == marker)
        .collect();
    assert_eq!(streamed, [marker]);
}

#[tokio::test]
async fn streams_entries_appended_by_the_startup_session_start() {
    let (run, starts) = start_marked().await;

    assert_eq!(*starts.lock(), ["startup:0"]);
    assert_eq!(streamed_start_entries(&run), ["startup:0"]);
}

#[tokio::test]
async fn new_session_emits_session_start_once() {
    let (mut run, starts) = start_marked().await;

    expect_one_start(&mut run, &starts, json!({"type": "new_session"}), "new").await;
}

#[tokio::test]
async fn switch_session_emits_session_start_once() {
    let (mut run, starts) = start_marked().await;
    prompt_once(&mut run).await;
    let session_path = run.data(json!({"type": "get_state"})).await["sessionFile"].clone();
    run.data(json!({"type": "new_session"})).await;

    expect_one_start(
        &mut run,
        &starts,
        json!({"type": "switch_session", "sessionPath": session_path}),
        "resume",
    )
    .await;
}

#[tokio::test]
async fn fork_emits_session_start_once() {
    let (mut run, starts) = start_marked().await;
    let entry_id = prompt_once(&mut run).await;

    expect_one_start(
        &mut run,
        &starts,
        json!({"type": "fork", "entryId": entry_id}),
        "fork",
    )
    .await;
}

#[tokio::test]
async fn clone_emits_session_start_once() {
    let (mut run, starts) = start_marked().await;
    prompt_once(&mut run).await;

    expect_one_start(&mut run, &starts, json!({"type": "clone"}), "fork").await;
}

#[tokio::test]
async fn fork_returns_the_selected_text_and_get_fork_messages_lists_user_messages() {
    let (mut run, _starts) = start_marked().await;
    let entry_id = prompt_once(&mut run).await;

    let messages = run.data(json!({"type": "get_fork_messages"})).await;
    let forked = run.data(json!({"type": "fork", "entryId": entry_id})).await;

    assert_eq!(
        messages["messages"],
        json!([{"entryId": entry_id, "text": "hello"}])
    );
    assert_eq!(forked, json!({"text": "hello", "cancelled": false}));
}

#[tokio::test]
async fn clone_fails_before_the_session_has_a_message() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;

    let response = run.request(json!({"type": "clone"})).await;

    assert_eq!(response["success"], false);
    assert_eq!(
        response["error"],
        "This session has not been saved yet. Send a message before cloning or forking it."
    );
}

fn bash_handler_extension(kind: &'static str) -> Factory {
    factory(move |api| {
        api.on::<pixy_core::core::extensions::UserBashEvent>(move |_event, _ctx| {
            Box::pin(async move {
                match kind {
                    "throws" => Err("Routing failed".to_owned()),
                    "empty" => pixy_core::core::extensions::UserBashEventResult::from_value(
                        &json!({}),
                        None,
                    )
                    .map(Some),
                    _ => Ok(None),
                }
            })
        })?;
        Ok(())
    })
}

async fn user_bash_request(kind: &'static str) -> (Value, Vec<Value>, bool) {
    let setup = with_extensions(vec![bash_handler_extension(kind)]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;
    let marker = run.fixture.cwd.join("ran-local");

    let response = run
        .request(json!({"type": "bash", "command": "echo local output; echo x > ran-local"}))
        .await;

    (response, run.records(), marker.exists())
}

#[tokio::test]
async fn fails_the_bash_request_without_executing_it_when_a_user_bash_handler_throws() {
    let (response, records, ran) = user_bash_request("throws").await;

    assert_eq!(response["success"], false);
    assert!(
        response["error"]
            .as_str()
            .unwrap()
            .contains("Routing failed")
    );
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "extension_error"
                && record["event"] == "user_bash"
                && record["error"].as_str().unwrap().contains("Routing failed"))
    );
    assert!(!ran);
}

#[tokio::test]
async fn fails_the_bash_request_without_executing_it_when_a_user_bash_handler_returns_an_empty_result()
 {
    let (response, records, ran) = user_bash_request("empty").await;

    assert_eq!(response["success"], false);
    assert!(
        response["error"]
            .as_str()
            .unwrap()
            .contains("Invalid user_bash handler result")
    );
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "extension_error")
    );
    assert!(!ran);
}

#[tokio::test]
async fn executes_bash_normally_when_a_user_bash_handler_returns_nothing() {
    let (response, _records, ran) = user_bash_request("none").await;

    assert_eq!(response["success"], true);
    assert_eq!(response["data"]["output"], "local output\n");
    assert_eq!(response["data"]["exitCode"], 0);
    assert!(ran);
}

#[tokio::test]
async fn lists_commands_from_extensions_prompt_templates_and_skills() {
    let setup = with_extensions(vec![factory(|api| {
        api.register_command(
            "hello",
            CommandOptions {
                description: Some("Say hello".into()),
                get_argument_completions: None,
                handler: Arc::new(|_| Box::pin(async { Ok(()) })),
            },
        )
    })]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    let data = run.data(json!({"type": "get_commands"})).await;

    let commands = data["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["name"], "hello");
    assert_eq!(commands[0]["description"], "Say hello");
    assert_eq!(commands[0]["source"], "extension");
    assert_eq!(
        commands[0]["sourceInfo"]["source"],
        "<inline>".trim_matches(['<', '>'])
    );
}

#[tokio::test]
async fn sets_and_cycles_models_and_reports_unknown_ones() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;
    let models = run.data(json!({"type": "get_available_models"})).await["models"].clone();
    assert!(models.as_array().unwrap().len() >= 2);

    let set = run
        .data(json!({"type": "set_model", "provider": "faux", "modelId": "faux-2"}))
        .await;
    let state = run.data(json!({"type": "get_state"})).await;
    let cycled = run.data(json!({"type": "cycle_model"})).await;
    let missing = run
        .request(json!({"type": "set_model", "provider": "faux", "modelId": "nope"}))
        .await;

    assert_eq!(set["id"], "faux-2");
    assert_eq!(state["model"]["id"], "faux-2");
    assert_eq!(cycled["model"]["id"], "faux-1");
    assert_eq!(cycled["isScoped"], false);
    assert_eq!(missing["error"], "Model not found: faux/nope");
}

#[tokio::test]
async fn aborts_a_running_prompt_and_reports_the_abort() {
    let mut run =
        RpcRun::start(fixture(RuntimeSetup::default(), vec![slow_reply("late", 2000)]).await);
    run.started().await;
    run.data(json!({"type": "prompt", "message": "go"})).await;
    eventually("the run to start", || run.count_type("agent_start") == 1).await;

    run.data(json!({"type": "abort"})).await;

    eventually("the settled event", || run.count_type("agent_settled") == 1).await;
    let settled = run
        .records()
        .into_iter()
        .find(|record| record["type"] == "agent_settled")
        .unwrap();
    assert_eq!(settled["aborted"], true);
}

#[tokio::test]
async fn emits_extension_ui_requests_and_resolves_them_from_responses() {
    use pixy_core::core::extensions::{DialogOptions, UiRequest, UiResponse};
    let ui_result = Arc::new(Mutex::new(Vec::new()));
    let sink = ui_result.clone();
    let setup = with_extensions(vec![factory(move |api| {
        let sink = sink.clone();
        api.register_command(
            "ask",
            CommandOptions {
                description: None,
                get_argument_completions: None,
                handler: Arc::new(move |(_args, ctx)| {
                    let sink = sink.clone();
                    Box::pin(async move {
                        let ui = ctx.session.ui()?;
                        let picked = ui
                            .prompt(UiRequest::Select {
                                title: "Pick".into(),
                                options: vec!["a".into(), "b".into()],
                                dialog: DialogOptions::default(),
                            })
                            .await?;
                        let confirmed = ui
                            .prompt(UiRequest::Confirm {
                                title: "Sure?".into(),
                                message: "really".into(),
                                dialog: DialogOptions {
                                    timeout: Some(Duration::from_millis(50)),
                                    signal: None,
                                },
                            })
                            .await?;
                        sink.lock().push(match picked {
                            UiResponse::Text(text) => format!("picked {text}"),
                            _ => "no pick".to_owned(),
                        });
                        sink.lock().push(match confirmed {
                            UiResponse::Confirmed(flag) => format!("confirmed {flag}"),
                            _ => "?".to_owned(),
                        });
                        Ok(())
                    })
                }),
            },
        )
    })]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    run.send(json!({"id": "ask", "type": "prompt", "message": "/ask"}))
        .await;
    eventually("the select request", || {
        run.records()
            .iter()
            .any(|record| record["method"] == "select")
    })
    .await;
    let request = run
        .records()
        .into_iter()
        .find(|record| record["method"] == "select")
        .unwrap();
    assert_eq!(request["type"], "extension_ui_request");
    assert_eq!(request["title"], "Pick");
    assert_eq!(request["options"], json!(["a", "b"]));
    assert!(request.get("requestedAt").is_none());
    run.send(json!({"type": "extension_ui_response", "id": request["id"], "value": "b"}))
        .await;

    eventually("the dialogs to finish", || ui_result.lock().len() == 2).await;
    assert_eq!(*ui_result.lock(), ["picked b", "confirmed false"]);
    let confirm = run
        .records()
        .into_iter()
        .find(|record| record["method"] == "confirm")
        .unwrap();
    assert_eq!(confirm["timeout"], 50);
    assert!(confirm.get("requestedAt").is_none());
}

enum QuestionEvent {
    Open(Arc<RpcUiQuestion>),
    Resolved(Value),
    Response(Value),
}

async fn next_question_event(events: &mut mpsc::UnboundedReceiver<QuestionEvent>) -> QuestionEvent {
    time::timeout(Duration::from_secs(10), events.recv())
        .await
        .expect("timed out waiting for a hosted question event")
        .expect("hosted question events ended")
}

struct QuestionHost {
    events: mpsc::UnboundedSender<QuestionEvent>,
    session_events: Option<mpsc::UnboundedSender<bool>>,
    pending: Mutex<Option<Arc<RpcUiQuestion>>>,
}

impl QuestionHost {
    fn new(events: mpsc::UnboundedSender<QuestionEvent>) -> Self {
        Self {
            events,
            session_events: None,
            pending: Mutex::default(),
        }
    }
}

impl HostedRpc for QuestionHost {
    fn conversation_changed(&self, _: &ConversationChanged, _: &AgentSession) {}

    fn snapshot(&self) -> HostedSnapshot {
        let question = self
            .pending
            .lock()
            .clone()
            .expect("expected a pending question");
        HostedSnapshot {
            key: question.key.clone(),
            snapshot_seq: 0,
            messages: vec![],
            state: Map::new(),
            is_streaming: false,
            assistant: None,
            tools: vec![],
            queue: None,
            pending_ui_requests: vec![question],
        }
    }

    fn state_changed(&self, _: &ConversationKey, _: RpcStatePatch) {}

    fn ui_request(&self, question: Arc<RpcUiQuestion>) {
        *self.pending.lock() = Some(question.clone());
        let _ = self.events.send(QuestionEvent::Open(question));
    }

    fn ui_resolved(&self, question: &RpcUiQuestion, reason: RpcUiResolution) {
        self.pending.lock().take();
        let _ = self.events.send(QuestionEvent::Resolved(json!({
            "requestId": question.request_id, "reason": reason,
        })));
    }

    fn response(&self, _: &str, response: Value) {
        let _ = self.events.send(QuestionEvent::Response(response));
    }

    fn event(&self, event: Map<String, Value>) {
        if event["type"] == "agent_end"
            && let Some(output) = &self.session_events
        {
            let _ = output.send(false);
        }
    }
    fn diagnostic(&self, _: &str) {}
    fn runtime_diagnostic(&self, _: &AgentSessionRuntimeDiagnostic) {}
    fn session_event(
        &self,
        _: &ConversationKey,
        event: SessionEventSnapshot<'_>,
        _: Value,
        _: &dyn Fn() -> Option<Vec<AgentMessage>>,
    ) {
        if matches!(
            event,
            SessionEventSnapshot::Event(
                pixy_core::core::agent_session::AgentSessionEvent::AgentEnd { .. }
            )
        ) && let Some(output) = &self.session_events
        {
            let _ = output.send(true);
        }
    }
    fn bash_history(&self, _: &ConversationKey, _: &AgentSession) {}
}

#[tokio::test]
async fn hosted_rpc_sends_agent_end_through_the_typed_session_event_path() {
    let fixture = fixture(RuntimeSetup::default(), vec![text_step("done")]).await;
    fixture.runtime.set_require_expected_conversation(true);
    let command = json!({
        "type": "prompt", "message": "hello", "expected": fixture.runtime.conversation_key(),
    });
    let (input, receiver) = mpsc::unbounded_channel();
    let (output, _responses) = mpsc::unbounded_channel();
    let (session_events, mut events) = mpsc::unbounded_channel();
    let mut host = QuestionHost::new(output);
    host.session_events = Some(session_events);
    let task = tokio::spawn(async move {
        run_hosted_rpc_mode(
            &fixture.runtime,
            Arc::new(FakeProcess::default()),
            receiver,
            Arc::new(host),
        )
        .await
    });
    input
        .send(RpcRequest::decode(command.as_object().unwrap().clone()).unwrap())
        .unwrap();
    let typed = time::timeout(Duration::from_secs(10), events.recv())
        .await
        .unwrap();
    drop(input);
    assert_eq!(task.await.unwrap(), 0);
    assert_eq!(typed, Some(true));
}

#[tokio::test]
async fn hosted_ask_publishes_questions_and_validates_answers() {
    let wire_questions = json!([
        {"question": "Which color?", "options": [
            {"label": "Blue", "description": "Cool", "recommended": true},
            {"label": "Red"}
        ]},
        {"question": "Which shapes?", "options": [{"label": "Circle"}], "multiple": true},
        {"question": "Anything else?"}
    ]);
    let questions: Vec<AskQuestion> = serde_json::from_value(wire_questions.clone()).unwrap();
    let (results, mut answers) = mpsc::unbounded_channel();
    let setup = with_extensions(vec![factory(move |api| {
        let questions = questions.clone();
        let results = results.clone();
        api.on::<SessionStartEvent>(move |_, ctx| {
            let questions = questions.clone();
            let results = results.clone();
            Box::pin(async move {
                let ui = ctx.ui()?;
                for _ in 0..2 {
                    results
                        .send(ui.ask(questions.clone(), None).await?)
                        .unwrap();
                }
                Ok(None)
            })
        })?;
        Ok(())
    })]);
    let fixture = fixture(setup, vec![]).await;
    fixture.runtime.set_require_expected_conversation(true);
    let (input, receiver) = mpsc::unbounded_channel();
    let (output, mut events) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        run_hosted_rpc_mode(
            &fixture.runtime,
            Arc::new(FakeProcess::default()),
            receiver,
            Arc::new(QuestionHost::new(output)),
        )
        .await
    });
    let send = |wire: Value| {
        let mut request = RpcRequest::decode(wire.as_object().unwrap().clone()).unwrap();
        request.set_host_id("test".into());
        input.send(request).unwrap();
    };
    let respond = |question: &RpcUiQuestion, answer: Value| {
        send(json!({
            "type": "extension_ui_response", "expected": question.key,
            "requestId": question.request_id, "answer": answer,
        }));
    };
    let QuestionEvent::Open(first) = next_question_event(&mut events).await else {
        panic!("expected ask request");
    };
    assert_eq!(
        Value::Object(first.request_wire()),
        json!({
            "type": "extension_ui_request", "id": first.request_id, "method": "ask",
            "questions": wire_questions,
        })
    );
    let requested_at = first
        .requested_at
        .expect("expected hosted request timestamp");
    send(json!({"type": "get_messages"}));
    let QuestionEvent::Response(snapshot) = next_question_event(&mut events).await else {
        panic!("expected snapshot");
    };
    assert_eq!(
        snapshot["data"]["pendingUiRequests"],
        json!([{
            "key": first.key, "requestId": first.request_id, "method": "ask",
            "requestedAt": requested_at, "payload": {"questions": wire_questions},
        }])
    );

    for invalid in [
        json!({"answers": [{"picked": [0]}]}),
        json!({"answers": [{"picked": [2]}, {"picked": []}, {"picked": []}]}),
        json!({"answers": [[[0]], {"picked": []}, {"picked": []}]}),
        json!({"answers": [{"picked": [0]}, {"picked": []}, {"picked": [], "text": null}]}),
        json!({"cancelled": true, "answers": []}),
    ] {
        respond(&first, invalid);
        let QuestionEvent::Response(response) = next_question_event(&mut events).await else {
            panic!("expected rejection with the question still pending");
        };
        assert_eq!(response["success"], false);
        assert_eq!(
            response["error"],
            "Invalid answer for the extension UI request"
        );
    }
    let valid =
        json!({"answers": [{"picked": [1]}, {"picked": [0]}, {"picked": [], "text": "No"}]});
    respond(&first, valid.clone());
    let QuestionEvent::Resolved(resolved) = next_question_event(&mut events).await else {
        panic!("expected resolution");
    };
    assert_eq!(
        resolved,
        json!({"requestId": first.request_id, "reason": "answered"})
    );
    let QuestionEvent::Response(response) = next_question_event(&mut events).await else {
        panic!("expected success response");
    };
    assert_eq!(response["success"], true);
    assert_eq!(
        serde_json::to_value(
            time::timeout(Duration::from_secs(10), answers.recv())
                .await
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        valid["answers"]
    );
    let QuestionEvent::Open(second) = next_question_event(&mut events).await else {
        panic!("expected second ask request");
    };
    respond(&first, valid);
    let QuestionEvent::Response(late) = next_question_event(&mut events).await else {
        panic!("expected rejection of late answer");
    };
    assert_eq!(late["code"], "already_resolved");
    respond(&second, json!({"cancelled": true}));
    let QuestionEvent::Resolved(cancelled) = next_question_event(&mut events).await else {
        panic!("expected cancellation");
    };
    assert_eq!(
        cancelled,
        json!({"requestId": second.request_id, "reason": "cancelled"})
    );
    let QuestionEvent::Response(response) = next_question_event(&mut events).await else {
        panic!("expected success response");
    };
    assert_eq!(response["success"], true);
    assert_eq!(
        time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap(),
        Some(None)
    );
    drop(input);
    assert_eq!(task.await.unwrap(), 0);
}

#[tokio::test]
async fn stdio_ask_uses_select_and_input_on_the_existing_wire() {
    let (results, mut answers) = mpsc::unbounded_channel();
    let setup = with_extensions(vec![factory(move |api| {
        let results = results.clone();
        api.register_command(
            "ask-test",
            CommandOptions {
                description: None,
                get_argument_completions: None,
                handler: Arc::new(move |(_args, ctx)| {
                    let results = results.clone();
                    Box::pin(async move {
                        let questions = serde_json::from_value(json!([
                            {"question": "Which color?", "options": [{"label": "Blue"}]}
                        ]))
                        .unwrap();
                        results
                            .send(ctx.session.ui()?.ask(questions, None).await?)
                            .unwrap();
                        Ok(())
                    })
                }),
            },
        )
    })]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;
    run.send(json!({"type": "prompt", "message": "/ask-test"}))
        .await;
    let requests = |run: &RpcRun| {
        run.records()
            .into_iter()
            .filter(|record| record["type"] == "extension_ui_request")
            .collect::<Vec<_>>()
    };
    let mut expected = vec![];
    for (method, value) in [("select", "2. Type an answer"), ("input", "Green")] {
        eventually(method, || requests(&run).len() > expected.len()).await;
        let request = requests(&run).pop().unwrap();
        let mut wire = json!({
            "type": "extension_ui_request", "id": request["id"], "method": method,
            "title": "Which color?",
        });
        if method == "select" {
            wire["options"] = json!(["1. Blue", "2. Type an answer"]);
        }
        expected.push(wire);
        run.send(json!({"type": "extension_ui_response", "id": request["id"], "value": value}))
            .await;
    }
    assert_eq!(
        time::timeout(Duration::from_secs(10), answers.recv())
            .await
            .unwrap(),
        Some(Some(vec![AskAnswer {
            picked: vec![],
            text: Some("Green".into())
        }]))
    );
    assert_eq!(requests(&run), expected);
}

#[tokio::test]
async fn hosted_questions_stay_open_while_the_injected_clock_is_frozen() {
    let timeout = Duration::from_millis(100);
    let setup = with_extensions(vec![factory(move |api| {
        api.on::<SessionStartEvent>(move |_, ctx| {
            Box::pin(async move {
                ctx.ui()?
                    .prompt(UiRequest::Input {
                        title: "Frozen question".into(),
                        placeholder: None,
                        dialog: DialogOptions {
                            timeout: Some(timeout),
                            signal: None,
                        },
                    })
                    .await?;
                Ok(None)
            })
        })?;
        Ok(())
    })]);
    let fixture = fixture(setup, vec![]).await;
    fixture.runtime.set_require_expected_conversation(true);
    time::pause();
    let frozen = Instant::now();
    let sources = RpcQuestionSources::new(
        || Uuid::from_u128(1),
        move || frozen,
        |_| Box::pin(std::future::pending()),
        || UNIX_EPOCH,
    );
    let (input, receiver) = mpsc::unbounded_channel();
    let (output, mut events) = mpsc::unbounded_channel();
    let runtime = fixture.runtime.clone();
    let task = tokio::spawn(async move {
        run_hosted_rpc_mode_with_question_sources(
            &runtime,
            Arc::new(FakeProcess::default()),
            receiver,
            Arc::new(QuestionHost::new(output)),
            sources,
        )
        .await
    });
    let QuestionEvent::Open(question) = next_question_event(&mut events).await else {
        panic!("expected a question");
    };
    tokio::select! {
        _ = events.recv() => panic!("question resolved while its clock was frozen"),
        () = time::sleep(timeout * 2) => {}
    }

    let wire = json!({
        "type": "extension_ui_response", "expected": question.key,
        "requestId": question.request_id, "answer": {"value": "answer"},
    });
    let mut request = RpcRequest::decode(wire.as_object().unwrap().clone()).unwrap();
    request.set_host_id("answer".into());
    input.send(request).unwrap();
    let QuestionEvent::Resolved(resolved) = next_question_event(&mut events).await else {
        panic!("expected question resolution");
    };
    assert_eq!(resolved["reason"], "answered");
    let QuestionEvent::Response(response) = next_question_event(&mut events).await else {
        panic!("expected acceptance response");
    };
    assert_eq!(response["success"], true, "{response}");
    drop(input);
    assert_eq!(task.await.unwrap(), 0);
}

#[tokio::test]
async fn hosted_questions_use_injected_ids_and_clocks_and_expiry_wins_at_the_deadline() {
    let timeout = Duration::from_millis(100);
    let setup = with_extensions(vec![factory(move |api| {
        api.on::<SessionStartEvent>(move |_, ctx| {
            Box::pin(async move {
                let ui = ctx.ui()?;
                for (title, timeout) in [
                    ("timer", timeout),
                    ("tie", timeout),
                    ("zero", Duration::ZERO),
                ] {
                    ui.prompt(UiRequest::Input {
                        title: title.into(),
                        placeholder: None,
                        dialog: DialogOptions {
                            timeout: Some(timeout),
                            signal: None,
                        },
                    })
                    .await?;
                }
                Ok(None)
            })
        })?;
        Ok(())
    })]);
    let fixture = fixture(setup, vec![]).await;
    fixture.runtime.set_require_expected_conversation(true);
    time::pause();
    let start = Instant::now();
    let registration_time = start - Duration::from_millis(40);
    let injected_now = Arc::new(Mutex::new(registration_time));
    let clock_changed = Arc::new(Notify::new());
    let wall_reads = Arc::new(AtomicUsize::new(0));
    let ids = Mutex::new(
        [
            "00000000-0000-4000-8000-000000000001",
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-4000-8000-000000000003",
        ]
        .into_iter(),
    );
    let sources = RpcQuestionSources::new(
        move || Uuid::parse_str(ids.lock().next().unwrap()).unwrap(),
        {
            let now = injected_now.clone();
            move || *now.lock()
        },
        {
            let now = injected_now.clone();
            let clock_changed = clock_changed.clone();
            move |deadline| {
                let now = now.clone();
                let clock_changed = clock_changed.clone();
                Box::pin(async move {
                    loop {
                        let changed = clock_changed.notified();
                        if *now.lock() >= deadline {
                            return;
                        }
                        changed.await;
                    }
                })
            }
        },
        {
            let reads = wall_reads.clone();
            move || {
                reads.fetch_add(1, Ordering::SeqCst);
                UNIX_EPOCH + Duration::from_micros(1_700_000_000_123_456)
            }
        },
    );
    let (input, receiver) = mpsc::unbounded_channel();
    let (output, mut events) = mpsc::unbounded_channel();
    let runtime = fixture.runtime.clone();
    let task = tokio::spawn(async move {
        run_hosted_rpc_mode_with_question_sources(
            &runtime,
            Arc::new(FakeProcess::default()),
            receiver,
            Arc::new(QuestionHost::new(output)),
            sources,
        )
        .await
    });

    let Some(QuestionEvent::Open(first)) = events.recv().await else {
        panic!("expected first question")
    };
    let first = first.snapshot_wire();
    assert_eq!(first["requestId"], "00000000-0000-4000-8000-000000000001");
    assert_eq!(first["requestedAt"], 1_700_000_000_123u64);
    assert_eq!(wall_reads.load(Ordering::SeqCst), 1);
    assert_eq!(first["expiresAt"], 1_700_000_000_223u64);
    assert!(first["payload"].get("expiresAt").is_none());
    time::advance(Duration::from_millis(59)).await;
    assert!(events.try_recv().is_err());
    let later = start + Duration::from_secs(10);
    *injected_now.lock() = later;
    clock_changed.notify_one();
    let Some(QuestionEvent::Resolved(expired)) =
        time::timeout_at(start + Duration::from_millis(62), events.recv())
            .await
            .unwrap()
    else {
        panic!("expected timer expiry")
    };
    assert_eq!(
        expired,
        json!({"requestId": first["requestId"], "reason": "expired"})
    );

    let Some(QuestionEvent::Open(tied)) = events.recv().await else {
        panic!("expected tie question")
    };
    let tied = tied.snapshot_wire();
    assert_eq!(tied["requestId"], "00000000-0000-4000-8000-000000000002");
    assert_eq!(tied["expiresAt"], 1_700_000_000_223u64);
    assert!(Instant::now() < later + timeout);
    *injected_now.lock() = later + timeout;
    let send_answer = |question: &Value| {
        let wire = json!({
            "type": "extension_ui_response", "expected": question["key"],
            "requestId": question["requestId"], "answer": {"value": "answer"},
        });
        let mut request = RpcRequest::decode(wire.as_object().unwrap().clone()).unwrap();
        request.set_host_id("answer".into());
        input.send(request).unwrap();
    };
    send_answer(&tied);
    let Some(QuestionEvent::Resolved(expired)) = events.recv().await else {
        panic!("expected tie to expire")
    };
    assert_eq!(
        expired,
        json!({"requestId": tied["requestId"], "reason": "expired"})
    );
    let Some(QuestionEvent::Response(response)) = events.recv().await else {
        panic!("expected late answer response")
    };
    assert_eq!(response["success"], false);
    assert_eq!(response["code"], "already_resolved");

    let Some(QuestionEvent::Open(zero)) = events.recv().await else {
        panic!("expected zero-timeout question")
    };
    let zero = zero.snapshot_wire();
    assert_eq!(zero["requestId"], "00000000-0000-4000-8000-000000000003");
    assert_eq!(zero["requestedAt"], 1_700_000_000_123u64);
    assert_eq!(wall_reads.load(Ordering::SeqCst), 3);
    assert!(zero.get("expiresAt").is_none());
    send_answer(&zero);
    let Some(QuestionEvent::Resolved(answered)) = events.recv().await else {
        panic!("expected zero-timeout answer")
    };
    assert_eq!(
        answered,
        json!({"requestId": zero["requestId"], "reason": "answered"})
    );
    let Some(QuestionEvent::Response(response)) = events.recv().await else {
        panic!("expected answer response")
    };
    assert_eq!(response["success"], true);
    drop(input);
    assert_eq!(task.await.unwrap(), 0);
}

#[tokio::test]
async fn answers_invalid_thinking_levels_and_queue_modes_with_success_and_keeps_the_state() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;
    let before = run.data(json!({"type": "get_state"})).await;

    let level = run
        .request(json!({"type": "set_thinking_level", "level": "bogus"}))
        .await;
    let steering = run
        .request(json!({"type": "set_steering_mode", "mode": "bogus"}))
        .await;
    let follow_up = run
        .request(json!({"type": "set_follow_up_mode", "mode": "bogus"}))
        .await;

    assert_eq!(
        level,
        json!({"id": "req-2", "type": "response", "command": "set_thinking_level", "success": true})
    );
    assert_eq!(steering["success"], true);
    assert_eq!(follow_up["success"], true);
    assert!(steering.get("data").is_none() && follow_up.get("data").is_none());
    let after = run.data(json!({"type": "get_state"})).await;
    for key in ["thinkingLevel", "steeringMode", "followUpMode"] {
        assert_eq!(after[key], before[key], "{key}");
    }
}

#[tokio::test]
async fn leaves_out_notify_type_and_widget_placement_when_the_extension_gave_none() {
    use pixy_core::core::extensions::{UiUpdate, WidgetContent};
    let setup = with_extensions(vec![factory(|api| {
        api.register_command(
            "show",
            CommandOptions {
                description: None,
                get_argument_completions: None,
                handler: Arc::new(|(_args, ctx)| {
                    Box::pin(async move {
                        let ui = ctx.session.ui()?;
                        ui.notify("plain", None);
                        ui.update(UiUpdate::Widget {
                            key: "w".into(),
                            content: Some(WidgetContent::Lines(vec!["line".into()])),
                            placement: None,
                        });
                        Ok(())
                    })
                }),
            },
        )
    })]);
    let mut run = RpcRun::start(fixture(setup, vec![]).await);
    run.started().await;

    run.send(json!({"id": "show", "type": "prompt", "message": "/show"}))
        .await;

    eventually("the widget request", || {
        run.records()
            .iter()
            .any(|record| record["method"] == "setWidget")
    })
    .await;
    let records = run.records();
    let notify = records
        .iter()
        .find(|record| record["method"] == "notify")
        .unwrap();
    let widget = records
        .iter()
        .find(|record| record["method"] == "setWidget")
        .unwrap();
    assert!(notify.get("notifyType").is_none());
    assert_eq!(notify["message"], "plain");
    assert!(widget.get("widgetPlacement").is_none());
    assert_eq!(widget["widgetLines"], json!(["line"]));
}

struct ClosedPipe;

impl std::io::Write for ClosedPipe {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        std::thread::sleep(Duration::from_millis(100));
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "pipe closed",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn releases_a_dialog_waiting_for_an_answer_when_the_output_pipe_breaks_after_queueing() {
    use pixy_core::{
        core::{
            extensions::{DialogOptions, UiRequest, UiResponse},
            output_guard::{OutputGuard, StdioOutputSink},
        },
        modes::rpc::rpc_mode::{RpcModeIo, run_rpc_mode},
    };
    use tokio::io::AsyncWriteExt;

    let outcome = Arc::new(Mutex::new(Vec::new()));
    let sink = outcome.clone();
    let setup = with_extensions(vec![factory(move |api| {
        let sink = sink.clone();
        api.register_command(
            "ask",
            CommandOptions {
                description: None,
                get_argument_completions: None,
                handler: Arc::new(move |(_args, ctx)| {
                    let sink = sink.clone();
                    Box::pin(async move {
                        let ui = ctx.session.ui()?;
                        let answer = ui
                            .prompt(UiRequest::Confirm {
                                title: "Sure?".into(),
                                message: "really".into(),
                                dialog: DialogOptions::default(),
                            })
                            .await?;
                        sink.lock()
                            .push(matches!(answer, UiResponse::Confirmed(false)));
                        Ok(())
                    })
                }),
            },
        )
    })]);
    let fixture = fixture(setup, vec![]).await;
    let runtime = fixture.runtime.clone();
    let process = Arc::new(FakeProcess::default());
    let (mut input, reader) = tokio::io::duplex(1 << 20);
    let output = OutputGuard::new(Arc::new(StdioOutputSink::with_stdout(false, ClosedPipe)));
    let task = tokio::spawn({
        let process = process.clone();
        async move {
            run_rpc_mode(
                &runtime,
                RpcModeIo {
                    output,
                    process,
                    input: Box::new(reader),
                },
            )
            .await
        }
    });
    input
        .write_all(b"{\"id\":\"ask\",\"type\":\"prompt\",\"message\":\"/ask\"}\n")
        .await
        .unwrap();

    eventually("the dialog to give up", || !outcome.lock().is_empty()).await;
    assert_eq!(*outcome.lock(), [true]);
    task.abort();
}

#[tokio::test]
async fn rejects_stale_prompts_without_changing_the_current_conversation() {
    let fixture = fixture(RuntimeSetup::default(), vec![text_step("first")]).await;
    fixture.runtime.set_require_expected_conversation(true);
    let mut run = RpcRun::start(fixture);
    run.started().await;
    let state = run.data(json!({"type": "get_state"})).await;
    let first = state["key"].clone();
    let prompt = run
        .request(json!({"type": "prompt", "message": "first", "expected": first}))
        .await;
    assert_eq!(prompt["success"], true, "{prompt}");
    eventually("the first prompt to settle", || {
        run.count_type("agent_settled") == 1
    })
    .await;
    assert_eq!(
        first,
        json!({"conversationId": state["sessionId"], "generation": 1})
    );

    let switched = run
        .request(json!({"type": "new_session", "expected": first}))
        .await;
    assert_eq!(switched["success"], true, "{switched}");
    assert_eq!(switched["key"], first);
    let second = switched["data"]["current"].clone();
    assert_eq!(second["generation"], 2);
    assert_ne!(second["conversationId"], first["conversationId"]);

    let messages = run.data(json!({"type": "get_messages"})).await;
    let calls = run.fixture.faux.state().call_count;
    let stale = run
        .request(json!({"type": "prompt", "message": "stale", "expected": first}))
        .await;
    assert_eq!(stale["code"], "stale_conversation");
    assert_eq!(stale["data"]["current"], second);
    assert_eq!(run.data(json!({"type": "get_messages"})).await, messages);
    assert_eq!(
        run.data(json!({"type": "get_state"})).await["pendingMessageCount"],
        0
    );
    assert_eq!(run.fixture.faux.state().call_count, calls);

    let returned = run
        .request(json!({
            "type": "switch_session", "sessionPath": state["sessionFile"], "expected": second
        }))
        .await;
    assert_eq!(returned["success"], true, "{returned}");
    assert_eq!(
        returned["data"]["current"],
        json!({"conversationId": first["conversationId"], "generation": 3})
    );
    let stale = run
        .request(json!({"type": "steer", "message": "old A", "expected": first}))
        .await;
    assert_eq!(stale["code"], "stale_conversation");
    assert_eq!(stale["data"]["current"], returned["data"]["current"]);
    assert_eq!(run.count_type("conversation_changed"), 2);
}

#[tokio::test]
async fn keys_tree_moves_and_preserves_the_key_for_a_no_op() {
    let fixture = fixture(
        RuntimeSetup::default(),
        vec![text_step("first answer"), text_step("second answer")],
    )
    .await;
    fixture.runtime.set_require_expected_conversation(true);
    let mut run = RpcRun::start(fixture);
    run.started().await;

    let before = run.data(json!({"type": "get_state"})).await;
    let first = before["key"].clone();
    let missing = run
        .request(json!({"type": "prompt", "message": "missing key"}))
        .await;
    assert!(missing["error"].is_string());
    assert_eq!(missing["code"], "missing_expected");
    assert_eq!(missing["data"]["current"], first);
    for (index, message) in ["first question", "second question"]
        .into_iter()
        .enumerate()
    {
        let response = run
            .request(json!({"type": "prompt", "message": message, "expected": first}))
            .await;
        assert_eq!(response["key"], first);
        eventually("the keyed prompt to settle", || {
            run.count_type("agent_settled") > index
        })
        .await;
    }

    let data = run.data(json!({"type": "get_entries"})).await;
    let leaf = &data["leafId"];
    let target = &data["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message"]["role"] == "assistant")
        .unwrap()["id"];

    let same_file = run
        .request(json!({
            "type": "switch_session", "sessionPath": before["sessionFile"], "expected": first
        }))
        .await;
    assert_eq!(same_file["success"], true, "{same_file}");
    assert_eq!(same_file["data"]["current"], first);
    let no_op = run
        .request(json!({"type": "navigate_tree", "targetId": leaf, "expected": first}))
        .await;
    assert_eq!(no_op["success"], true, "{no_op}");
    assert_eq!(no_op["data"]["current"], first);
    assert_eq!(run.count_type("conversation_changed"), 0);

    let queued = run
        .request(json!({"type": "follow_up", "message": "old branch", "expected": first}))
        .await;
    assert_eq!(queued["success"], true, "{queued}");
    let moved = run
        .request(json!({"type": "navigate_tree", "targetId": target, "expected": first}))
        .await;
    assert_eq!(moved["success"], true, "{moved}");
    assert_eq!(moved["key"], first);
    let second = json!({"conversationId": first["conversationId"], "generation": 2});
    assert_eq!(moved["data"]["current"], second);
    let state = run.data(json!({"type": "get_state"})).await;
    assert_eq!(state["sessionFile"], before["sessionFile"]);
    assert_eq!(state["key"], second);
    assert_eq!(state["pendingMessageCount"], 0);
    assert!(run.records().contains(&json!({
        "type": "conversation_changed", "previous": first, "current": second,
        "sessionFile": before["sessionFile"], "reason": "navigate_tree",
    })));
    let rejected = run
        .request(json!({"type": "clear_queue", "expected": first}))
        .await;
    assert_eq!(rejected["code"], "stale_conversation");
    assert_eq!(rejected["data"]["current"], second);
}

#[tokio::test]
async fn only_one_switch_can_confirm_from_a_key_and_cancellation_keeps_it() {
    use pixy_core::core::extensions::{SessionBeforeSwitchEvent, SessionBeforeSwitchResult};

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let attempts = Arc::new(AtomicUsize::new(0));
    let hook = factory({
        let (entered, release, attempts) = (entered.clone(), release.clone(), attempts.clone());
        move |api| {
            let (entered, release, attempts) = (entered.clone(), release.clone(), attempts.clone());
            api.on::<SessionBeforeSwitchEvent>(move |_, _| {
                let (entered, release) = (entered.clone(), release.clone());
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if attempt == 0 {
                        return Ok(Some(SessionBeforeSwitchResult { cancel: Some(true) }));
                    }
                    entered.notify_one();
                    release.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        }
    });
    let fixture = fixture(with_extensions(vec![hook]), vec![]).await;
    fixture.runtime.set_require_expected_conversation(true);
    let mut run = RpcRun::start(fixture);
    run.started().await;
    let key = run.data(json!({"type": "get_state"})).await["key"].clone();

    let cancelled = run
        .request(json!({"type": "new_session", "expected": key}))
        .await;
    assert_eq!(cancelled["data"]["cancelled"], true);
    assert_eq!(cancelled["data"]["current"], key);
    assert_eq!(run.count_type("conversation_changed"), 0);

    run.send(json!({"type": "new_session", "id": "first-switch", "expected": key}))
        .await;
    entered.notified().await;
    let other = run
        .request(json!({"type": "new_session", "expected": key}))
        .await;
    assert!(other["error"].is_string());
    assert_eq!(other["code"], "stale_conversation");
    assert_eq!(other["data"]["current"], key);
    let prompt = run
        .request(json!({"type": "prompt", "message": "during switch", "expected": key}))
        .await;
    assert_eq!(prompt["code"], "stale_conversation");
    assert_eq!(run.fixture.faux.state().call_count, 0);
    release.notify_one();
    eventually("the first switch to finish", || {
        run.response("first-switch").is_some()
    })
    .await;
    let first = run.response("first-switch").unwrap();
    assert_eq!(first["success"], true);
    assert_eq!(first["data"]["current"]["generation"], 2);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(run.count_type("conversation_changed"), 1);
}

#[tokio::test]
async fn extension_switch_and_post_replacement_failure_keep_the_origin_of_output() {
    use pixy_core::core::extensions::{NewSessionOptions, SetupSession};

    let failure = Arc::new(Mutex::new(None));
    let recorded_failure = failure.clone();
    let fixture = fixture(
        RuntimeSetup {
            in_memory: true,
            ..with_extensions(vec![factory(move |api| {
                let failure = recorded_failure.clone();
                let fail: SetupSession =
                    Arc::new(|_| Box::pin(async { Err("after replacement".into()) }));
                api.register_command(
                    "replace",
                    CommandOptions {
                        description: None,
                        get_argument_completions: None,
                        handler: Arc::new(move |(args, ctx)| {
                            let fail = (args == "fail").then(|| fail.clone());
                            let failure = failure.clone();
                            Box::pin(async move {
                                let result = ctx
                                    .new_session(Some(NewSessionOptions {
                                        setup: fail,
                                        ..Default::default()
                                    }))
                                    .await;
                                if args == "fail" {
                                    *failure.lock() = result.as_ref().err().cloned();
                                }
                                result.map(|_| ())
                            })
                        }),
                    },
                )?;
                Ok(())
            })])
        },
        vec![],
    )
    .await;
    fixture.runtime.set_require_expected_conversation(true);
    let mut run = RpcRun::start(fixture);
    run.started().await;
    let before = run.data(json!({"type": "get_state"})).await;
    assert!(before.get("sessionFile").is_none());
    let first = before["key"].clone();

    let response = run
        .request(json!({"type": "prompt", "message": "/replace", "expected": first}))
        .await;
    assert_eq!(response["key"], first);
    let second = run.data(json!({"type": "get_state"})).await["key"].clone();
    assert_eq!(second["generation"], 2);
    assert_ne!(second["conversationId"], first["conversationId"]);

    let failed = run
        .request(json!({"type": "prompt", "message": "/replace fail", "expected": second}))
        .await;
    assert_eq!(failed["key"], second);
    assert_eq!(failure.lock().as_deref(), Some("after replacement"));
    let error = run
        .records()
        .into_iter()
        .find(|record| record["type"] == "extension_error")
        .unwrap();
    assert_eq!(error["key"], second);
    assert_eq!(error["error"], "after replacement");
    let third = run.data(json!({"type": "get_state"})).await["key"].clone();
    assert_eq!(third["generation"], 3);
    assert_ne!(third["conversationId"], second["conversationId"]);
    let changes: Vec<_> = run
        .records()
        .into_iter()
        .filter(|record| record["type"] == "conversation_changed")
        .collect();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[1]["previous"], second);
    assert_eq!(changes[1]["current"], third);
    assert_eq!(changes[1]["reason"], "new_session");
    assert_eq!(changes[1]["sessionFile"], Value::Null);
    assert_eq!(run.fixture.faux.state().call_count, 0);
}

#[tokio::test]
async fn stdio_rpc_keeps_hosted_conversation_fields_off_the_wire() {
    let mut run = RpcRun::start(fixture(RuntimeSetup::default(), vec![]).await);
    run.started().await;

    let state = run.request(json!({"type": "get_state"})).await;
    assert!(state["success"] == true, "{state}");
    assert!(state.get("key").is_none(), "{state}");
    assert!(state["data"].get("key").is_none(), "{state}");

    let messages = run
        .request(json!({"type": "get_messages", "expected": "unused extra field"}))
        .await;
    assert_eq!(messages["success"], true, "{messages}");
    assert!(messages.get("key").is_none(), "{messages}");

    let switched = run
        .request(json!({"type": "new_session", "expected": {
            "conversationId": state["data"]["sessionId"], "generation": 1
        }}))
        .await;
    assert_eq!(switched["data"], json!({"cancelled": false}));
    assert!(switched.get("key").is_none(), "{switched}");
    assert_eq!(run.count_type("conversation_changed"), 0);
}

async fn replacement_failure_preserves_rpc_commands(kind: &str) {
    use pixy_core::core::{
        agent_session_runtime::{
            CreateAgentSessionRuntimeFactory, CreateAgentSessionRuntimeOptions,
            create_agent_session_runtime,
        },
        session_manager::{SessionManager, share_session},
    };
    use std::sync::atomic::AtomicBool;

    let mut fixture = fixture(RuntimeSetup::default(), vec![text_step("first")]).await;
    let create = crate::runtime_support::runtime_factory(
        fixture.environment.clone(),
        fixture.faux.clone(),
        Vec::new(),
        true,
        false,
        None,
    );
    let fail_next = Arc::new(AtomicBool::new(false));
    let create: CreateAgentSessionRuntimeFactory = Arc::new({
        let fail_next = fail_next.clone();
        move |options| {
            if fail_next.swap(false, Ordering::SeqCst) {
                return Box::pin(async { Err("runtime creation failed".into()) });
            }
            create(options)
        }
    });
    let manager = SessionManager::create(&fixture.environment, None, Default::default()).unwrap();
    fixture.runtime = create_agent_session_runtime(
        fixture.environment.clone(),
        create,
        CreateAgentSessionRuntimeOptions {
            cwd: fixture.cwd.clone(),
            agent_dir: fixture.root.join("agent"),
            session_manager: share_session(manager),
            session_start_event: None,
            project_trust_context: None,
        },
    )
    .await
    .unwrap();
    fixture.runtime.set_require_expected_conversation(true);
    let key = fixture.runtime.conversation_key();
    let mut run = RpcRun::start(fixture);
    run.started().await;
    let prompt = run
        .request(json!({"type": "prompt", "message": "first", "expected": key}))
        .await;
    assert_eq!(prompt["success"], true, "{prompt}");
    eventually("the first prompt to settle", || {
        run.count_type("agent_settled") == 1
    })
    .await;
    let choices = run.data(json!({"type": "get_fork_messages"})).await;
    let messages = run.data(json!({"type": "get_messages"})).await;

    fail_next.store(true, Ordering::SeqCst);
    let failed = run
        .request(
            json!({"type": kind, "entryId": choices["messages"][0]["entryId"], "expected": key}),
        )
        .await;
    assert_eq!(failed["success"], false, "{failed}");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("runtime creation failed"),
        "{failed}"
    );
    assert_eq!(run.count_type("conversation_changed"), 0);
    let renamed = run
        .request(json!({"type": "set_session_name", "name": "still here", "expected": key}))
        .await;
    assert_eq!(renamed["success"], true, "{renamed}");
    assert_eq!(run.data(json!({"type": "get_messages"})).await, messages);
}

#[tokio::test]
async fn rpc_new_session_creation_failure_keeps_the_original_conversation_usable() {
    replacement_failure_preserves_rpc_commands("new_session").await;
}

#[tokio::test]
async fn rpc_fork_creation_failure_keeps_the_original_conversation_usable() {
    replacement_failure_preserves_rpc_commands("fork").await;
}
