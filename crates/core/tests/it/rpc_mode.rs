use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use parking_lot::Mutex;
use pixy_core::{
    core::extensions::{
        CommandOptions, ExtensionContext, InputEvent, InputEventResult, InputSource,
        MessageContent, SendUserMessageOptions, SessionShutdownEvent, SessionStartEvent,
        StreamingBehavior,
    },
    modes::print_mode::ShutdownSignal,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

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

    run.send(json!({"id": "test", "type": "foobar"})).await;

    eventually("the unknown command response", || {
        run.response("test").is_some()
    })
    .await;
    assert_eq!(
        run.response("test").unwrap(),
        json!({"id": "test", "type": "response", "command": "foobar", "success": false, "error": "Unknown command: foobar"})
    );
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
