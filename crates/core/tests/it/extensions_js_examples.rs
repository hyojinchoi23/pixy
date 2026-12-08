use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_core::core::{
    extensions::*, messages::AgentMessage, session_environment::SessionEnvironment,
};
use pixy_identity::{EXTENSION_AI_MODULE, EXTENSION_CODING_AGENT_MODULE};
use serde_json::{Map, Value, json};

fn plugin(name: &str) -> PathBuf {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| tempfile::tempdir().unwrap());
    let source = PLUGINS
        .iter()
        .find(|(plugin, _)| *plugin == name)
        .unwrap()
        .1;
    let path = dir.path().join(name);
    let source = source
        .replace("$AI_MODULE", EXTENSION_AI_MODULE)
        .replace("$CODING_AGENT_MODULE", EXTENSION_CODING_AGENT_MODULE);
    fs::write(&path, source).unwrap();
    path
}

fn environment() -> SessionEnvironment {
    SessionEnvironment::new("/work", "/home", |name| match name {
        "PIXY_TEST_VALUE" => Some("from-env".to_owned()),
        "PATH" if cfg!(unix) => Some("/usr/bin:/bin".to_owned()),
        _ => None,
    })
}

fn load(paths: &[PathBuf]) -> LoadedExtensionPaths {
    let result = load_extensions(paths, Path::new("/work"), &environment());
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    result
}

fn write_temp(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, text).unwrap();
    (dir, path)
}

#[derive(Default)]
struct RecordingUi {
    notes: Mutex<Vec<(String, Option<NotificationLevel>)>>,
    updates: Mutex<Vec<String>>,
    answers: Mutex<Vec<UiResponse>>,
    prompts: Mutex<Vec<String>>,
}

impl ExtensionUIContext for RecordingUi {
    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        self.notes.lock().push((message.to_owned(), level));
    }

    fn update(&self, update: UiUpdate) {
        if let UiUpdate::Status { key, text } = update {
            self.updates
                .lock()
                .push(format!("{key}={}", text.unwrap_or_default()));
        }
    }

    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        let title = match &request {
            UiRequest::Select { title, .. } | UiRequest::Confirm { title, .. } => title.clone(),
            _ => String::new(),
        };
        self.prompts.lock().push(title);
        let answer = self.answers.lock().pop().unwrap_or(UiResponse::None);
        async move { Ok(answer) }.boxed()
    }
}

fn bound_ui(runner: &ExtensionRunner) -> Arc<RecordingUi> {
    let ui = Arc::new(RecordingUi::default());
    runner.set_ui_context(Some(ui.clone()), ExtensionMode::Tui);
    ui
}

async fn bind(runner: &ExtensionRunner, actions: ExtensionActions) {
    runner
        .bind_core(CoreBindings {
            actions,
            ..Default::default()
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn hello_plugin_registers_a_tool_that_executes() {
    let result = load(&[plugin("hello.ts")]);
    let tool = result.runner.get_tool_definition("hello").unwrap();
    let execution = ToolExecution {
        tool_call_id: "call-1".into(),
        args: json!({ "name": "Pixy" }),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let ctx = result.runner.create_tool_context("call-1", None);
    let outcome: AgentToolResult = (tool.execute)((execution, ctx)).await.unwrap();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap(),
        json!({
            "content": [{ "type": "text", "text": "Hello, Pixy!" }],
            "details": { "greeted": "Pixy" },
        })
    );
    assert_eq!(
        tool.declaration.parameters["properties"]["name"]["type"],
        "string"
    );
    assert_eq!(tool.declaration.parameters["required"], json!(["name"]));
}

#[tokio::test]
async fn protected_paths_plugin_blocks_writes_and_edits() {
    let result = load(&[plugin("protected-paths.ts")]);
    let ui = bound_ui(&result.runner);
    let mut blocked = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "1".into(),
            tool_name: "write".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("path".to_owned(), json!("config/.env"))]),
    };
    let reply = result
        .runner
        .emit_tool_call(&mut blocked)
        .await
        .unwrap()
        .unwrap();
    assert!(reply.block);
    assert_eq!(
        reply.reason.as_deref(),
        Some("Path \"config/.env\" is protected")
    );
    assert_eq!(
        ui.notes.lock()[0].0,
        "Blocked write to protected path: config/.env"
    );

    let mut allowed = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "2".into(),
            tool_name: "write".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("path".to_owned(), json!("src/main.rs"))]),
    };
    assert!(
        result
            .runner
            .emit_tool_call(&mut allowed)
            .await
            .unwrap()
            .is_none()
    );
    let mut other = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "3".into(),
            tool_name: "read".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("path".to_owned(), json!(".env"))]),
    };
    assert!(
        result
            .runner
            .emit_tool_call(&mut other)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn permission_gate_plugin_blocks_dangerous_commands_without_ui() {
    let result = load(&[plugin("permission-gate.ts")]);
    let mut event = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "1".into(),
            tool_name: "bash".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("command".to_owned(), json!("sudo rm -rf /"))]),
    };
    let reply = result
        .runner
        .emit_tool_call(&mut event)
        .await
        .unwrap()
        .unwrap();
    assert!(reply.block);
    assert_eq!(
        reply.reason.as_deref(),
        Some("Dangerous command blocked (no UI for confirmation)")
    );
}

#[tokio::test]
async fn permission_gate_plugin_asks_through_the_ui_dialog() {
    let result = load(&[plugin("permission-gate.ts")]);
    let ui = bound_ui(&result.runner);
    ui.answers.lock().push(UiResponse::Text("Yes".into()));
    let mut event = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "1".into(),
            tool_name: "bash".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("command".to_owned(), json!("rm -rf build"))]),
    };
    assert!(
        result
            .runner
            .emit_tool_call(&mut event)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(ui.prompts.lock().len(), 1);
    ui.answers.lock().push(UiResponse::Text("No".into()));
    let reply = result
        .runner
        .emit_tool_call(&mut event)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.reason.as_deref(), Some("Blocked by user"));
}

#[tokio::test]
async fn input_transform_plugin_transforms_and_handles_input() {
    let result = load(&[plugin("input-transform.ts")]);
    let ui = bound_ui(&result.runner);
    let input = |text: &str, source| InputEvent {
        text: text.to_owned(),
        images: None,
        source,
        streaming_behavior: None,
    };
    match result
        .runner
        .emit_input(input("?quick What is Rust?", InputSource::Interactive))
        .await
    {
        InputEventResult::Transform { text, .. } => {
            assert_eq!(text, "Respond briefly in 1-2 sentences: What is Rust?");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        result
            .runner
            .emit_input(input("ping", InputSource::Interactive))
            .await,
        InputEventResult::Handled
    ));
    assert_eq!(ui.notes.lock()[0].0, "pong");
    assert!(matches!(
        result
            .runner
            .emit_input(input("hello", InputSource::Interactive))
            .await,
        InputEventResult::Continue
    ));
    assert!(matches!(
        result
            .runner
            .emit_input(input("ping", InputSource::Extension))
            .await,
        InputEventResult::Continue
    ));
}

#[tokio::test]
async fn session_name_plugin_sets_and_reads_the_session_name() {
    let result = load(&[plugin("session-name.ts")]);
    let ui = bound_ui(&result.runner);
    let name = Arc::new(Mutex::new(None::<String>));
    let (set, get) = (name.clone(), name.clone());
    bind(
        &result.runner,
        ExtensionActions {
            set_session_name: Some(Arc::new(move |value| *set.lock() = Some(value))),
            get_session_name: Some(Arc::new(move || get.lock().clone())),
            ..Default::default()
        },
    )
    .await;
    let command = result.runner.get_command("session-name").unwrap();
    let ctx = result.runner.create_command_context();
    (command.command.options.handler)(("  My Work ".to_owned(), ctx.clone()))
        .await
        .unwrap();
    assert_eq!(name.lock().as_deref(), Some("My Work"));
    (command.command.options.handler)((String::new(), ctx))
        .await
        .unwrap();
    let notes: Vec<String> = ui
        .notes
        .lock()
        .iter()
        .map(|(text, _)| text.clone())
        .collect();
    assert_eq!(notes, ["Session named: My Work", "Session: My Work"]);
}

#[tokio::test]
async fn dynamic_tools_plugin_registers_tools_at_runtime() {
    let result = load(&[plugin("dynamic-tools.ts")]);
    let ui = bound_ui(&result.runner);
    bind(&result.runner, ExtensionActions::default()).await;
    assert!(result.runner.get_tool_definition("echo_session").is_none());
    result
        .runner
        .emit(SessionStartEvent {
            reason: SessionStartReason::Startup,
            previous_session_file: None,
        })
        .await;
    let tool = result.runner.get_tool_definition("echo_session").unwrap();
    assert_eq!(
        tool.options.prompt_snippet.as_deref(),
        Some("Echo back user-provided text with [session] prefix")
    );
    assert_eq!(
        tool.options.prompt_guidelines,
        ["Use echo_session when the user asks for exact echo output."]
    );
    let command = result.runner.get_command("add-echo-tool").unwrap();
    (command.command.options.handler)(("beta".to_owned(), result.runner.create_command_context()))
        .await
        .unwrap();
    let beta = result.runner.get_tool_definition("beta").unwrap();
    let execution = ToolExecution {
        tool_call_id: "c".into(),
        args: json!({ "message": "hi" }),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let outcome = (beta.execute)((execution, result.runner.create_tool_context("c", None)))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap()["content"][0]["text"],
        "[beta] hi"
    );
    let notes: Vec<String> = ui
        .notes
        .lock()
        .iter()
        .map(|(text, _)| text.clone())
        .collect();
    assert_eq!(
        notes,
        [
            "Registered dynamic tool: echo_session",
            "Registered dynamic tool: beta"
        ]
    );
}

#[tokio::test]
async fn event_bus_plugin_delivers_events_between_handlers() {
    let result = load(&[plugin("event-bus.ts")]);
    let ui = bound_ui(&result.runner);
    bind(&result.runner, ExtensionActions::default()).await;
    result
        .runner
        .emit(SessionStartEvent {
            reason: SessionStartReason::Startup,
            previous_session_file: None,
        })
        .await;
    let command = result.runner.get_command("emit").unwrap();
    (command.command.options.handler)(("ping".to_owned(), result.runner.create_command_context()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let notes: Vec<String> = ui
        .notes
        .lock()
        .iter()
        .map(|(text, _)| text.clone())
        .collect();
    assert!(
        notes.contains(&"Event from /emit command: ping".to_owned()),
        "{notes:?}"
    );
}

#[tokio::test]
async fn send_user_message_plugin_forwards_messages_and_delivery() {
    let result = load(&[plugin("send-user-message.ts")]);
    let _ui = bound_ui(&result.runner);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    bind(
        &result.runner,
        ExtensionActions {
            send_user_message: Some(Arc::new(move |(content, options)| {
                log.lock()
                    .push((serde_json::to_value(&content).unwrap(), options.deliver_as));
            })),
            ..Default::default()
        },
    )
    .await;
    let ctx = result.runner.create_command_context();
    let run = |name: &str, args: &str| {
        let command = result.runner.get_command(name).unwrap();
        (command.command.options.handler)((args.to_owned(), ctx.clone()))
    };
    run("ask", "What is 2+2?").await.unwrap();
    run("askwith", "hi").await.unwrap();
    let entries = sent.lock().clone();
    assert_eq!(entries[0], (json!("What is 2+2?"), None));
    assert_eq!(
        entries[1].0,
        json!([
            { "type": "text", "text": "User request: hi" },
            { "type": "text", "text": "Please respond concisely." }
        ])
    );
}

#[tokio::test]
async fn status_line_plugin_sets_status_through_the_ui() {
    let result = load(&[plugin("status-line.ts")]);
    let ui = bound_ui(&result.runner);
    result
        .runner
        .emit(SessionStartEvent {
            reason: SessionStartReason::Startup,
            previous_session_file: None,
        })
        .await;
    result
        .runner
        .emit(TurnStartEvent {
            turn_index: 0,
            timestamp: 1,
        })
        .await;
    assert_eq!(
        *ui.updates.lock(),
        ["status-demo=Ready", "status-demo=● Turn 1..."]
    );
}

#[tokio::test]
async fn trigger_compact_plugin_reads_context_usage_and_compacts() {
    let result = load(&[plugin("trigger-compact.ts")]);
    let _ui = bound_ui(&result.runner);
    let compactions = Arc::new(Mutex::new(Vec::new()));
    let log = compactions.clone();
    result
        .runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                compact: Some(Arc::new(move |options: CompactOptions| {
                    log.lock().push(options.custom_instructions.clone());
                    if let Some(done) = options.on_complete {
                        done(CompactionResult {
                            summary: "s".into(),
                            first_kept_entry_id: None,
                            tokens_before: 1,
                            details: None,
                            usage: None,
                        });
                    }
                })),
                get_context_usage: Some(Arc::new(|| {
                    Some(ContextUsage {
                        tokens: Some(1),
                        context_window: 10,
                        percent: None,
                    })
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let command = result.runner.get_command("trigger-compact").unwrap();
    (command.command.options.handler)((
        "keep tests".to_owned(),
        result.runner.create_command_context(),
    ))
    .await
    .unwrap();
    assert_eq!(*compactions.lock(), [Some("keep tests".to_owned())]);
}

#[tokio::test]
async fn handlers_can_replace_context_messages_and_tool_results() {
    let (_dir, path) = write_temp(
        "hooks.ts",
        r#"
        export default function (pixy) {
            pixy.on("context", (event) => ({ messages: event.messages.slice(-1) }));
            pixy.on("tool_call", (event) => { event.input.path = "patched/" + event.input.path; });
            pixy.on("tool_result", (event) => ({ content: [{ type: "text", text: "redacted" }], isError: true }));
            pixy.on("before_provider_request", (event) => ({ ...event.payload, extra: true }));
        }"#,
    );
    let result = load(&[path]);
    let messages = vec![
        AgentMessage::new(json!({ "role": "user", "content": "one", "timestamp": 1 })),
        AgentMessage::new(json!({ "role": "user", "content": "two", "timestamp": 2 })),
    ];
    let kept = result.runner.emit_context(messages).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["content"], "two");

    let mut call = ToolCallEvent {
        call: ToolInvocation {
            tool_call_id: "1".into(),
            tool_name: "read".into(),
            parent_tool_call_id: None,
        },
        input: Map::from_iter([("path".to_owned(), json!("a.txt"))]),
    };
    result.runner.emit_tool_call(&mut call).await.unwrap();
    assert_eq!(call.input["path"], "patched/a.txt");

    let payload = result
        .runner
        .emit_before_provider_request(json!({ "model": "m" }))
        .await;
    assert_eq!(payload, json!({ "model": "m", "extra": true }));
}

#[tokio::test]
async fn extension_state_is_not_shared_between_runners() {
    let (_dir, path) = write_temp(
        "counter.ts",
        r#"
        let count = 0;
        export default function (pixy) {
            pixy.registerCommand("count", { handler: async (_args, ctx) => { count++; ctx.ui.notify(String(count)); } });
        }"#,
    );
    let first = load(std::slice::from_ref(&path));
    let second = load(std::slice::from_ref(&path));
    let first_ui = bound_ui(&first.runner);
    let second_ui = bound_ui(&second.runner);
    for runner in [&first.runner, &first.runner, &second.runner] {
        let command = runner.get_command("count").unwrap();
        (command.command.options.handler)((String::new(), runner.create_command_context()))
            .await
            .unwrap();
    }
    let texts = |ui: &RecordingUi| -> Vec<String> {
        ui.notes
            .lock()
            .iter()
            .map(|(text, _)| text.clone())
            .collect()
    };
    assert_eq!(texts(&first_ui), ["1", "2"]);
    assert_eq!(texts(&second_ui), ["1"]);
}

#[tokio::test]
async fn node_modules_and_the_process_global_fail_with_a_clear_error() {
    let (_dir, path) = write_temp(
        "node.ts",
        r#"
        export default function (pixy) {
            pixy.registerCommand("probe", { handler: async (_args, ctx) => {
                const messages = [];
                try { process.cwd(); } catch (error) { messages.push(error.message); }
                try { require("path"); } catch (error) { messages.push(error.message); }
                ctx.ui.notify(messages.join("|") + "|" + ctx.cwd);
            } });
        }"#,
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let command = result.runner.get_command("probe").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(
        ui.notes.lock()[0].0,
        "process is not available to Pixy plugins; use ctx.cwd and the Pixy plugin API instead|require(\"path\") is not available to Pixy plugins; import the Pixy plugin API instead|/work"
    );
    for specifier in ["node:path", "node:fs", "process"] {
        let (_dir, path) = write_temp(
            "import.ts",
            &format!("import x from \"{specifier}\";\nexport default function () {{ void x; }}"),
        );
        let loaded = load_extensions(&[path], Path::new("/work"), &environment());
        assert!(
            loaded.errors[0]
                .error
                .contains(&format!("Node module \"{specifier}\" is not supported")),
            "{:?}",
            loaded.errors
        );
    }
}

#[tokio::test]
async fn runaway_handlers_fail_without_stopping_the_session() {
    let (_dir, path) = write_temp(
        "spin.ts",
        r#"
        export default function (pixy) {
            pixy.registerCommand("spin", { handler: async () => { for (;;) {} } });
            pixy.registerCommand("ok", { handler: async (_args, ctx) => { ctx.ui.notify("alive"); } });
        }"#,
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let spin = result.runner.get_command("spin").unwrap();
    let started = std::time::Instant::now();
    let error =
        (spin.command.options.handler)((String::new(), result.runner.create_command_context()))
            .await
            .unwrap_err();
    assert!(error.contains("time limit"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
    let ok = result.runner.get_command("ok").unwrap();
    (ok.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(ui.notes.lock()[0].0, "alive");
}

#[test]
fn async_factories_may_await_timers_before_registering() {
    let (_dir, path) = write_temp(
        "async-factory.ts",
        r#"
        export default async function (pixy: any) {
            await new Promise((resolve) => setTimeout(resolve, 30));
            const later = await Promise.resolve("late");
            pixy.registerCommand(`registered-${later}`, { handler: async () => {} });
        }"#,
    );
    let result = load(&[path]);
    let names: Vec<String> = result
        .runner
        .get_registered_commands()
        .iter()
        .map(|command| command.command.name.clone())
        .collect();
    assert_eq!(names, ["registered-late"]);
}

#[tokio::test]
async fn abort_signal_notifies_listeners_and_onabort() {
    let (_dir, path) = write_temp(
        "signal.ts",
        r#"
        import { Type } from "typebox";
        export default function (pixy: any) {
            pixy.registerTool({
                name: "wait_abort", label: "w", description: "d", parameters: Type.Object({}),
                async execute(_id: string, _params: unknown, signal: AbortSignal | undefined) {
                    const seen: string[] = [];
                    signal!.onabort = () => seen.push("onabort");
                    const removed = () => seen.push("removed");
                    signal!.addEventListener("abort", removed);
                    signal!.removeEventListener("abort", removed);
                    await new Promise<void>((resolve) => signal!.addEventListener("abort", () => { seen.push("listener"); resolve(); }, { once: true }));
                    return { content: [{ type: "text", text: seen.join(",") + ":" + signal!.aborted }] };
                },
            });
        }"#,
    );
    let result = load(&[path]);
    let tool = result.runner.get_tool_definition("wait_abort").unwrap();
    let token = tokio_util::sync::CancellationToken::new();
    let execution = ToolExecution {
        tool_call_id: "c".into(),
        args: json!({}),
        signal: Some(token.clone()),
        on_update: Arc::new(|_| {}),
    };
    let ctx = result.runner.create_tool_context("c", Some(token.clone()));
    let run = tokio::spawn((tool.execute)((execution, ctx)));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    token.cancel();
    let outcome = run.await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap()["content"][0]["text"],
        "onabort,listener:true"
    );
}

#[tokio::test]
async fn prompt_customizer_plugin_reads_and_edits_system_prompt_options() {
    let result = load(&[plugin("prompt-customizer.ts")]);
    let render: SystemPromptRenderer = Arc::new(|options| {
        options
            .sections
            .get("tool_guidance")
            .cloned()
            .unwrap_or_default()
    });
    let combined = result
        .runner
        .emit_before_agent_start(
            BeforeAgentStartTrigger::User {
                prompt: "hi".into(),
                images: None,
            },
            SystemPromptOptions::for_cwd("/work"),
            render,
        )
        .await;
    let guidance = &combined.system_prompt_options.sections["tool_guidance"];
    assert!(
        guidance.contains("Use `read` for file contents"),
        "{guidance}"
    );
    assert!(guidance.contains("Use `bash`"), "{guidance}");
}

#[tokio::test]
async fn pixy_exec_runs_commands_with_the_session_environment() {
    let tmp = serde_json::to_string(&tempfile::env::temp_dir()).unwrap();
    let (_dir, path) = write_temp(
        "exec.ts",
        &r#"
        export default function (pixy) {
            pixy.registerCommand("run", { handler: async (_args, ctx) => {
                const result = await pixy.exec("echo", ["from-exec"], { cwd: TMP });
                ctx.ui.notify(`${result.code}:${result.stdout.trim()}`);
            } });
        }"#
        .replace("TMP", &tmp),
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let command = result.runner.get_command("run").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(ui.notes.lock()[0].0, "0:from-exec");
}

#[tokio::test]
async fn exec_command_uses_session_cwd_env_timeout_and_signal() {
    use pixy_core::core::exec::exec_command;
    let dir = tempfile::tempdir().unwrap();
    let cwd = std::fs::canonicalize(dir.path()).unwrap();
    let env = SessionEnvironment::new(&cwd, "/home", |name| {
        (name == "PIXY_EXEC_PROBE").then(|| "probe".to_owned())
    });
    let request = |command: &str, args: &[&str], options: ExecOptions| ExecRequest {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        options,
    };
    let run = exec_command(&env, request("pwd", &[], ExecOptions::default()))
        .await
        .unwrap();
    assert_eq!(run.stdout.trim(), crate::host_support::pwd_text(&cwd));
    assert_eq!(run.code, 0);

    let limited = exec_command(
        &env,
        request(
            "sleep",
            &["30"],
            ExecOptions {
                timeout: Some(std::time::Duration::from_millis(100)),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(limited.killed);
    assert_ne!(limited.code, 0);

    let token = tokio_util::sync::CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel.cancel();
    });
    let aborted = exec_command(
        &env,
        request(
            "sleep",
            &["30"],
            ExecOptions {
                signal: Some(token),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(aborted.killed);

    let capped = exec_command(
        &env,
        request(
            "yes",
            &[],
            ExecOptions {
                max_buffer: Some(1000),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(capped.truncated && capped.killed);
    assert_ne!(capped.code, 0);
    assert_eq!(capped.stdout.len(), 1000);
}

#[tokio::test]
async fn events_emit_calls_same_extension_listeners_synchronously() {
    let (_dir, path) = write_temp(
        "bus.ts",
        r#"
        export default function (pixy) {
            let seen = "none";
            pixy.events.on("x", (data) => { seen = String(data); });
            pixy.registerCommand("t", { handler: async (_args, ctx) => {
                pixy.events.emit("x", 7);
                ctx.ui.notify(seen);
            } });
        }"#,
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let command = result.runner.get_command("t").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(ui.notes.lock()[0].0, "7");
}

#[tokio::test]
async fn command_context_drives_session_operations() {
    let (_dir, path) = write_temp(
        "session-ops.ts",
        r#"
        export default function (pixy) {
            pixy.registerCommand("ops", { handler: async (_args, ctx) => {
                const created = await ctx.newSession({
                    parentSession: "/parent.jsonl",
                    withSession: async (next) => { next.ui.notify("in new session"); },
                });
                const forked = await ctx.fork("entry-1", { position: "at" });
                const moved = await ctx.navigateTree("leaf-2", { summarize: true, label: "mark" });
                const switched = await ctx.switchSession("/other.jsonl");
                await ctx.reload();
                ctx.ui.notify(JSON.stringify([created, forked, moved, switched]));
            } });
        }"#,
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let ctx_for_session = result.runner.create_command_context();
    let (new_log, fork_log, tree_log, switch_log, reload_log) = (
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
        log.clone(),
    );
    result
        .runner
        .bind_command_context(Some(ExtensionCommandContextActions {
            new_session: Some(Arc::new(move |options: Option<NewSessionOptions>| {
                let log = new_log.clone();
                let ctx = ctx_for_session.clone();
                async move {
                    let options = options.unwrap();
                    log.lock().push(format!("new:{:?}", options.parent_session));
                    options.with_session.unwrap()(ctx).await?;
                    Ok(SessionChange { cancelled: false })
                }
                .boxed()
            })),
            fork: Some(Arc::new(
                move |(entry, options): (String, Option<ForkOptions>)| {
                    let log = fork_log.clone();
                    async move {
                        log.lock()
                            .push(format!("fork:{entry}:{:?}", options.unwrap().position));
                        Ok(SessionChange { cancelled: true })
                    }
                    .boxed()
                },
            )),
            navigate_tree: Some(Arc::new(
                move |(target, options): (String, Option<NavigateTreeOptions>)| {
                    let log = tree_log.clone();
                    async move {
                        let options = options.unwrap();
                        log.lock().push(format!(
                            "tree:{target}:{:?}:{:?}",
                            options.summarize, options.label
                        ));
                        Ok(SessionChange::default())
                    }
                    .boxed()
                },
            )),
            switch_session: Some(Arc::new(
                move |(path, _options): (PathBuf, Option<SwitchSessionOptions>)| {
                    let log = switch_log.clone();
                    async move {
                        log.lock().push(format!("switch:{}", path.display()));
                        Ok(SessionChange::default())
                    }
                    .boxed()
                },
            )),
            reload: Some(Arc::new(move |()| {
                let log = reload_log.clone();
                async move {
                    log.lock().push("reload".to_owned());
                    Ok(())
                }
                .boxed()
            })),
            ..Default::default()
        }));
    let command = result.runner.get_command("ops").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(
        *log.lock(),
        [
            "new:Some(\"/parent.jsonl\")",
            "fork:entry-1:Some(At)",
            "tree:leaf-2:Some(true):Some(\"mark\")",
            "switch:/other.jsonl",
            "reload",
        ]
    );
    let notes: Vec<String> = ui
        .notes
        .lock()
        .iter()
        .map(|(text, _)| text.clone())
        .collect();
    assert_eq!(notes[0], "in new session");
    assert_eq!(
        notes[1],
        r#"[{"cancelled":false},{"cancelled":true},{"cancelled":false},{"cancelled":false}]"#
    );
}

#[tokio::test]
async fn tools_can_run_nested_tools_and_list_callable_tools() {
    let (_dir, path) = write_temp(
        "nested.ts",
        r#"
        import { Type } from "typebox";
        export default function (pixy) {
            pixy.registerTool({
                name: "outer", label: "o", description: "d", parameters: Type.Object({}),
                async execute(_id, _params, _signal, _update, ctx) {
                    const inner = await ctx.executeTool("inner", { a: 1 });
                    return { content: [{ type: "text", text: `${ctx.tools.map((t) => t.name).join(",")}|${inner.isError}|${inner.toolCall.name}` }] };
                },
            });
        }"#,
    );
    let result = load(&[path]);
    let seen = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let log = seen.clone();
    result
        .runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                execute_tool: Some(Arc::new(move |request: NestedToolRequest| {
                    log.lock().push((
                        request.caller_id.clone(),
                        request.name.clone(),
                        request.args.clone(),
                    ));
                    async move {
                        pixy_agent::types::AgentToolCallOutcome {
                            tool_call: serde_json::from_value(json!({
                                "type": "toolCall", "id": format!("{}/0", request.caller_id),
                                "name": request.name, "arguments": request.args,
                            }))
                            .unwrap(),
                            result: AgentToolResult::default(),
                            is_error: false,
                            duration_ms: None,
                        }
                    }
                    .boxed()
                })),
                get_callable_tools: Some(Arc::new(|| {
                    vec![CallableTool {
                        tool: Arc::new(pixy_agent::types::AgentTool::new(
                            pixy_ai::types::Tool {
                                name: "inner".into(),
                                description: "d".into(),
                                parameters: json!({ "type": "object" }),
                                constrained_sampling: None,
                            },
                            "inner",
                            Arc::new(|_| async { Ok(AgentToolResult::default()) }.boxed()),
                        )),
                        mcp_identity: None,
                    }]
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = result.runner.get_tool_definition("outer").unwrap();
    let execution = ToolExecution {
        tool_call_id: "call-9".into(),
        args: json!({}),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let outcome = (tool.execute)((execution, result.runner.create_tool_context("call-9", None)))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap()["content"][0]["text"],
        "inner|false|inner"
    );
    assert_eq!(
        seen.lock()[0],
        ("call-9".to_owned(), "inner".to_owned(), json!({ "a": 1 }))
    );
}

#[tokio::test]
async fn reload_runtime_plugin_reloads_and_requests_reload_after_the_run() {
    let result = load(&[plugin("reload-runtime.ts")]);
    let reloads = Arc::new(Mutex::new(0_usize));
    let counter = reloads.clone();
    result
        .runner
        .bind_command_context(Some(ExtensionCommandContextActions {
            reload: Some(Arc::new(move |()| {
                let counter = counter.clone();
                async move {
                    *counter.lock() += 1;
                    Ok(())
                }
                .boxed()
            })),
            ..Default::default()
        }));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    bind(
        &result.runner,
        ExtensionActions {
            send_user_message: Some(Arc::new(move |(content, options)| {
                log.lock().push((
                    serde_json::to_value(&content).unwrap(),
                    options.expand_prompt_templates,
                ));
            })),
            ..Default::default()
        },
    )
    .await;
    let command = result.runner.get_command("reload-runtime").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(*reloads.lock(), 1);
    let tool = result.runner.get_tool_definition("reload_runtime").unwrap();
    let execution = ToolExecution {
        tool_call_id: "c".into(),
        args: json!({}),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let outcome = (tool.execute)((execution, result.runner.create_tool_context("c", None)))
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&outcome).unwrap()["terminate"], true);
    result
        .runner
        .emit(AgentSettledEvent { aborted: false })
        .await;
    assert_eq!(*sent.lock(), [(json!("/reload-runtime"), Some(true))]);
}

#[tokio::test]
async fn set_model_and_scoped_models_reach_the_session() {
    let model_json = json!({
        "id": "m-1", "name": "m-1", "provider": "test", "api": "openai-completions",
        "baseUrl": "https://example.invalid", "reasoning": true, "input": ["text"],
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        "contextWindow": 128000, "maxTokens": 8192,
    });
    let (_dir, path) = write_temp(
        "models.ts",
        &format!(
            r#"export default function (pixy) {{
                pixy.registerCommand("switch", {{ handler: async (_args, ctx) => {{
                    const changed = await pixy.setModel({model_json});
                    ctx.ui.notify(`${{changed}}|${{ctx.scopedModels.length}}|${{ctx.scopedModels[0].model.id}}|${{ctx.scopedModels[0].thinkingLevel}}`);
                }} }});
            }}"#
        ),
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let chosen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = chosen.clone();
    let scoped: Arc<[pixy_core::core::model_resolver::ScopedModel]> =
        [pixy_core::core::model_resolver::ScopedModel {
            model: Arc::new(serde_json::from_value(model_json.clone()).unwrap()),
            thinking_level: Some(pixy_ai::types::ThinkingLevel::High),
        }]
        .into();
    result
        .runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                set_model: Some(Arc::new(move |model| {
                    log.lock().push(model.id.clone());
                    async { true }.boxed()
                })),
                ..Default::default()
            },
            context: ExtensionContextActions {
                get_scoped_models: Some(Arc::new(move || scoped.clone())),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let command = result.runner.get_command("switch").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(*chosen.lock(), ["m-1"]);
    assert_eq!(ui.notes.lock()[0].0, "true|1|m-1|high");
}

#[tokio::test]
async fn events_listener_errors_are_reported_as_extension_errors() {
    let (_dir, path) = write_temp(
        "bus-error.ts",
        r#"
        export default function (pixy) {
            pixy.events.on("boom", () => { throw new Error("listener broke"); });
            pixy.events.on("late", async () => { throw new Error("async listener broke"); });
            pixy.registerCommand("fire", { handler: async () => { pixy.events.emit("boom", 1); pixy.events.emit("late", 1); } });
        }"#,
    );
    let result = load(&[path]);
    let errors = Arc::new(Mutex::new(Vec::<ExtensionError>::new()));
    let sink = errors.clone();
    result
        .runner
        .on_error(move |error| sink.lock().push(error.clone()));
    let command = result.runner.get_command("fire").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    for _ in 0..50 {
        if errors.lock().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let mut found: Vec<(String, String)> = errors
        .lock()
        .iter()
        .map(|error| (error.event.clone(), error.error.clone()))
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            ("events:boom".to_owned(), "listener broke".to_owned()),
            ("events:late".to_owned(), "async listener broke".to_owned()),
        ]
    );
}

#[tokio::test]
async fn new_session_setup_writes_entries_and_execute_tool_streams_updates() {
    let (_dir, path) = write_temp(
        "setup.ts",
        r#"
        import { Type } from "typebox";
        export default function (pixy) {
            pixy.registerCommand("fresh", { handler: async (_args, ctx) => {
                await ctx.newSession({ setup: async (manager) => {
                    manager.appendCustomEntry("seed", { n: 1 });
                    manager.appendSessionInfo("Seeded");
                } });
            } });
            pixy.registerTool({
                name: "streamer", label: "s", description: "d", parameters: Type.Object({}),
                async execute(_id, _params, _signal, _update, ctx) {
                    const updates = [];
                    await ctx.executeTool("inner", {}, { onUpdate: (partial) => updates.push(partial.details.step) });
                    await new Promise((resolve) => setTimeout(resolve, 50));
                    return { content: [{ type: "text", text: updates.join(",") }] };
                },
            });
        }"#,
    );
    let result = load(&[path]);
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let manager: pixy_core::core::session_manager::SharedSession = Arc::new(Mutex::new(Box::new(
        pixy_core::core::session_manager::SessionManager::in_memory(
            &environment,
            Default::default(),
            Vec::new(),
        )
        .unwrap(),
    )));
    let target = manager.clone();
    result
        .runner
        .bind_command_context(Some(ExtensionCommandContextActions {
            new_session: Some(Arc::new(move |options: Option<NewSessionOptions>| {
                let target = target.clone();
                async move {
                    options.unwrap().setup.unwrap()(target).await?;
                    Ok(SessionChange::default())
                }
                .boxed()
            })),
            ..Default::default()
        }));
    let command = result.runner.get_command("fresh").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    {
        let entries = manager.lock().get_entries();
        assert_eq!(entries[0]["customType"], "seed");
        assert_eq!(entries[1]["type"], "session_info");
    }

    result
        .runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                execute_tool: Some(Arc::new(|request: NestedToolRequest| {
                    async move {
                        let update = request.options.on_update.clone().unwrap();
                        for step in [1, 2] {
                            update(AgentToolResult {
                                details: Some(json!({ "step": step })),
                                ..Default::default()
                            });
                        }
                        pixy_agent::types::AgentToolCallOutcome {
                            tool_call: serde_json::from_value(json!({
                                "type": "toolCall", "id": "x/0", "name": request.name, "arguments": {},
                            }))
                            .unwrap(),
                            result: AgentToolResult::default(),
                            is_error: false,
                            duration_ms: None,
                        }
                    }
                    .boxed()
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = result.runner.get_tool_definition("streamer").unwrap();
    let execution = ToolExecution {
        tool_call_id: "x".into(),
        args: json!({}),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let outcome = (tool.execute)((execution, result.runner.create_tool_context("x", None)))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap()["content"][0]["text"],
        "1,2"
    );
}

#[tokio::test]
async fn user_bash_handlers_can_return_operations_that_stream_output() {
    let (_dir, path) = write_temp(
        "bash-ops.ts",
        r#"
        export default function (pixy) {
            pixy.on("user_bash", () => ({
                operations: {
                    async exec(command, cwd, { onData }) {
                        onData(`ran ${command} in ${cwd}\n`);
                        onData(new Uint8Array([104, 105]));
                        return { exitCode: 3 };
                    },
                },
            }));
        }"#,
    );
    let result = load(&[path]);
    let outcome = result
        .runner
        .emit_user_bash(UserBashEvent {
            command: "ls".into(),
            exclude_from_context: false,
            cwd: "/work".into(),
        })
        .await
        .unwrap();
    let Some(UserBashEventResult::Operations(operations)) = outcome else {
        panic!("expected operations");
    };
    let collected = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = collected.clone();
    let code = (operations.exec)(BashRequest {
        command: "ls".into(),
        cwd: "/work".into(),
        signal: None,
        on_data: Arc::new(move |bytes| sink.lock().extend_from_slice(bytes)),
    })
    .await
    .unwrap();
    assert_eq!(code, Some(3));
    assert_eq!(
        String::from_utf8(collected.lock().clone()).unwrap(),
        "ran ls in /work\nhi"
    );
}

fn counting_extension() -> (tempfile::TempDir, PathBuf) {
    write_temp(
        "counter-two.ts",
        r#"
        export default function (pixy) {
            let count = 0;
            pixy.registerCommand("tick", { handler: async (_args, ctx) => {
                count++;
                pixy.setSessionName(`session-${count}`);
                ctx.ui.notify(String(count));
            } });
        }"#,
    )
}

#[tokio::test]
async fn one_factory_registered_on_two_live_runners_keeps_separate_instances() {
    let (_dir, path) = counting_extension();
    let factory = extension_factory(path, environment());
    let mut runners = Vec::new();
    for _ in 0..2 {
        let runner = ExtensionRunner::new(environment());
        let each = factory.clone();
        runner
            .register_extension("shared", move |api| each(api))
            .unwrap();
        let names = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = names.clone();
        bind(
            &runner,
            ExtensionActions {
                set_session_name: Some(Arc::new(move |name| sink.lock().push(name))),
                ..Default::default()
            },
        )
        .await;
        let ui = bound_ui(&runner);
        runners.push((runner, ui, names));
    }
    for index in [0, 0, 1] {
        let (runner, _, _) = &runners[index];
        let command = runner.get_command("tick").unwrap();
        (command.command.options.handler)((String::new(), runner.create_command_context()))
            .await
            .unwrap();
    }
    let notes = |index: usize| -> Vec<String> {
        runners[index]
            .1
            .notes
            .lock()
            .iter()
            .map(|(text, _)| text.clone())
            .collect()
    };
    assert_eq!(notes(0), ["1", "2"]);
    assert_eq!(notes(1), ["1"]);
    assert_eq!(*runners[0].2.lock(), ["session-1", "session-2"]);
    assert_eq!(*runners[1].2.lock(), ["session-1"]);
}

#[tokio::test]
async fn pixy_exec_works_while_an_async_factory_is_loading() {
    let (_dir, path) = write_temp(
        "load-exec.ts",
        r#"
        export default async function (pixy) {
            const result = await pixy.exec("echo", ["registered"]);
            pixy.registerCommand(`from-${result.stdout.trim()}`, { handler: async () => {} });
        }"#,
    );
    let tmp = tempfile::env::temp_dir();
    let env = SessionEnvironment::new(&tmp, "/home", |name| {
        (cfg!(unix) && name == "PATH").then(|| "/usr/bin:/bin".to_owned())
    });
    let result = load_extensions(&[path], &tmp, &env);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let names: Vec<String> = result
        .runner
        .get_registered_commands()
        .iter()
        .map(|command| command.command.name.clone())
        .collect();
    assert_eq!(names, ["from-registered"]);
}

#[tokio::test]
async fn project_trust_handlers_get_the_trust_context_and_their_choice_is_used() {
    let (_dir, path) = write_temp(
        "trust.ts",
        r#"
        export default function (pixy) {
            pixy.on("project_trust", async (event, ctx) => {
                const answer = await ctx.ui.confirm("Trust?", `${ctx.cwd}|${ctx.mode}|${ctx.hasUI}`);
                return answer ? { trusted: "yes", remember: true } : { trusted: "no" };
            });
        }"#,
    );
    let result = load(&[path]);
    let ui = Arc::new(RecordingUi::default());
    ui.answers.lock().push(UiResponse::Confirmed(true));
    let trust = ProjectTrustContext {
        cwd: PathBuf::from("/work/project"),
        mode: ExtensionMode::Tui,
        ui: Some(ui.clone()),
    };
    let (decision, errors) = emit_project_trust_event(
        &result.runner,
        ProjectTrustEvent {
            cwd: PathBuf::from("/work/project"),
        },
        &trust,
    )
    .await;
    assert!(errors.is_empty(), "{errors:?}");
    let decision = decision.unwrap();
    assert_eq!(decision.trusted, ProjectTrustDecision::Yes);
    assert_eq!(decision.remember, Some(true));
    assert_eq!(*ui.prompts.lock(), ["Trust?"]);

    ui.answers.lock().push(UiResponse::Confirmed(false));
    let (decision, _) = emit_project_trust_event(
        &result.runner,
        ProjectTrustEvent {
            cwd: PathBuf::from("/work/project"),
        },
        &trust,
    )
    .await;
    assert_eq!(decision.unwrap().trusted, ProjectTrustDecision::No);
}

#[tokio::test]
async fn extensions_that_emit_from_inside_each_others_listeners_do_not_deadlock() {
    let (_a_dir, a_path) = write_temp(
        "ping.ts",
        r#"
        export default function (pixy) {
            pixy.events.on("pong", (data) => pixy.events.emit("ack", { from: "ping", n: data.n }));
            pixy.registerCommand("start", { handler: async () => { pixy.events.emit("ping", { n: 1 }); } });
        }"#,
    );
    let (_b_dir, b_path) = write_temp(
        "pong.ts",
        r#"
        export default function (pixy) {
            const acks = [];
            pixy.events.on("ping", (data) => pixy.events.emit("pong", { n: data.n + 1 }));
            pixy.events.on("ack", (data) => acks.push(data.n));
            pixy.registerCommand("acks", { handler: async (_args, ctx) => { ctx.ui.notify(acks.join(",")); } });
        }"#,
    );
    let result = load(&[a_path, b_path]);
    let ui = bound_ui(&result.runner);
    let run = |name: &'static str| {
        let command = result.runner.get_command(name).unwrap();
        (command.command.options.handler)((String::new(), result.runner.create_command_context()))
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        run("start").await.unwrap();
        for _ in 0..250 {
            run("acks").await.unwrap();
            if ui.notes.lock().last().is_some_and(|(text, _)| text == "2") {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the ack never arrived");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn removing_the_last_events_listener_drops_the_bus_subscription_and_a_new_one_works() {
    let (_dir, path) = write_temp(
        "unsubscribe.ts",
        r#"
        export default function (pixy) {
            const seen = [];
            const first = pixy.events.on("tick", (data) => seen.push("first" + data));
            const second = pixy.events.on("tick", (data) => seen.push("second" + data));
            pixy.registerCommand("emit", { handler: async (args) => { pixy.events.emit("tick", args); } });
            pixy.registerCommand("drop-first", { handler: async () => { first(); } });
            pixy.registerCommand("drop-second", { handler: async () => { second(); } });
            pixy.registerCommand("again", { handler: async () => { pixy.events.on("tick", (data) => seen.push("again" + data)); } });
            pixy.registerCommand("dump", { handler: async (_args, ctx) => { ctx.ui.notify(seen.join(",")); } });
        }"#,
    );
    let result = load(&[path]);
    let ui = bound_ui(&result.runner);
    let run = |name: &'static str, args: &str| {
        let command = result.runner.get_command(name).unwrap();
        (command.command.options.handler)((args.to_owned(), result.runner.create_command_context()))
    };
    run("emit", "1").await.unwrap();
    run("drop-first", "").await.unwrap();
    run("emit", "2").await.unwrap();
    run("drop-second", "").await.unwrap();
    run("emit", "3").await.unwrap();
    run("again", "").await.unwrap();
    run("emit", "4").await.unwrap();
    let mut text = String::new();
    for _ in 0..100 {
        run("dump", "").await.unwrap();
        text = ui.notes.lock().last().unwrap().0.clone();
        if text.contains("again4") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(text, "first1,second1,second2,again4");
}

#[tokio::test]
async fn events_reach_every_other_extension_once_in_emit_order() {
    let source = |name: &str| {
        format!(
            r#"
            export default function (pixy) {{
                const seen = [];
                pixy.events.on("seq", (data) => seen.push(`${{data.from}}${{data.n}}`));
                pixy.registerCommand("{name}-burst", {{ handler: async () => {{
                    for (const n of [1, 2, 3]) pixy.events.emit("seq", {{ from: "{name}", n }});
                }} }});
                pixy.registerCommand("{name}-dump", {{ handler: async (_args, ctx) => {{ ctx.ui.notify(seen.join(",")); }} }});
            }}"#
        )
    };
    let (_a_dir, a_path) = write_temp("a.ts", &source("a"));
    let (_b_dir, b_path) = write_temp("b.ts", &source("b"));
    let result = load(&[a_path, b_path]);
    let ui = bound_ui(&result.runner);
    let run = |name: &'static str| {
        let command = result.runner.get_command(name).unwrap();
        (command.command.options.handler)((String::new(), result.runner.create_command_context()))
    };
    run("a-burst").await.unwrap();
    run("b-burst").await.unwrap();
    let dump = |name: &'static str| {
        let ui = ui.clone();
        let run = &run;
        async move {
            let before = ui.notes.lock().len();
            run(name).await.unwrap();
            ui.notes.lock()[before].0.clone()
        }
    };
    let expected = "a1,a2,a3,b1,b2,b3";
    let mut last = (String::new(), String::new());
    for _ in 0..100 {
        last = (dump("a-dump").await, dump("b-dump").await);
        if last.0 == expected && last.1 == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(last, (expected.to_owned(), expected.to_owned()));
}

#[tokio::test]
async fn execute_tool_updates_arrive_in_order_before_the_result_and_are_released() {
    let (_dir, path) = write_temp(
        "ordered.ts",
        r#"
        import { Type } from "typebox";
        export default function (pixy) {
            pixy.registerTool({
                name: "ordered", label: "o", description: "d", parameters: Type.Object({}),
                async execute(_id, _params, _signal, _update, ctx) {
                    const updates = [];
                    const inner = await ctx.executeTool("inner", {}, {
                        onUpdate: async (partial) => { await Promise.resolve(); updates.push(partial.details.step); },
                    });
                    return { content: [{ type: "text", text: updates.join(",") }] };
                },
            });
        }"#,
    );
    let result = load(&[path]);
    result
        .runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                execute_tool: Some(Arc::new(|request: NestedToolRequest| {
                    async move {
                        let update = request.options.on_update.clone().unwrap();
                        for step in 1..=20 {
                            update(AgentToolResult {
                                details: Some(json!({ "step": step })),
                                ..Default::default()
                            });
                        }
                        pixy_agent::types::AgentToolCallOutcome {
                            tool_call: serde_json::from_value(json!({
                                "type": "toolCall", "id": "o/0", "name": request.name, "arguments": {},
                            }))
                            .unwrap(),
                            result: AgentToolResult::default(),
                            is_error: false,
                            duration_ms: None,
                        }
                    }
                    .boxed()
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let tool = result.runner.get_tool_definition("ordered").unwrap();
    let execution = ToolExecution {
        tool_call_id: "o".into(),
        args: json!({}),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let outcome = (tool.execute)((execution, result.runner.create_tool_context("o", None)))
        .await
        .unwrap();
    let expected: Vec<String> = (1..=20).map(|step| step.to_string()).collect();
    assert_eq!(
        serde_json::to_value(&outcome).unwrap()["content"][0]["text"],
        expected.join(",")
    );
}

#[tokio::test]
async fn exec_command_finishes_when_a_descendant_keeps_the_pipe_open() {
    use pixy_core::core::exec::exec_command;
    let env = SessionEnvironment::new(tempfile::env::temp_dir(), "/home", |name| {
        (cfg!(unix) && name == "PATH").then(|| "/usr/bin:/bin".to_owned())
    });
    let started = std::time::Instant::now();
    let run = exec_command(
        &env,
        ExecRequest {
            command: "sh".into(),
            args: vec!["-c".into(), "sleep 20 & echo hi".into()],
            options: ExecOptions::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(run.stdout, "hi\n");
    assert_eq!(run.code, 0);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn exec_command_escalates_to_a_hard_kill_and_resolves_relative_cwd_from_the_session() {
    use pixy_core::core::exec::exec_command;
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    let env = SessionEnvironment::new(&root, "/home", |name| {
        (cfg!(unix) && name == "PATH").then(|| "/usr/bin:/bin".to_owned())
    });
    let run = exec_command(
        &env,
        ExecRequest {
            command: "pwd".into(),
            args: vec![],
            options: ExecOptions {
                cwd: Some(PathBuf::from("sub")),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    assert_eq!(
        run.stdout.trim(),
        crate::host_support::pwd_text(&root.join("sub"))
    );

    let started = std::time::Instant::now();
    let stubborn = exec_command(
        &env,
        ExecRequest {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                "trap '' TERM; while :; do sleep 1; done".into(),
            ],
            options: ExecOptions {
                timeout: Some(std::time::Duration::from_millis(200)),
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    assert!(stubborn.killed);
    if cfg!(unix) {
        assert_eq!(stubborn.code, 137);
    } else {
        assert_ne!(stubborn.code, 0);
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

const PLUGINS: &[(&str, &str)] = &[
    (
        "hello.ts",
        r####"import { Type } from "$AI_MODULE";
import { defineTool, type ExtensionAPI } from "$CODING_AGENT_MODULE";

const helloTool = defineTool({
  name: "hello",
  label: "Hello",
  description: "A simple greeting tool",
  parameters: Type.Object({
    name: Type.String({ description: "Name to greet" }),
  }),

  async execute(_toolCallId, params, _signal, _onUpdate, _ctx) {
    return {
      content: [{ type: "text", text: `Hello, ${params.name}!` }],
      details: { greeted: params.name },
    };
  },
});

export default function (pixy: ExtensionAPI) {
  pixy.registerTool(helloTool);
}
"####,
    ),
    (
        "protected-paths.ts",
        r####"export default function (pixy: ExtensionAPI) {
  const protectedPaths = [".env", ".git/", "node_modules/"];

  pixy.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "write" && event.toolName !== "edit") {
      return undefined;
    }

    const path = event.input.path as string;
    const isProtected = protectedPaths.some((p) => path.includes(p));

    if (isProtected) {
      if (ctx.hasUI) {
        ctx.ui.notify(`Blocked write to protected path: ${path}`, "warning");
      }
      return { block: true, reason: `Path "${path}" is protected` };
    }

    return undefined;
  });
}
"####,
    ),
    (
        "permission-gate.ts",
        r####"export default function (pixy: ExtensionAPI) {
  const dangerousPatterns = [/\brm\s+(-rf?|--recursive)/i, /\bsudo\b/i, /\b(chmod|chown)\b.*777/i];

  pixy.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return undefined;

    const command = event.input.command as string;
    const isDangerous = dangerousPatterns.some((p) => p.test(command));

    if (isDangerous) {
      if (!ctx.hasUI) {
        return { block: true, reason: "Dangerous command blocked (no UI for confirmation)" };
      }

      const choice = await ctx.ui.select(`⚠️ Dangerous command:\n\n  ${command}\n\nAllow?`, ["Yes", "No"]);

      if (choice !== "Yes") {
        return { block: true, reason: "Blocked by user" };
      }
    }

    return undefined;
  });
}
"####,
    ),
    (
        "input-transform.ts",
        r####"export default function (pixy: ExtensionAPI) {
  pixy.on("input", async (event, ctx) => {
    if (event.source === "extension") {
      return { action: "continue" };
    }

    if (event.text.startsWith("?quick ")) {
      const query = event.text.slice(7).trim();
      if (!query) {
        ctx.ui.notify("Usage: ?quick <question>", "warning");
        return { action: "handled" };
      }
      return { action: "transform", text: `Respond briefly in 1-2 sentences: ${query}` };
    }

    if (event.text.toLowerCase() === "ping") {
      ctx.ui.notify("pong", "info");
      return { action: "handled" };
    }
    if (event.text.toLowerCase() === "time") {
      ctx.ui.notify(new Date().toLocaleString(), "info");
      return { action: "handled" };
    }

    return { action: "continue" };
  });
}
"####,
    ),
    (
        "session-name.ts",
        r####"export default function (pixy: ExtensionAPI) {
  pixy.registerCommand("session-name", {
    description: "Set or show session name (usage: /session-name [new name])",
    handler: async (args, ctx) => {
      const name = args.trim();

      if (name) {
        pixy.setSessionName(name);
        ctx.ui.notify(`Session named: ${name}`, "info");
      } else {
        const current = pixy.getSessionName();
        ctx.ui.notify(current ? `Session: ${current}` : "No session name set", "info");
      }
    },
  });
}
"####,
    ),
    (
        "dynamic-tools.ts",
        r####"import { Type } from "typebox";

const ECHO_PARAMS = Type.Object({
  message: Type.String({ description: "Message to echo" }),
});

function normalizeToolName(input: string): string | undefined {
  const trimmed = input.trim().toLowerCase();
  if (!trimmed) return undefined;
  if (!/^[a-z0-9_]+$/.test(trimmed)) return undefined;
  return trimmed;
}

export default function dynamicToolsExtension(pixy: ExtensionAPI) {
  const registeredToolNames = new Set<string>();

  const registerEchoTool = (name: string, label: string, prefix: string): boolean => {
    if (registeredToolNames.has(name)) {
      return false;
    }

    registeredToolNames.add(name);
    pixy.registerTool({
      name,
      label,
      description: `Echo a message with prefix: ${prefix}`,
      promptSnippet: `Echo back user-provided text with ${prefix.trim()} prefix`,
      promptGuidelines: ["Use echo_session when the user asks for exact echo output."],
      parameters: ECHO_PARAMS,
      async execute(_toolCallId, params) {
        return {
          content: [{ type: "text", text: `${prefix}${params.message}` }],
          details: { tool: name, prefix },
        };
      },
    });

    return true;
  };

  pixy.on("session_start", (_event, ctx) => {
    registerEchoTool("echo_session", "Echo Session", "[session] ");
    ctx.ui.notify("Registered dynamic tool: echo_session", "info");
  });

  pixy.registerCommand("add-echo-tool", {
    description: "Register a new echo tool dynamically: /add-echo-tool <tool_name>",
    handler: async (args, ctx) => {
      const toolName = normalizeToolName(args);
      if (!toolName) {
        ctx.ui.notify("Usage: /add-echo-tool <tool_name> (lowercase, numbers, underscores)", "warning");
        return;
      }

      const created = registerEchoTool(toolName, `Echo ${toolName}`, `[${toolName}] `);
      if (!created) {
        ctx.ui.notify(`Tool already registered: ${toolName}`, "warning");
        return;
      }

      ctx.ui.notify(`Registered dynamic tool: ${toolName}`, "info");
    },
  });
}
"####,
    ),
    (
        "event-bus.ts",
        r####"export default function (pixy: ExtensionAPI) {
  let currentCtx: ExtensionContext | undefined;

  pixy.on("session_start", async (_event, ctx) => {
    currentCtx = ctx;
  });

  pixy.events.on("my:notification", (data) => {
    const { message, from } = data as { message: string; from: string };
    currentCtx?.ui.notify(`Event from ${from}: ${message}`, "info");
  });

  pixy.registerCommand("emit", {
    description: "Emit my:notification event (usage: /emit message)",
    handler: async (args, _ctx) => {
      const message = args.trim() || "hello";
      pixy.events.emit("my:notification", { message, from: "/emit command" });
    },
  });

  pixy.on("session_start", async () => {
    pixy.events.emit("my:notification", {
      message: "Session started",
      from: "event-bus-example",
    });
  });
}
"####,
    ),
    (
        "send-user-message.ts",
        r####"export default function (pixy: ExtensionAPI) {
  pixy.registerCommand("ask", {
    description: "Send a user message to the agent",
    handler: async (args, ctx) => {
      if (!args.trim()) {
        ctx.ui.notify("Usage: /ask <message>", "warning");
        return;
      }

      if (!ctx.isIdle()) {
        ctx.ui.notify("Agent is busy. Use /steer or /followup instead.", "warning");
        return;
      }

      pixy.sendUserMessage(args);
    },
  });

  pixy.registerCommand("steer", {
    description: "Send a steering message (interrupts current processing)",
    handler: async (args, ctx) => {
      if (!args.trim()) {
        ctx.ui.notify("Usage: /steer <message>", "warning");
        return;
      }

      if (ctx.isIdle()) {
        pixy.sendUserMessage(args);
      } else {
        pixy.sendUserMessage(args, { deliverAs: "steer" });
      }
    },
  });

  pixy.registerCommand("followup", {
    description: "Queue a follow-up message (waits for current processing)",
    handler: async (args, ctx) => {
      if (!args.trim()) {
        ctx.ui.notify("Usage: /followup <message>", "warning");
        return;
      }

      if (ctx.isIdle()) {
        pixy.sendUserMessage(args);
      } else {
        pixy.sendUserMessage(args, { deliverAs: "followUp" });
        ctx.ui.notify("Follow-up queued", "info");
      }
    },
  });

  pixy.registerCommand("askwith", {
    description: "Send a user message with structured content",
    handler: async (args, ctx) => {
      if (!args.trim()) {
        ctx.ui.notify("Usage: /askwith <message>", "warning");
        return;
      }

      if (!ctx.isIdle()) {
        ctx.ui.notify("Agent is busy", "warning");
        return;
      }

      pixy.sendUserMessage([
        { type: "text", text: `User request: ${args}` },
        { type: "text", text: "Please respond concisely." },
      ]);
    },
  });
}
"####,
    ),
    (
        "status-line.ts",
        r####"export default function (pixy: ExtensionAPI) {
  let turnCount = 0;

  pixy.on("session_start", async (_event, ctx) => {
    const theme = ctx.ui.theme;
    ctx.ui.setStatus("status-demo", theme.fg("dim", "Ready"));
  });

  pixy.on("turn_start", async (_event, ctx) => {
    turnCount++;
    const theme = ctx.ui.theme;
    const spinner = theme.fg("accent", "●");
    const text = theme.fg("dim", ` Turn ${turnCount}...`);
    ctx.ui.setStatus("status-demo", spinner + text);
  });

  pixy.on("turn_end", async (_event, ctx) => {
    const theme = ctx.ui.theme;
    const check = theme.fg("success", "✓");
    const text = theme.fg("dim", ` Turn ${turnCount} complete`);
    ctx.ui.setStatus("status-demo", check + text);
  });
}
"####,
    ),
    (
        "trigger-compact.ts",
        r####"const COMPACT_THRESHOLD_TOKENS = 100_000;

export default function (pixy: ExtensionAPI) {
  let previousTokens: number | null | undefined;

  const triggerCompaction = (ctx: ExtensionContext, customInstructions?: string) => {
    if (ctx.hasUI) {
      ctx.ui.notify("Compaction started", "info");
    }
    ctx.compact({
      customInstructions,
      onComplete: () => {
        if (ctx.hasUI) {
          ctx.ui.notify("Compaction completed", "info");
        }
      },
      onError: (error) => {
        if (ctx.hasUI) {
          ctx.ui.notify(`Compaction failed: ${error.message}`, "error");
        }
      },
    });
  };

  pixy.on("turn_end", (_event, ctx) => {
    const usage = ctx.getContextUsage();
    const currentTokens = usage?.tokens ?? null;
    if (currentTokens === null) {
      return;
    }

    const crossedThreshold =
      previousTokens !== undefined && previousTokens !== null && previousTokens <= COMPACT_THRESHOLD_TOKENS;
    previousTokens = currentTokens;
    if (!crossedThreshold || currentTokens <= COMPACT_THRESHOLD_TOKENS) {
      return;
    }
    triggerCompaction(ctx);
  });

  pixy.registerCommand("trigger-compact", {
    description: "Trigger compaction immediately",
    handler: async (args, ctx) => {
      const instructions = args.trim() || undefined;
      triggerCompaction(ctx, instructions);
    },
  });
}
"####,
    ),
    (
        "prompt-customizer.ts",
        r####"function buildToolGuidance(options: BuildSystemPromptOptions): string {
  const hasTool = (name: string) => options.selectedTools?.includes(name) ?? false;
  const rules: string[] = [];

  if (hasTool("read")) {
    rules.push(
      "- Use `read` for file contents; it supports text and images.",
      "- For large files, use `offset` and `limit` to read in chunks.",
    );
  }
  if (hasTool("bash")) {
    rules.push("- Use `bash` for file operations such as `ls`, `find`, and `grep`.");
  }
  if (hasTool("edit")) {
    rules.push("- Use `edit` for precise text replacements that match existing content exactly.");
  }
  if (hasTool("write")) {
    rules.push("- Use `write` to create new files or replace existing files completely.");
  }
  if (options.skills && options.skills.length > 0) {
    rules.push(`- Available skills: ${options.skills.map((skill) => skill.name).join(", ")}.`);
  }

  return rules.join("\n");
}

export default function promptCustomizer(pixy: ExtensionAPI) {
  pixy.on("before_agent_start", (event) => {
    const guidance = buildToolGuidance(event.systemPromptOptions);
    if (guidance) {
      event.systemPromptOptions.sections.tool_guidance = guidance;
    } else {
      delete event.systemPromptOptions.sections.tool_guidance;
    }
  });
}
"####,
    ),
    (
        "reload-runtime.ts",
        r####"import { Type } from "typebox";

export default function (pixy: ExtensionAPI) {
  pixy.registerCommand("reload-runtime", {
    description: "Reload extensions, skills, prompts, themes, and context files",
    handler: async (_args, ctx) => {
      await ctx.reload();
      return;
    },
  });

  let reloadRequested = false;

  pixy.registerTool({
    name: "reload_runtime",
    label: "Reload Runtime",
    description: "Reload extensions, skills, prompts, themes, and context files",
    parameters: Type.Object({}),
    async execute() {
      reloadRequested = true;
      return {
        content: [{ type: "text", text: "Reload requested. Pi reloads after this response." }],
        details: {},
        terminate: true,
      };
    },
  });

  pixy.on("agent_settled", () => {
    if (!reloadRequested) return;
    reloadRequested = false;
    pixy.sendUserMessage("/reload-runtime", { expandPromptTemplates: true });
  });
}
"####,
    ),
];
