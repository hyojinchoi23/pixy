use std::sync::Arc;

use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxModelDefinition, faux_assistant_message, faux_tool_call,
    },
    types::{ImageContent, StopReason, Tool},
};
use pixy_core::{
    cli::args::Mode,
    core::{
        agent_session_runtime::AgentSessionRuntime,
        agent_session_services::{AgentSessionRuntimeDiagnostic, RuntimeDiagnosticKind},
        extensions::{
            CommandOptions, ExtensionToolContext, SessionShutdownEvent, SessionShutdownReason,
            SessionStartEvent, SessionStartReason, ToolDefinition,
        },
    },
    modes::{
        diagnostics_stderr::write_diagnostics_to_stderr,
        print_mode::{PrintModeOptions, ShutdownSignal, run_print_mode},
    },
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{
    runtime_support::{
        MemorySink, RuntimeSetup, create_runtime_fixture, print_io, print_io_with, text_step,
    },
    session_support::{Factory, factory, text_result},
};

const TINY_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

type Shutdowns = Arc<Mutex<Vec<SessionShutdownReason>>>;

fn shutdown_recorder(shutdowns: Shutdowns) -> Factory {
    factory(move |api| {
        let shutdowns = shutdowns.clone();
        api.on_sync::<SessionShutdownEvent>(move |event, _ctx| {
            shutdowns.lock().push(event.reason);
            Ok(None)
        })?;
        Ok(())
    })
}

fn options(mode: Mode) -> PrintModeOptions {
    PrintModeOptions {
        mode,
        messages: Vec::new(),
        initial_message: None,
        initial_images: None,
    }
}

async fn runtime_with(
    factories: Vec<Factory>,
    responses: Vec<pixy_ai::providers::faux::FauxResponseStep>,
) -> (AgentSessionRuntime, crate::runtime_support::RuntimeFixture) {
    runtime_with_setup(
        RuntimeSetup {
            extension_factories: factories,
            ..Default::default()
        },
        responses,
    )
    .await
}

async fn runtime_with_setup(
    setup: RuntimeSetup,
    responses: Vec<pixy_ai::providers::faux::FauxResponseStep>,
) -> (AgentSessionRuntime, crate::runtime_support::RuntimeFixture) {
    let fixture = create_runtime_fixture(setup).await;
    fixture.faux.set_responses(responses);
    (fixture.runtime.clone(), fixture)
}

fn json_lines(output: &str) -> Vec<Value> {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn emits_session_shutdown_in_text_mode() {
    let shutdowns: Shutdowns = Arc::default();
    let (runtime, _fixture) = runtime_with(
        vec![shutdown_recorder(shutdowns.clone())],
        vec![text_step("done")],
    )
    .await;
    let io = print_io();
    let images = vec![ImageContent {
        data: TINY_PNG.into(),
        mime_type: "image/png".into(),
    }];

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            initial_message: Some("Say done".into()),
            initial_images: Some(images),
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    assert_eq!(io.sink.stdout(), "done\n");
    assert_eq!(io.sink.stderr(), "");
    assert_eq!(*shutdowns.lock(), [SessionShutdownReason::Quit]);
    let user = serde_json::to_value(&runtime.session().messages()[1]).unwrap();
    assert_eq!(
        user["content"][0],
        json!({"type": "text", "text": "Say done"})
    );
    assert_eq!(
        user["content"][1],
        json!({"type": "image", "data": TINY_PNG, "mimeType": "image/png"})
    );
}

#[tokio::test]
async fn emits_session_shutdown_in_json_mode() {
    let shutdowns: Shutdowns = Arc::default();
    let (runtime, _fixture) = runtime_with(
        vec![shutdown_recorder(shutdowns.clone())],
        vec![text_step("done")],
    )
    .await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            messages: vec!["hello".into()],
            ..options(Mode::Json)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    assert_eq!(*shutdowns.lock(), [SessionShutdownReason::Quit]);
    let lines = json_lines(&io.sink.stdout());
    let types: Vec<&str> = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "session",
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "message_start",
            "message_update",
            "message_update",
            "message_update",
            "message_end",
            "turn_end",
            "agent_end",
            "agent_settled",
        ]
    );
    assert_eq!(lines[0]["version"], json!(3));
    assert_eq!(lines[13]["willRetry"], json!(false));
}

#[tokio::test]
async fn json_lines_keep_javascript_key_order_and_number_format() {
    let (runtime, _fixture) = runtime_with(vec![], vec![text_step("done")]).await;
    let io = print_io();

    run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            messages: vec!["hello".into()],
            ..options(Mode::Json)
        },
    )
    .await;

    let stdout = io.sink.stdout();
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines[0].starts_with("{\"type\":\"session\",\"version\":3,\"id\":\""));
    assert_eq!(lines[1], "{\"type\":\"agent_start\"}");
    let update = lines
        .iter()
        .find(|line| line.contains("\"type\":\"message_update\""))
        .unwrap();
    let cache_write =
        serde_json::from_str::<serde_json::Value>(update).unwrap()["usage"]["cacheWrite"]
            .as_u64()
            .unwrap();
    assert_eq!(
        *update,
        format!(
            r#"{{"type":"message_update","usage":{{"input":0,"output":1,"cacheRead":0,"cacheWrite":{cache_write},"totalTokens":{},"cost":{{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}}},"assistantMessageEvent":{{"type":"text_start","contentIndex":0}}}}"#,
            cache_write + 1
        )
    );
    assert!(!update.contains("\"partial\""));
    assert_eq!(
        *lines.last().unwrap(),
        "{\"type\":\"agent_settled\",\"aborted\":false}"
    );
}

#[tokio::test]
async fn json_mode_streams_tool_call_metadata_with_tool_execution_events() {
    let tool = factory(|api| {
        api.register_tool(ToolDefinition::new(
            Tool {
                name: "echo".into(),
                description: "Echo".into(),
                parameters: json!({"type": "object", "properties": {}}),
                constrained_sampling: None,
            },
            "Echo",
            Arc::new(
                |(_execution, _ctx): (ToolExecution, ExtensionToolContext)| {
                    Box::pin(async { Ok(text_result("echoed")) })
                },
            ),
        ))
    });
    let (runtime, _fixture) = runtime_with(
        vec![tool],
        vec![
            faux_assistant_message(
                faux_tool_call("echo", json!({"text": "hi"}), Some("call_1".into())),
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                },
            )
            .into(),
            text_step("done"),
        ],
    )
    .await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            messages: vec!["go".into()],
            ..options(Mode::Json)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    let lines = json_lines(&io.sink.stdout());
    let start = lines
        .iter()
        .find(|line| line["assistantMessageEvent"]["type"] == "toolcall_start")
        .unwrap();
    assert_eq!(
        start["assistantMessageEvent"],
        json!({"type": "toolcall_start", "contentIndex": 0, "id": "call_1", "toolName": "echo"})
    );
    let execution_start = lines
        .iter()
        .find(|line| line["type"] == "tool_execution_start")
        .unwrap();
    assert_eq!(
        execution_start,
        &json!({"type": "tool_execution_start", "toolCallId": "call_1", "toolName": "echo", "args": {"text": "hi"}})
    );
    let execution_end = lines
        .iter()
        .find(|line| line["type"] == "tool_execution_end")
        .unwrap();
    assert_eq!(execution_end["isError"], json!(false));
    assert_eq!(
        execution_end["result"]["content"][0]["text"],
        json!("echoed")
    );
}

#[tokio::test]
async fn emits_session_shutdown_and_returns_non_zero_on_assistant_error() {
    let shutdowns: Shutdowns = Arc::default();
    let (runtime, _fixture) = runtime_with(
        vec![shutdown_recorder(shutdowns.clone())],
        vec![
            faux_assistant_message(
                "",
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::Error),
                    error_message: Some("provider failure".into()),
                    ..Default::default()
                },
            )
            .into(),
        ],
    )
    .await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            initial_message: Some("go".into()),
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(exit_code, 1);
    assert_eq!(io.sink.stderr(), "provider failure\n");
    assert_eq!(io.sink.stdout(), "");
    assert_eq!(*shutdowns.lock(), [SessionShutdownReason::Quit]);
}

#[tokio::test]
async fn leaves_nothing_to_print_when_a_length_stop_below_the_output_limit_was_omitted_for_recovery()
 {
    let (runtime, _fixture) = runtime_with(
        vec![],
        vec![
            faux_assistant_message(
                "partial",
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::Length),
                    ..Default::default()
                },
            )
            .into(),
        ],
    )
    .await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            initial_message: Some("go".into()),
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    assert_eq!(io.sink.stdout(), "");
    assert_eq!(io.sink.stderr(), "");
}

#[tokio::test]
async fn warns_on_stderr_and_returns_non_zero_when_the_response_was_truncated() {
    let (runtime, _fixture) = runtime_with_setup(
        RuntimeSetup {
            models: vec![FauxModelDefinition {
                id: "faux-1".into(),
                max_tokens: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        },
        vec![
            faux_assistant_message(
                "partial",
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::Length),
                    ..Default::default()
                },
            )
            .into(),
        ],
    )
    .await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            initial_message: Some("go".into()),
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(exit_code, 1);
    assert_eq!(io.sink.stdout(), "partial\n");
    assert_eq!(
        io.sink.stderr(),
        "Response was truncated: the model reached its output token limit.\n"
    );
}

#[tokio::test]
async fn waits_for_the_final_disposal_when_sigterm_arrives_during_it_and_exits_on_a_repeated_sigterm()
 {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let slow_shutdown = {
        let entered = entered.clone();
        let release = release.clone();
        factory(move |api| {
            let entered = entered.clone();
            let release = release.clone();
            api.on::<SessionShutdownEvent>(move |_event, _ctx| {
                let entered = entered.clone();
                let release = release.clone();
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(None)
                })
            })?;
            Ok(())
        })
    };
    let (runtime, _fixture) = runtime_with(vec![slow_shutdown], vec![text_step("done")]).await;
    let io = print_io();
    let process = io.process.clone();
    let before = process.listener_count(ShutdownSignal::Sigterm);

    let run = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            run_print_mode(
                &runtime,
                io.io,
                PrintModeOptions {
                    initial_message: Some("Say done".into()),
                    ..options(Mode::Text)
                },
            )
            .await
        }
    });
    entered.notified().await;
    assert_eq!(process.listener_count(ShutdownSignal::Sigterm), before + 1);

    process.emit(ShutdownSignal::Sigterm);
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(process.exits(), Vec::<i32>::new());
    assert_eq!(process.kills(), 1);

    process.emit(ShutdownSignal::Sigterm);
    assert_eq!(process.exits(), [143]);

    release.notify_one();
    assert_eq!(run.await.unwrap(), 0);
    assert_eq!(process.listener_count(ShutdownSignal::Sigterm), before);
}

#[tokio::test]
async fn disposes_and_exits_on_sighup() {
    let started = Arc::new(Notify::new());
    let shutdowns: Shutdowns = Arc::default();
    let block = {
        let started = started.clone();
        factory(move |api| {
            let started = started.clone();
            api.register_tool(ToolDefinition::new(
                Tool {
                    name: "block".into(),
                    description: "Blocks until aborted".into(),
                    parameters: json!({"type": "object", "properties": {}}),
                    constrained_sampling: None,
                },
                "Block",
                Arc::new(
                    move |(execution, _ctx): (ToolExecution, ExtensionToolContext)| {
                        let started = started.clone();
                        Box::pin(async move {
                            started.notify_one();
                            if let Some(signal) = execution.signal {
                                signal.cancelled().await;
                            }
                            Ok(text_result("tool aborted"))
                        })
                    },
                ),
            ))
        })
    };
    let (runtime, _fixture) = runtime_with(
        vec![block, shutdown_recorder(shutdowns.clone())],
        vec![
            faux_assistant_message(
                faux_tool_call("block", json!({}), None),
                FauxAssistantMessageOptions {
                    stop_reason: Some(StopReason::ToolUse),
                    ..Default::default()
                },
            )
            .into(),
        ],
    )
    .await;
    let io = print_io();
    let process = io.process.clone();
    let before = process.listener_count(ShutdownSignal::Sighup);

    let run = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            run_print_mode(
                &runtime,
                io.io,
                PrintModeOptions {
                    initial_message: Some("Say done".into()),
                    ..options(Mode::Text)
                },
            )
            .await
        }
    });
    started.notified().await;
    assert_eq!(process.listener_count(ShutdownSignal::Sighup), before + 1);

    process.emit(ShutdownSignal::Sighup);
    for _ in 0..200 {
        if process.exits().contains(&129) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(process.exits().contains(&129));
    assert_eq!(*shutdowns.lock(), [SessionShutdownReason::Quit]);

    run.await.unwrap();
    assert_eq!(process.listener_count(ShutdownSignal::Sighup), before);
}

#[tokio::test]
async fn streams_entries_appended_by_session_start_at_startup_and_after_ctx_new_session() {
    let marker = factory(|api| {
        let appender = api.clone();
        api.on_sync::<SessionStartEvent>(move |event, _ctx| {
            let reason = match event.reason {
                SessionStartReason::Startup => "startup",
                SessionStartReason::Reload => "reload",
                SessionStartReason::New => "new",
                SessionStartReason::Resume => "resume",
                SessionStartReason::Fork => "fork",
            };
            appender.append_entry("start-marker", Some(json!(reason)))?;
            Ok(None)
        })?;
        api.register_command(
            "renew",
            CommandOptions {
                description: Some("start a new session".into()),
                get_argument_completions: None,
                handler: Arc::new(|(_args, ctx)| {
                    Box::pin(async move {
                        ctx.new_session(None).await?;
                        Ok(())
                    })
                }),
            },
        )?;
        Ok(())
    });
    let (runtime, _fixture) = runtime_with(vec![marker], vec![]).await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            messages: vec!["/renew".into()],
            ..options(Mode::Json)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    let output = json_lines(&io.sink.stdout());
    assert_eq!(output[0]["type"], json!("session"));
    let markers: Vec<&Value> = output
        .iter()
        .filter(|line| {
            line["type"] == "entry_appended" && line["entry"]["customType"] == "start-marker"
        })
        .map(|line| &line["entry"]["data"])
        .collect();
    assert_eq!(markers, [&json!("startup"), &json!("new")]);
}

#[tokio::test]
async fn reports_runtime_diagnostics_on_stderr_after_a_session_replacement() {
    let diagnostics = Arc::new(Mutex::new(vec![AgentSessionRuntimeDiagnostic {
        kind: RuntimeDiagnosticKind::Warning,
        message: "settings warning".into(),
    }]));
    let renew = factory(|api| {
        api.register_command(
            "renew",
            CommandOptions {
                description: None,
                get_argument_completions: None,
                handler: Arc::new(|(_args, ctx)| {
                    Box::pin(async move {
                        ctx.new_session(None).await?;
                        Ok(())
                    })
                }),
            },
        )
    });
    let fixture = create_runtime_fixture(RuntimeSetup {
        extension_factories: vec![renew],
        diagnostics: Some(diagnostics.clone()),
        ..Default::default()
    })
    .await;
    let io = print_io();

    run_print_mode(
        &fixture.runtime,
        io.io,
        PrintModeOptions {
            messages: vec!["/renew".into()],
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(io.sink.stderr(), "Warning: settings warning\n");
}

#[test]
fn diagnostics_print_as_error_warning_and_dim_info_lines() {
    let plain = print_io();
    let colored = print_io_with(MemorySink::colored());
    let diagnostics = [
        AgentSessionRuntimeDiagnostic {
            kind: RuntimeDiagnosticKind::Error,
            message: "bad".into(),
        },
        AgentSessionRuntimeDiagnostic {
            kind: RuntimeDiagnosticKind::Warning,
            message: "careful".into(),
        },
        AgentSessionRuntimeDiagnostic {
            kind: RuntimeDiagnosticKind::Info,
            message: "fyi\nsecond".into(),
        },
    ];

    write_diagnostics_to_stderr(&plain.io.output, &diagnostics).unwrap();
    write_diagnostics_to_stderr(&colored.io.output, &diagnostics).unwrap();

    assert_eq!(
        plain.sink.stderr(),
        "Error: bad\nWarning: careful\nfyi\nsecond\n"
    );
    assert_eq!(
        colored.sink.stderr(),
        "\u{1b}[31mError: bad\u{1b}[39m\n\u{1b}[33mWarning: careful\u{1b}[39m\n\u{1b}[2mfyi\u{1b}[22m\n\u{1b}[2msecond\u{1b}[22m\n"
    );
}

#[tokio::test]
async fn lets_go_of_the_print_state_once_the_run_ends() {
    let (runtime, _fixture) = runtime_with(vec![], vec![text_step("done")]).await;
    let io = print_io();

    let exit_code = run_print_mode(
        &runtime,
        io.io,
        PrintModeOptions {
            initial_message: Some("Say done".into()),
            ..options(Mode::Text)
        },
    )
    .await;

    assert_eq!(exit_code, 0);
    assert_eq!(Arc::strong_count(&io.process), 1);
}
