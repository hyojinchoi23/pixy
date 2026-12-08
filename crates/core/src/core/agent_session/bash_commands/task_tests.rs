use std::{io::Write, os::unix::fs::OpenOptionsExt, time::Duration};

use pixy_agent::types::{AgentToolResult, ToolExecution};
use serde_json::json;
use tokio::{process::Command, time::timeout};

use super::*;
use crate::core::{
    agent_session::AgentSession,
    extensions::types::ToolDefinition,
    sdk::{CreateAgentSessionOptions, create_agent_session},
    session_environment::SessionEnvironment,
    settings_manager::SettingsManager,
};
use crate::extensions::mcp::{config::McpExposure, tools::mcp_test_tool_definition};

const TEST_LIMIT: Duration = Duration::from_secs(5);

struct Fixture {
    dir: TempDir,
    session: AgentSession,
    bridge: BashCommands,
}

impl Fixture {
    async fn new() -> Self {
        Self::configured(json!({"toolMode": "shell"}), None, Vec::new()).await
    }

    async fn configured(
        settings: Value,
        tools: Option<Vec<String>>,
        custom_tools: Vec<ToolDefinition>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let temp_path = dir.path().to_string_lossy().into_owned();
        let environment = SessionEnvironment::new(dir.path(), dir.path(), move |name| match name {
            "TMPDIR" => Some(temp_path.clone()),
            "PATH" => Some("/usr/bin:/bin".to_owned()),
            _ => None,
        });
        let settings = SettingsManager::in_memory(
            &environment,
            settings.as_object().unwrap().clone(),
            Default::default(),
        );
        let session = create_agent_session(
            &environment,
            CreateAgentSessionOptions {
                agent_dir: Some(dir.path().join("agent")),
                settings_manager: Some(Arc::new(Mutex::new(settings))),
                tools,
                custom_tools,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .session;
        if let Some(commands) = session.inner.bash_commands.get() {
            stub_transport(commands);
        }
        let bridge = BashCommands::new(&session.inner);
        Self {
            dir,
            session,
            bridge,
        }
    }

    fn register_mcp_tool(&self, definition: ToolDefinition) {
        self.session
            .extension_runner()
            .register_extension("test-mcp", |api| api.register_mcp_tool(definition))
            .unwrap();
        self.session
            .inner
            .refresh_tool_registry(super::super::tools::RefreshOptions {
                active_tool_names: None,
                include_all_extension_tools: false,
            });
    }

    async fn execute(
        &self,
        definition: &ToolDefinition,
        args: Value,
    ) -> Result<AgentToolResult, String> {
        let runner = self.session.inner.runner();
        timeout(
            TEST_LIMIT,
            (definition.execute)((
                ToolExecution {
                    tool_call_id: "shell-call".to_owned(),
                    args,
                    signal: None,
                    on_update: Arc::new(|_| {}),
                },
                runner.create_tool_context("shell-call", None),
            )),
        )
        .await
        .unwrap()
    }

    async fn bash(&self, args: Value) -> AgentToolResult {
        self.execute(&self.session.get_tool_definition("bash").unwrap(), args)
            .await
            .unwrap()
    }

    async fn task(&self, args: Value) -> Response {
        let call = self.bridge.register_call("task-call".to_owned(), None);
        self.request(&call, TASK, args).await
    }

    async fn request(&self, call: &BashCommandCall, tool: &str, args: Value) -> Response {
        let (client, server) = tokio::io::duplex(1024);
        let request = json!({"call": call.token.to_string(), "tool": tool, "args": args});
        let (served, response) = timeout(TEST_LIMIT, async {
            tokio::join!(serve_request(server, &self.bridge.state), async {
                let mut client = BufReader::new(client);
                client
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .unwrap();
                let mut line = String::new();
                client.read_line(&mut line).await.unwrap();
                serde_json::from_str::<Response>(&line).unwrap()
            })
        })
        .await
        .unwrap();
        served.unwrap();
        response
    }

    async fn fifo(&self, name: &str) {
        assert!(
            Command::new("/usr/bin/mkfifo")
                .arg(self.dir.path().join(name))
                .status()
                .await
                .unwrap()
                .success()
        );
    }

    async fn release(&self, name: &str) {
        timeout(TEST_LIMIT, async {
            let path = self.dir.path().join(name);
            loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
                {
                    Ok(mut file) => {
                        file.write_all(b"go\n").unwrap();
                        break;
                    }
                    Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        })
        .await
        .unwrap();
    }
}

fn stub_transport(commands: &BashCommands) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("tool.sock");
    assert!(
        commands
            .server
            .set(Arc::new(Server {
                task: tokio::spawn(std::future::pending()),
                dir,
                socket,
            }))
            .is_ok()
    );
}

fn text(result: &AgentToolResult) -> &str {
    match result.content.as_deref() {
        Some([InputContent::Text(text)]) => &text.text,
        other => panic!("Expected shell output, got {other:?}"),
    }
}

fn task_id(result: &AgentToolResult) -> &str {
    result.details.as_ref().unwrap()["taskId"].as_str().unwrap()
}

async fn assert_process_gone(pid: u32) {
    timeout(TEST_LIMIT, async {
        loop {
            let process = Command::new("/bin/bash")
                .env_remove("BASH_ENV")
                .args([
                    "-c",
                    "kill -0 \"$1\" 2>/dev/null",
                    "check",
                    &pid.to_string(),
                ])
                .status()
                .await
                .unwrap();
            if !process.success() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bash_commands_background_lists_outputs_waits_and_reports_unknown_ids() {
    let fixture = Fixture::new().await;
    assert_eq!(
        fixture.task(json!({"action": "list"})).await.text,
        "No tasks."
    );
    fixture.fifo("gate").await;
    let result = fixture
        .bash(json!({
            "command": "printf 'early\\n'; read -r _ < gate; printf 'late\\n'; exit 7",
            "background": true,
        }))
        .await;
    assert_eq!(task_id(&result), "t1");
    assert!(text(&result).starts_with("early\n"));
    assert!(text(&result).contains("pixy task output t1"));

    let listed = fixture.task(json!({"action": "list"})).await;
    assert!(listed.ok);
    assert!(listed.text.starts_with("t1\trunning\t"));
    assert!(listed.text.contains("printf 'early"));

    let live = fixture.task(json!({"action": "output", "id": "t1"})).await;
    assert!(live.ok);
    assert_eq!(live.text, "Task t1: running (no new output)");

    let unknown = fixture.task(json!({"action": "output", "id": "t99"})).await;
    assert!(!unknown.ok);
    assert_eq!(
        unknown.error.as_deref(),
        Some("Unknown task ID t99. Known IDs: t1")
    );

    let waiting = fixture.task(json!({"action": "wait", "id": "t1"}));
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let ((), finished) = tokio::join!(fixture.release("gate"), waiting);
    assert!(finished.ok);
    assert!(
        finished
            .text
            .starts_with("[6 bytes already shown. Use --all to see all output.]\nlate\n")
    );
    assert!(finished.text.ends_with("Task t1: exited with code 7"));
}

#[tokio::test]
async fn bash_commands_output_advances_and_all_replays_the_task() {
    let fixture = Fixture::new().await;
    fixture.fifo("first").await;
    fixture.fifo("second").await;
    let result = fixture
        .bash(json!({
            "command": "echo start; read -r _ < first; echo first; read -r _ < second; echo second",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    fixture.release("first").await;
    wait_for_saved_output(&result, "first\n").await;
    let first = fixture.task(json!({"action": "output", "id": id})).await;
    assert!(first.ok);
    assert_eq!(
        first.text,
        "[6 bytes already shown. Use --all to see all output.]\nfirst\n\n\nTask t1: running"
    );

    fixture.release("second").await;
    wait_for_saved_output(&result, "second\n").await;
    let second = fixture.task(json!({"action": "output", "id": id})).await;
    assert!(second.ok);
    assert!(second.text.starts_with(
        "[12 bytes already shown. Use --all to see all output.]\nsecond\n\n\nTask t1: "
    ));
    let all = fixture
        .task(json!({"action": "output", "id": id, "all": true}))
        .await;
    assert!(all.ok);
    assert!(all.text.starts_with("start\nfirst\nsecond\n\n\nTask t1: "));
}

#[tokio::test]
async fn bash_commands_wait_timeout_advances_output() {
    let fixture = Fixture::new().await;
    fixture.fifo("first").await;
    fixture.fifo("second").await;
    let result = fixture
        .bash(json!({
            "command": "echo early; read -r _ < first; echo late; read -r _ < second",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    fixture.release("first").await;
    wait_for_saved_output(&result, "late\n").await;
    let waited = fixture
        .task(json!({"action": "wait", "id": id, "timeout": 0}))
        .await;
    assert!(waited.ok);
    assert_eq!(
        waited.text,
        "[6 bytes already shown. Use --all to see all output.]\nlate\n\n\nTask t1: running (wait timed out)"
    );
    let waited = fixture
        .task(json!({"action": "wait", "id": id, "timeout": 0}))
        .await;
    assert!(waited.ok);
    assert_eq!(
        waited.text,
        "Task t1: running (wait timed out, no new output)"
    );
    let matched = fixture
        .task(json!({"action": "wait", "id": id, "match": "^late$", "timeout": 0}))
        .await;
    assert!(matched.ok);
    assert_eq!(matched.text, waited.text);
}

#[tokio::test]
async fn bash_commands_wait_match_wakes_on_a_new_line_while_task_is_running() {
    let fixture = Fixture::new().await;
    for gate in ["first", "second", "next", "finish"] {
        fixture.fifo(gate).await;
    }
    let result = fixture
        .bash(json!({
            "command": "echo READY:0; read -r _ < first; printf READY:; read -r _ < second; echo 42; read -r _ < next; echo READY:43; read -r _ < finish",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    let waiting = fixture.task(json!({"action": "wait", "id": id, "match": "^READY:[0-9]+$"}));
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    fixture.release("first").await;
    wait_for_saved_output(&result, "READY:").await;
    assert!(futures::poll!(&mut waiting).is_pending());
    let ((), matched) = tokio::join!(fixture.release("second"), waiting);
    assert!(matched.ok);
    assert_eq!(
        matched.text,
        "[8 bytes already shown. Use --all to see all output.]\nREADY:42\n\n\nTask t1: running (matched)"
    );
    let output = fixture.task(json!({"action": "output", "id": id})).await;
    assert_eq!(output.text, "Task t1: running (no new output)");
    fixture.release("next").await;
    wait_for_saved_output(&result, "READY:43\n").await;
    let matched = fixture
        .task(json!({"action": "wait", "id": id, "match": "^READY:43$", "timeout": 0}))
        .await;
    assert!(matched.ok);
    assert!(
        matched
            .text
            .ends_with("READY:43\n\n\nTask t1: running (matched)")
    );
    fixture.release("finish").await;
}

#[tokio::test]
async fn bash_commands_wait_match_reports_exit_without_match_and_rejects_invalid_regex() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let result = fixture
        .bash(json!({
            "command": "echo READY; read -r _ < gate; echo done",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    let invalid = fixture
        .task(json!({"action": "wait", "id": id, "match": "["}))
        .await;
    assert!(!invalid.ok);
    assert!(
        invalid
            .error
            .unwrap()
            .starts_with("Invalid --match regex: ")
    );
    let waiting = fixture.task(json!({"action": "wait", "id": id, "match": "^READY$"}));
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    let ((), finished) = tokio::join!(fixture.release("gate"), waiting);
    assert!(finished.ok);
    assert_eq!(
        finished.text,
        "[6 bytes already shown. Use --all to see all output.]\ndone\n\n\nTask t1: exited with code 0 (no match)"
    );
}

async fn wait_for_saved_output(result: &AgentToolResult, suffix: &str) {
    let path = result.details.as_ref().unwrap()["fullOutputPath"]
        .as_str()
        .unwrap();
    timeout(TEST_LIMIT, async {
        while !std::fs::read_to_string(path).unwrap().ends_with(suffix) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bash_commands_wait_match_caps_long_lines_and_scans_following_lines() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let cap = crate::core::tools::truncate::DEFAULT_MAX_BYTES;
    for (pattern, reason) in [
        ("OUTSIDE$", "(no match)"),
        ("^0000", "(matched)"),
        ("^AFTER$", "(matched)"),
    ] {
        let result = fixture
            .bash(json!({
                "command": format!("echo start; read -r _ < gate; printf '%0{cap}dOUTSIDE\\nAFTER\\n' 0"),
                "background": true,
            }))
            .await;
        fixture.release("gate").await;
        let waited = fixture
            .task(json!({"action": "wait", "id": task_id(&result), "match": pattern, "timeout": 2}))
            .await;
        assert!(waited.ok);
        assert!(
            waited.text.ends_with(reason),
            "{pattern}: {}",
            waited.text.lines().last().unwrap()
        );
    }
}

#[tokio::test]
async fn bash_commands_wait_match_does_not_treat_a_cut_as_the_end_of_a_line() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let padding = crate::core::tools::truncate::DEFAULT_MAX_BYTES - "READY".len();
    for (suffix, pattern, reason) in [
        ("-pending\\n", "READY$", "(no match)"),
        ("-pending", "pending$", "(no match)"),
        ("-pending\\n", "^0000", "(matched)"),
        ("\\n", "READY$", "(matched)"),
    ] {
        let result = fixture
            .bash(json!({
                "command": format!("echo start; read -r _ < gate; printf '%0{padding}dREADY{suffix}' 0"),
                "background": true,
            }))
            .await;
        fixture.release("gate").await;
        let waited = fixture
            .task(json!({"action": "wait", "id": task_id(&result), "match": pattern}))
            .await;
        assert!(waited.ok);
        assert!(
            waited.text.ends_with(reason),
            "{}",
            waited.text.lines().last().unwrap()
        );
        assert_eq!(
            waited.text.contains("Part of a line was not searched"),
            suffix.starts_with('-')
        );
    }
}

#[tokio::test]
async fn bash_commands_wait_match_does_not_invent_a_boundary_at_split_utf8() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let padding = crate::core::tools::truncate::DEFAULT_MAX_BYTES - "READY".len() - 1;
    let result = fixture
        .bash(json!({
            "command": format!("echo start; read -r _ < gate; printf '%0{padding}dREADY한\\n' 0"),
            "background": true,
        }))
        .await;
    fixture.release("gate").await;
    let waited = fixture
        .task(json!({"action": "wait", "id": task_id(&result), "match": r"READY\b"}))
        .await;
    assert!(waited.ok);
    assert!(waited.text.contains("Part of a line was not searched"));
    assert!(
        waited.text.ends_with("(no match)"),
        "{}",
        waited.text.lines().last().unwrap()
    );
}

#[tokio::test]
async fn bash_commands_wait_match_starts_at_the_line_boundary_before_display_offset() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    for (tail, pattern, reason) in [
        ("DY\\n", "^READY$", "(matched)"),
        ("DY\\n", "^DY$", "(no match)"),
        ("DY", "^READY$", "(matched)"),
    ] {
        let result = fixture
            .bash(json!({
                "command": format!("printf REA; read -r _ < gate; printf '{tail}'"),
                "background": true,
            }))
            .await;
        assert!(text(&result).starts_with("REA"));
        fixture.release("gate").await;
        let waited = fixture
            .task(json!({"action": "wait", "id": task_id(&result), "match": pattern, "timeout": 2}))
            .await;
        assert!(waited.ok);
        assert!(waited.text.contains("\nDY"));
        assert!(waited.text.ends_with(reason), "{pattern}: {}", waited.text);
    }
}

#[tokio::test]
async fn bash_commands_incremental_and_full_output_share_the_binary_verdict() {
    let fixture = Fixture::new().await;
    fixture.fifo("first").await;
    fixture.fifo("second").await;
    let result = fixture
        .bash(json!({
            "command": "echo start; read -r _ < first; printf '\\000hidden'; read -r _ < second; echo later",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    fixture.release("first").await;
    wait_for_saved_output(&result, "\0hidden").await;
    let first = fixture.task(json!({"action": "output", "id": id})).await;
    assert!(first.text.contains("[binary output suppressed:"));

    fixture.release("second").await;
    let later = fixture.task(json!({"action": "wait", "id": id})).await;
    let all = fixture
        .task(json!({"action": "output", "id": id, "all": true}))
        .await;
    for output in [all, later] {
        assert!(output.ok);
        assert!(
            output.text.contains("[binary output suppressed:"),
            "{}",
            output.text
        );
        assert!(!output.text.contains("later"), "{}", output.text);
    }
}

#[tokio::test]
async fn bash_commands_binary_ratio_recovers_after_an_incremental_query() {
    let fixture = Fixture::new().await;
    fixture.fifo("first").await;
    fixture.fifo("second").await;
    let result = fixture
        .bash(json!({
            "command": "echo start; read -r _ < first; printf '\\377'; echo; read -r _ < second; echo 'enough valid text to be displayed'",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    fixture.release("first").await;
    let path = result.details.as_ref().unwrap()["fullOutputPath"]
        .as_str()
        .unwrap();
    timeout(TEST_LIMIT, async {
        while !std::fs::read(path).unwrap().ends_with(b"\xff\n") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let first = fixture.task(json!({"action": "output", "id": id})).await;
    assert!(first.text.contains("[binary output suppressed:"));

    fixture.release("second").await;
    let incremental = fixture.task(json!({"action": "wait", "id": id})).await;
    let all = fixture
        .task(json!({"action": "output", "id": id, "all": true}))
        .await;
    for response in [incremental, all] {
        assert!(response.ok);
        assert!(
            response.text.contains("enough valid text to be displayed"),
            "{}",
            response.text
        );
        assert!(!response.text.contains("[binary output suppressed:"));
    }
}

#[tokio::test]
async fn bash_tool_waiting_for_a_task_does_not_auto_detach_its_caller() {
    let fixture = Fixture::new().await;
    fixture.fifo("target_gate").await;
    fixture.fifo("caller_gate").await;
    let target = fixture
        .bash(json!({
            "command": "echo start; read -r _ < target_gate; echo target-finished",
            "background": true,
        }))
        .await;
    let definition = fixture.session.get_tool_definition("bash").unwrap();
    let runner = fixture.session.inner.runner();
    let (ready, receiver) = tokio::sync::watch::channel(None);
    let executing = (definition.execute)((
        ToolExecution {
            tool_call_id: "waiting-shell".to_owned(),
            args: json!({"command": format!("printf '%s\\n' \"${CALL_ENV}\"; read -r _ < caller_gate; echo wait-replied")}),
            signal: None,
            on_update: Arc::new(move |result| {
                if let Some([InputContent::Text(value)]) = result.content.as_deref()
                    && let Ok(token) = Uuid::parse_str(value.text.trim())
                {
                    ready.send_replace(Some(token));
                }
            }),
        },
        runner.create_tool_context("waiting-shell", None),
    ));
    tokio::pin!(executing);
    let token = timeout(TEST_LIMIT, async {
        loop {
            assert!(futures::poll!(&mut executing).is_pending());
            if let Some(token) = *receiver.borrow() {
                break token;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let commands = fixture.session.inner.bash_commands.get().unwrap();
    let waiting = commands.state.handle(serde_json::from_value(json!({
        "call": token.to_string(), "tool": TASK, "args": {"action": "wait", "id": task_id(&target)}
    })).unwrap());
    tokio::pin!(waiting);
    assert!(futures::poll!(&mut waiting).is_pending());
    tokio::time::pause();
    tokio::time::advance(
        fixture.session.inner.shell_tasks.foreground_limit() + Duration::from_secs(1),
    )
    .await;
    let caller = futures::poll!(&mut executing);
    tokio::time::resume();
    assert!(caller.is_pending(), "wait caller detached as {caller:?}");

    let ((), waited) = tokio::join!(fixture.release("target_gate"), waiting);
    assert!(waited.ok);
    assert!(waited.text.contains("target-finished"));
    let ((), result) = tokio::join!(fixture.release("caller_gate"), executing);
    let result = result.unwrap();
    assert!(text(&result).contains("wait-replied"));
    assert!(
        result
            .details
            .as_ref()
            .and_then(|details| details.get("taskId"))
            .is_none()
    );
    let listed = fixture.task(json!({"action": "list"})).await;
    assert_eq!(listed.text.lines().count(), 1);
}

#[tokio::test]
async fn bash_commands_disconnected_wait_resumes_the_callers_clock() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let target = fixture
        .bash(json!({"command": "read -r _ < gate", "background": true}))
        .await;
    let call = fixture.bridge.register_call("caller".to_owned(), None);
    let mut timing = call.call.task_waits.subscribe();
    let request = json!({
        "call": call.token.to_string(),
        "tool": TASK,
        "args": {"action": "wait", "id": task_id(&target)},
    });
    let (mut client, server) = tokio::io::duplex(1024);
    client
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let serving = serve_request(server, &fixture.bridge.state);
    tokio::pin!(serving);
    assert!(futures::poll!(&mut serving).is_pending());
    assert_eq!(timing.borrow_and_update().active, 1);

    drop(client);
    let (served, resumed) = timeout(TEST_LIMIT, async {
        tokio::join!(&mut serving, timing.wait_for(|waits| waits.active == 0))
    })
    .await
    .unwrap();
    served.unwrap();
    assert!(resumed.is_ok());
    let listed = fixture.task(json!({"action": "list"})).await;
    assert!(listed.text.starts_with("t1\trunning\t"));
    fixture.release("gate").await;
}

#[tokio::test]
async fn bash_tool_auto_detaches_without_killing_and_keeps_explicit_timeout() {
    let fixture = Fixture::new().await;
    let definition = fixture.session.get_tool_definition("bash").unwrap();
    fixture.fifo("gate").await;
    let runner = fixture.session.inner.runner();
    let (ready, mut output) = tokio::sync::watch::channel(false);
    let executing = (definition.execute)((
        ToolExecution {
            tool_call_id: "shell-call".to_owned(),
            args: json!({"command": "echo early; read -r _ < gate; echo 'still alive'"}),
            signal: None,
            on_update: Arc::new(move |result| {
                if matches!(result.content.as_deref(), Some([InputContent::Text(value)]) if value.text == "early\n")
                {
                    ready.send_replace(true);
                }
            }),
        },
        runner.create_tool_context("shell-call", None),
    ));
    tokio::pin!(executing);
    timeout(TEST_LIMIT, async {
        while !*output.borrow_and_update() {
            assert!(futures::poll!(&mut executing).is_pending());
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(fixture.session.inner.shell_tasks.foreground_limit()).await;
    let result = executing.await.unwrap();
    tokio::time::resume();
    assert_eq!(task_id(&result), "t1");
    assert!(text(&result).starts_with("early\n"));
    let next = fixture.task(json!({"action": "output", "id": "t1"})).await;
    assert_eq!(next.text, "Task t1: running (no new output)");
    fixture.release("gate").await;
    let waited = fixture.task(json!({"action": "wait", "id": "t1"})).await;
    assert!(waited.ok);
    assert_eq!(
        waited.text,
        "[6 bytes already shown. Use --all to see all output.]\nstill alive\n\n\nTask t1: exited with code 0"
    );

    let result = fixture
        .execute(
            &definition,
            json!({
                "command": "printf '%s\\n' \"$$\"; exec /bin/sleep 60",
                "timeout": 0.25,
            }),
        )
        .await;
    let message = result.unwrap_err();
    assert!(message.contains("Command timed out after 0.25 seconds"));
    assert_process_gone(message.lines().next().unwrap().parse().unwrap()).await;
    let listed = fixture.task(json!({"action": "list"})).await;
    assert_eq!(listed.text.lines().count(), 1);
}

#[tokio::test]
async fn bash_commands_shape_large_output_and_suppress_binary() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let result = fixture.bash(json!({
        "command": "echo start; read -r _ < gate; echo FIRST; /usr/bin/yes '0123456789abcdef' | /usr/bin/head -n 3000; echo LAST",
        "background": true,
    })).await;
    let id = task_id(&result);
    fixture.release("gate").await;
    let waited = fixture.task(json!({"action": "wait", "id": id})).await;
    assert!(waited.ok);
    assert!(
        waited
            .text
            .starts_with("[6 bytes already shown. Use --all to see all output.]\nFIRST\n")
    );
    assert!(waited.text.contains("Full output: "));
    assert!(waited.text.contains("\nLAST\n"));
    assert!(waited.text.ends_with("Task t1: exited with code 0"));
    let output = fixture
        .task(json!({"action": "output", "id": id, "all": true}))
        .await;
    assert!(output.ok);
    assert!(output.text.starts_with("start\nFIRST\n"));
    assert!(output.text.contains("omitted"));
    assert!(output.text.contains("Full output: "));
    assert!(output.text.contains("\nLAST\n"));

    let immediate = fixture
        .task(json!({"action": "wait", "id": id, "timeout": 0}))
        .await;
    assert!(immediate.ok);
    assert!(immediate.text.ends_with("(no new output)"));
    let path = result.details.as_ref().unwrap()["fullOutputPath"]
        .as_str()
        .unwrap();
    let raw = std::fs::read_to_string(path).unwrap();
    assert!(raw.starts_with("start\nFIRST\n"));
    assert!(raw.ends_with("LAST\n"));

    let result = fixture
        .bash(json!({
            "command": "echo start; read -r _ < gate; printf 'hidden\\000payload'",
            "background": true,
        }))
        .await;
    fixture.release("gate").await;
    let output = fixture
        .task(json!({"action": "wait", "id": task_id(&result)}))
        .await;
    assert!(output.ok);
    assert!(output.text.contains("\n[binary output suppressed:"));
    assert!(!output.text.contains("payload"));
}

#[tokio::test]
async fn bash_commands_kill_and_session_shutdown_remove_running_process_trees() {
    let fixture = Fixture::new().await;
    for id in ["t1", "t2"] {
        let result = fixture.bash(json!({
            "command": "/bin/sleep 60 & child=$!; printf '%s %s\\n' \"$$\" \"$child\"; wait \"$child\"",
            "background": true,
        })).await;
        assert_eq!(task_id(&result), id);
        let pids = text(&result)
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(pids.len(), 2);
        if id == "t1" {
            let killed = fixture.task(json!({"action": "kill", "id": id})).await;
            assert!(killed.ok);
        } else {
            fixture.session.dispose();
        }
        let waited = fixture.task(json!({"action": "wait", "id": id})).await;
        assert!(waited.ok);
        assert_eq!(waited.text, format!("Task {id}: killed (no new output)"));
        for pid in pids {
            assert_process_gone(pid).await;
        }
    }
}

#[tokio::test]
async fn bash_tool_stops_foreground_leftovers_and_leaves_registered_tasks_running() {
    let fixture = Fixture::new().await;
    fixture.fifo("gate").await;
    let task = fixture
        .bash(json!({"command": "read -r _ < gate; echo released", "background": true}))
        .await;
    let id = task_id(&task);
    let foreground = fixture
        .bash(json!({"command": "sleep 1000 & printf '%s\\n' \"$!\""}))
        .await;
    let output = text(&foreground);
    let pid = output.lines().next().unwrap().parse().unwrap();
    let stopped = (output.contains("Stopped 1 background process")
        || output.contains("Stopped at least 1 background process"))
        && output.contains("background: true");
    if !stopped {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", &format!("{pid}")])
            .status()
            .await;
    }
    assert!(stopped, "{output}");
    assert_process_gone(pid).await;
    assert!(
        fixture
            .task(json!({"action": "list"}))
            .await
            .text
            .starts_with("t1\trunning\t")
    );
    fixture.release("gate").await;
    let result = fixture.task(json!({"action": "wait", "id": id})).await;
    assert!(result.ok, "{:?}", result.error);
    assert!(result.text.starts_with("released\n"));
}

#[tokio::test]
async fn bash_tool_keeps_foreground_leftovers_when_background_tasks_are_disabled() {
    let fixture = Fixture::configured(
        json!({"toolMode": "shell", "experimental": {"bash": {"backgroundTasks": false}}}),
        None,
        Vec::new(),
    )
    .await;
    fixture.fifo("gate").await;
    let result = fixture
        .bash(json!({"command": "(read -r _ < gate; echo survived > done) >/dev/null 2>&1 & echo returned"}))
        .await;
    assert_eq!(text(&result), "returned\n");
    fixture.release("gate").await;
    timeout(TEST_LIMIT, async {
        let done = fixture.dir.path().join("done");
        while std::fs::read_to_string(&done).as_deref().ok() != Some("survived\n") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bash_tool_default_timeout_kills_the_process_group() {
    let fixture = Fixture::configured(
        json!({"toolMode": "shell", "experimental": {"bash": {
            "defaultTimeoutSeconds": 120,
        }}}),
        None,
        Vec::new(),
    )
    .await;
    fixture.fifo("gate").await;
    let definition = fixture.session.get_tool_definition("bash").unwrap();
    let runner = fixture.session.inner.runner();
    let (ready, mut output) = tokio::sync::watch::channel(false);
    let executing = (definition.execute)((
        ToolExecution {
            tool_call_id: "shell-call".to_owned(),
            args: json!({"command": "/bin/cat gate & echo \"$$ $!\"; wait"}),
            signal: None,
            on_update: Arc::new(move |result| {
                if matches!(result.content.as_deref(), Some([InputContent::Text(value)]) if !value.text.is_empty())
                {
                    ready.send_replace(true);
                }
            }),
        },
        runner.create_tool_context("shell-call", None),
    ));
    tokio::pin!(executing);
    timeout(TEST_LIMIT, async {
        while !*output.borrow_and_update() {
            assert!(futures::poll!(&mut executing).is_pending());
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    tokio::time::resume();
    let message = timeout(TEST_LIMIT, executing).await.unwrap().unwrap_err();
    assert!(
        message.contains("Command timed out after 120 seconds"),
        "{message}"
    );
    let pids: Vec<u32> = message
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    for pid in pids {
        assert_process_gone(pid).await;
    }
}

#[tokio::test]
async fn bash_commands_wait_output_and_kill_consume_task_completions() {
    let fixture = Fixture::new().await;
    for (index, action) in ["wait", "output", "kill"].into_iter().enumerate() {
        let gate = format!("gate-{index}");
        fixture.fifo(&gate).await;
        let task = fixture
            .bash(json!({"command": format!("read -r _ < {gate}"), "background": true}))
            .await;
        let id = task_id(&task);
        if action != "kill" {
            fixture.release(&gate).await;
        }
        if action == "output" {
            timeout(TEST_LIMIT, async {
                while !fixture
                    .task(json!({"action": "list"}))
                    .await
                    .text
                    .contains(&format!("{id}\texited"))
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        let result = fixture.task(json!({"action": action, "id": id})).await;
        assert!(result.ok, "{:?}", result.error);
        if action == "kill" {
            timeout(TEST_LIMIT, async {
                while !fixture
                    .task(json!({"action": "list"}))
                    .await
                    .text
                    .contains(&format!("{id}\tkilled"))
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        fixture
            .session
            .inner
            .shell_tasks
            .report_completions(|notice| -> Result<(), ()> {
                panic!("unexpected task notice: {notice}");
            })
            .unwrap();
    }
}

fn bridge_identity_test_tool(label: &str) -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        pixy_ai::types::Tool {
            name: "mcp__tracker_extra__get_issue_0a1b2c3d".to_owned(),
            description: "Get an issue. More detail.".to_owned(),
            parameters: json!({"type": "object", "properties": {}}),
            constrained_sampling: None,
        },
        label,
        Arc::new(|_| {
            Box::pin(async {
                Ok(AgentToolResult {
                    content: Some(vec![InputContent::Text("model text".into())]),
                    structured_content: Some(
                        json!({"content": [], "structuredContent": {"id": 7}}),
                    ),
                    ..Default::default()
                })
            })
        }),
    );
    definition.options.output_schema = Some(json!({"type":"object","properties":{
        "structuredContent":{"type":"object","properties":{"id":{"type":"number"}}}
    }}));
    definition
}

fn bridge_mcp_identity_test_tool(name: &str, label: &str) -> ToolDefinition {
    let stub = bridge_identity_test_tool(label);
    let mut declaration = (*stub.declaration).clone();
    declaration.name = name.to_owned();
    let mut definition = mcp_test_tool_definition(
        "tracker-extra",
        "get-issue",
        McpExposure::Direct,
        declaration,
    );
    definition.label = label.to_owned();
    definition.execute = stub.execute;
    definition.options.output_schema = stub.options.output_schema;
    definition
}

fn bridge_identity_test_call(fixture: &Fixture) -> BashCommandCall {
    fixture.session.inner.agent.set_messages(vec![
        serde_json::from_value(json!({
            "role": "assistant", "api": "test", "provider": "test", "model": "test",
            "usage": pixy_ai::types::Usage::default(), "stopReason": "toolUse", "timestamp": 0,
            "content": [{"type": "toolCall", "id": "shell-call", "name": "bash", "arguments": {}}],
        }))
        .unwrap(),
    ]);
    fixture.bridge.register_call("shell-call".to_owned(), None)
}

#[tokio::test]
async fn bash_commands_attach_images_only_until_the_shell_detaches() {
    let definition = ToolDefinition::new(
        pixy_ai::types::Tool {
            name: "test_image".to_owned(),
            description: "Returns a test image.".to_owned(),
            parameters: json!({"type": "object", "properties": {}}),
            constrained_sampling: None,
        },
        "test_image",
        Arc::new(|_| {
            Box::pin(async {
                Ok(AgentToolResult {
                    content: Some(vec![
                        InputContent::Image(pixy_ai::types::ImageContent {
                            data: "dGVzdA==".to_owned(),
                            mime_type: "image/png".to_owned(),
                        }),
                        InputContent::Text("image tool finished".into()),
                    ]),
                    ..Default::default()
                })
            })
        }),
    );
    let fixture = Fixture::configured(json!({"toolMode": "shell"}), None, vec![definition]).await;
    let call = bridge_identity_test_call(&fixture);
    let foreground = fixture.request(&call, "test_image", json!({})).await;
    assert!(foreground.ok, "{:?}", foreground.error);
    assert_eq!(
        foreground.text,
        "[image attached: test_image]\nimage tool finished"
    );
    assert!(matches!(
        call.close_image_attachments().as_slice(),
        [InputContent::Image(_)]
    ));

    let detached = fixture.request(&call, "test_image", json!({})).await;
    assert!(detached.ok, "{:?}", detached.error);
    assert_eq!(detached.text, "image tool finished");
    assert!(call.finish().is_empty());
}

#[tokio::test]
async fn bash_mcp_commands_use_registered_raw_identity_for_both_labels() {
    for label in ["tracker-extra/get-issue", "Display/label"] {
        let definition =
            bridge_mcp_identity_test_tool("mcp__tracker_extra__get_issue_0a1b2c3d", label);
        let name = definition.name().to_owned();
        let fixture = Fixture::new().await;
        fixture.register_mcp_tool(definition);
        let call = bridge_identity_test_call(&fixture);
        let args = json!({"server": "tracker-extra", "tool": "get-issue", "args": {}});
        let list = fixture.request(&call, MCP_LIST, Value::Null).await;
        let search = fixture.request(&call, SEARCH, json!("get-issue")).await;
        let describe = fixture.request(&call, MCP_DESCRIBE, args.clone()).await;
        let result = fixture.request(&call, MCP_CALL, args).await;
        assert_eq!(
            (
                list.text.as_str(),
                search.text.as_str(),
                result.text.as_str()
            ),
            (
                "tracker-extra:\n  get-issue {} -> {...} - Get an issue.",
                "tracker-extra get-issue - Get an issue.",
                r#"{"id":7}"#,
            ),
            "{label}",
        );
        assert!(list.ok && search.ok && describe.ok && result.ok);
        assert_eq!(
            serde_json::from_str::<Value>(&describe.text).unwrap()["name"],
            name
        );
        assert!(!fixture.session.get_active_tool_names().contains(&name));
    }
}

#[tokio::test]
async fn bash_mcp_commands_do_not_classify_prefixed_extension_tools_as_mcp() {
    let definition = bridge_identity_test_tool("tracker-extra/get-issue");
    let name = definition.name().to_owned();
    let fixture = Fixture::configured(json!({"toolMode": "shell"}), None, vec![definition]).await;
    let call = bridge_identity_test_call(&fixture);
    let args = json!({"server": "tracker-extra", "tool": "get-issue", "args": {}});
    let list = fixture.request(&call, MCP_LIST, Value::Null).await;
    let search = fixture.request(&call, SEARCH, json!("get-issue")).await;
    let describe = fixture.request(&call, MCP_DESCRIBE, args.clone()).await;
    let result = fixture.request(&call, MCP_CALL, args).await;
    let direct = fixture.request(&call, &name, json!({})).await;
    assert_eq!(
        (
            list.text.as_str(),
            search.text.as_str(),
            result.error.as_deref(),
            direct.text.as_str()
        ),
        (
            "",
            "",
            Some("Tool tracker-extra/get-issue not found"),
            "model text"
        ),
    );
    assert!(list.ok && search.ok && direct.ok);
    assert_eq!(describe.error, result.error);
    assert!(fixture.session.get_active_tool_names().contains(&name));
    assert!(fixture.session.get_callable_tool_names().contains(&name));
}

#[tokio::test]
async fn tool_allowlist_exempts_only_registered_mcp_tools_without_mcp_patterns() {
    use indexmap::IndexMap;

    use crate::core::agent_session::tool_loadout::{
        RegistrationSelection, SelectionContext, ToolSelectionPolicy,
    };

    let extension = bridge_identity_test_tool("tracker-extra/get-issue");
    let mcp = bridge_mcp_identity_test_tool("registered_issue", "tracker-extra/get-issue");
    let allowlist = vec!["bash".to_owned()];
    let fixture = Fixture::configured(
        json!({"toolMode": "shell"}),
        Some(allowlist.clone()),
        Vec::new(),
    )
    .await;
    let runner = fixture.session.extension_runner();
    runner
        .register_extension("ordinary", |api| api.register_tool(extension.clone()))
        .unwrap();
    fixture.register_mcp_tool(mcp.clone());
    let policy = ToolSelectionPolicy::new(Some(&allowlist), None, None);
    let definitions: IndexMap<_, _> = runner
        .get_all_registered_tools()
        .into_iter()
        .map(|tool| tool.definition)
        .chain(fixture.session.get_tool_definition("bash"))
        .filter(|definition| policy.allows_registration(definition))
        .map(|definition| (definition.name().to_owned(), definition))
        .collect();
    let requested = [mcp.name().to_owned(), extension.name().to_owned()];
    let selected = policy.refresh(
        SelectionContext::Preview,
        &definitions,
        &[],
        RegistrationSelection {
            requested: Some(&requested),
            extensions: None,
            previous_auto_active: &Default::default(),
            pending: &[],
        },
    );
    let registered = fixture.session.get_all_tools();
    assert_eq!(
        (
            registered.iter().any(|info| info.name == extension.name()),
            registered.iter().any(|info| info.name == mcp.name()),
            definitions.contains_key(extension.name()),
            definitions.contains_key(mcp.name()),
        ),
        (false, true, false, true),
    );
    assert_eq!(selected.active, [mcp.name(), "bash"]);
}

#[tokio::test]
async fn bash_commands_explicit_allowlist_limits_builtin_and_extension_tools() {
    let mut extension = crate::core::tools::create_all_tool_definitions(&Default::default())
        .shift_remove(&crate::core::tools::ToolName::Read)
        .unwrap();
    Arc::make_mut(&mut extension.declaration).name = "extension_read".to_owned();
    let mut mcp = extension.clone();
    Arc::make_mut(&mut mcp.declaration).name = "mcp__test__read".to_owned();
    let fixture = Fixture::configured(
        json!({"toolMode": "shell"}),
        Some(vec!["bash".to_owned(), "grep".to_owned()]),
        vec![extension, mcp],
    )
    .await;
    let call = fixture.bridge.register_call("shell-call".to_owned(), None);
    let list = fixture.request(&call, LIST, Value::Null).await;
    for name in ["read", "write", "extension_read", "mcp__test__read"] {
        let response = fixture
            .request(&call, name, json!({"path": "missing"}))
            .await;
        assert_eq!(
            response.error.as_deref(),
            Some(format!("Tool {name} not found").as_str())
        );
        assert!(
            !list
                .text
                .lines()
                .any(|line| line.starts_with(&format!("{name} {{")))
        );
    }
    assert!(list.text.lines().any(|line| line.starts_with("grep {")));
}

#[tokio::test]
async fn bash_commands_kill_and_shutdown_own_children_after_shell_exit() {
    let fixture = Fixture::new().await;
    let mut observations = Vec::new();
    for action in ["kill", "shutdown"] {
        let result = fixture.bash(json!({
            "command": r#"/bin/sleep 60 </dev/null >/dev/null 2>&1 & printf '%s %s\n' "$$" "$!""#,
            "background": true,
        })).await;
        let id = task_id(&result);
        let pids: Vec<u32> = text(&result)
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect();
        crate::utils::shell::wait_for_unreaped_child(pids[0])
            .await
            .unwrap();
        let status = fixture
            .task(json!({"action": "wait", "id": id, "timeout": 0.25}))
            .await;
        let listed = fixture.task(json!({"action": "list"})).await;
        if action == "kill" {
            assert!(fixture.task(json!({"action": "kill", "id": id})).await.ok);
        } else {
            fixture.session.dispose();
        }
        assert_process_gone(pids[0]).await;
        let child = pids[1].to_string();
        let alive = if status.text.contains("running") {
            assert_process_gone(pids[1]).await;
            false
        } else {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", &child])
                .status()
                .await;
            true
        };
        observations.push((id.to_owned(), listed.text, status.text, alive));
    }
    for (id, listed, status, alive) in observations {
        assert!(
            listed
                .lines()
                .any(|line| line.starts_with(&format!("{id}\trunning\t"))),
            "{listed}"
        );
        assert!(status.contains("running (wait timed out"), "{status}");
        assert!(!alive, "child of {id} survived");
    }
}

#[tokio::test]
async fn bash_tool_allows_a_late_writer_to_finish() {
    let fixture = Fixture::new().await;
    let result = fixture
        .bash(json!({
            "command": "(printf 'z\\na\\n' | sort) > sorted &"
        }))
        .await;
    assert_eq!(
        std::fs::read_to_string(fixture.dir.path().join("sorted"))
            .ok()
            .as_deref(),
        Some("a\nz\n"),
        "{}",
        text(&result)
    );
    assert!(!text(&result).contains("Stopped"), "{}", text(&result));
}

#[tokio::test]
async fn bash_tool_no_match_preserves_a_short_circuit_failure() {
    let fixture = Fixture::new().await;
    let definition = fixture.session.get_tool_definition("bash").unwrap();
    let result = fixture
        .execute(
            &definition,
            json!({
                "command": "test -f input && grep needle input"
            }),
        )
        .await;
    let result = result.unwrap();
    assert_eq!(
        result.structured_content.as_ref().unwrap()["exit_code"],
        1,
        "{}",
        text(&result)
    );
    assert_eq!(result.is_error, Some(true));
    let search = fixture
        .bash(json!({"command": "grep needle /dev/null"}))
        .await;
    assert_eq!(text(&search), "(no matches)");
}

#[tokio::test]
async fn bash_tool_no_match_preserves_failure_after_ansi_c_quoted_search() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.dir.path().join("input"), "needle\n").unwrap();
    let result = fixture
        .bash(json!({"command": r"grep -Eq $'needle|can\'t' input && false # don't continue"}))
        .await;
    assert_eq!(result.structured_content.as_ref().unwrap()["exit_code"], 1);
    assert_eq!(result.is_error, Some(true));
}

#[tokio::test]
async fn bash_tool_without_tasks_has_no_background_parameter_or_auto_detach() {
    for settings in [
        json!({"toolMode": "shell", "experimental": {"bash": {"backgroundTasks": false}}}),
        json!({"toolMode": "shell", "experimental": {"bash": {"commands": false}}}),
        json!({"toolMode": "direct"}),
        json!({"toolMode": "codemode"}),
    ] {
        let fixture = Fixture::configured(settings.clone(), None, Vec::new()).await;
        let definition = fixture.session.get_tool_definition("bash").unwrap();
        let advertised = definition.declaration.parameters["properties"]
            .get("background")
            .is_some();
        if settings["experimental"]["bash"]["backgroundTasks"] == false {
            assert!(definition.options.reaches_tools.is_some());
            assert!(definition.declaration.description.contains("mcp list"));
            assert!(!definition.declaration.description.contains("pixy task"));
            for action in ["list", "help"] {
                assert!(!fixture.task(json!({"action": action})).await.ok);
            }
        }
        fixture.fifo("gate").await;
        let runner = fixture.session.inner.runner();
        let (ready, mut output) = tokio::sync::watch::channel(false);
        let executing = (definition.execute)((
            ToolExecution {
                tool_call_id: "shell-call".to_owned(),
                args: json!({"command": "echo ready; read -r _ < gate; echo finished"}),
                signal: None,
                on_update: Arc::new(move |result| {
                    if matches!(result.content.as_deref(), Some([InputContent::Text(value)]) if value.text == "ready\n")
                    {
                        ready.send_replace(true);
                    }
                }),
            },
            runner.create_tool_context("shell-call", None),
        ));
        tokio::pin!(executing);
        timeout(TEST_LIMIT, async {
            while !*output.borrow_and_update() {
                assert!(futures::poll!(&mut executing).is_pending());
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::pause();
        tokio::time::advance(fixture.session.inner.shell_tasks.foreground_limit()).await;
        let detached = futures::poll!(&mut executing).is_ready();
        tokio::time::resume();
        fixture.release("gate").await;
        assert!(!advertised, "{settings}");
        assert!(!detached, "{settings}");
        let result = timeout(TEST_LIMIT, executing).await.unwrap().unwrap();
        assert_eq!(text(&result), "ready\nfinished\n");
    }
}

#[tokio::test]
async fn bash_commands_keep_tasks_and_isolate_bridge_and_notices_after_tree_navigation() {
    use crate::core::{
        agent_session::NavigateTreeOptions,
        agent_session_runtime::{
            AgentSessionRuntime, AgentSessionRuntimeServices, ConversationChangeReason,
        },
    };

    let fixture = Fixture::configured(json!({"toolMode": "shell"}), None, Vec::new()).await;
    let environment = fixture.session.inner.environment.clone();
    let runtime = AgentSessionRuntime::new(
        environment,
        fixture.session.clone(),
        AgentSessionRuntimeServices {
            cwd: fixture.dir.path().to_path_buf(),
            agent_dir: fixture.dir.path().join("agent"),
        },
        Arc::new(|_| Box::pin(async { panic!("tree navigation replaced the session") })),
        Vec::new(),
        None,
    );
    let target = {
        let mut manager = fixture.session.session_manager().lock();
        let target = manager.append_thinking_level_change("low").unwrap();
        manager.append_thinking_level_change("high").unwrap();
        target
    };
    fixture.fifo("gate").await;
    let task = fixture
        .bash(json!({
            "command": "echo ready; read -r _ < gate; echo done",
            "background": true
        }))
        .await;
    let id = task_id(&task);
    let old_call = fixture.bridge.register_call("old-shell".to_owned(), None);
    let mut transition = runtime
        .begin_transition(None, ConversationChangeReason::NavigateTree, false)
        .unwrap();
    let original_generation = transition.key.generation;
    runtime
        .navigate_tree_accepted(
            &mut transition,
            &target,
            NavigateTreeOptions::default(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(transition.current.generation, original_generation + 1);
    let old_request = fixture.request(&old_call, LIST, Value::Null).await;
    let listed = fixture.task(json!({"action": "list"})).await;
    fixture.release("gate").await;
    timeout(TEST_LIMIT, async {
        while !fixture
            .task(json!({"action": "list"}))
            .await
            .text
            .contains("exited with code 0")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut notice = None;
    fixture
        .session
        .inner
        .shell_tasks
        .report_completions(|content| {
            notice = Some(content);
            Ok::<_, ()>(())
        })
        .unwrap();
    assert!(notice.is_none(), "{notice:?}");
    assert!(!old_request.ok);
    assert!(
        old_request
            .error
            .unwrap()
            .contains("conversation generation")
    );
    assert!(
        listed.text.starts_with(&format!("{id}\trunning\t")),
        "{}",
        listed.text
    );
    assert!(
        listed
            .text
            .contains(&format!("generation {original_generation}")),
        "{}",
        listed.text
    );
}

#[tokio::test]
async fn bash_commands_keep_tasks_and_reject_old_calls_after_session_switch() {
    use crate::core::{
        agent_session_runtime::{
            AgentSessionRuntime, AgentSessionRuntimeServices, CreateAgentSessionRuntimeResult,
        },
        messages::AgentMessage,
        session_manager::{NewSessionOptions, SessionManager, SessionStorage},
    };

    let fixture = Fixture::new().await;
    let environment = fixture.session.inner.environment.clone();
    let settings = fixture.session.inner.settings.clone();
    let runtime = AgentSessionRuntime::new(
        environment.clone(),
        fixture.session.clone(),
        AgentSessionRuntimeServices {
            cwd: fixture.dir.path().to_path_buf(),
            agent_dir: fixture.dir.path().join("agent"),
        },
        Arc::new(move |options| {
            let environment = environment.clone().with_cwd(&options.cwd);
            let settings = settings.clone();
            Box::pin(async move {
                let session = create_agent_session(
                    &environment,
                    CreateAgentSessionOptions {
                        agent_dir: Some(options.agent_dir.clone()),
                        settings_manager: Some(settings),
                        session_manager: Some(options.session_manager),
                        ..Default::default()
                    },
                )
                .await?
                .session;
                Ok(CreateAgentSessionRuntimeResult {
                    session,
                    model_fallback_message: None,
                    services: AgentSessionRuntimeServices {
                        cwd: options.cwd,
                        agent_dir: options.agent_dir,
                    },
                    diagnostics: Vec::new(),
                })
            })
        }),
        Vec::new(),
        None,
    );
    let mut target = SessionManager::create(
        &fixture.session.inner.environment,
        None,
        NewSessionOptions::default(),
    )
    .unwrap();
    target
        .append_message(AgentMessage::new(json!({
            "role": "user", "content": "target conversation", "timestamp": 0
        })))
        .unwrap();
    let target_file = target.get_session_file().unwrap().to_path_buf();
    fixture.fifo("gate").await;
    let result = fixture
        .bash(json!({
            "command": "echo ready; read -r _ < gate; echo done",
            "background": true,
        }))
        .await;
    let id = task_id(&result);
    let old_call = fixture.bridge.register_call("old-shell".to_owned(), None);
    runtime
        .switch_session(&target_file, Default::default())
        .await
        .unwrap();
    let session = runtime.session();
    let dir = tempfile::tempdir().unwrap();
    let bridge = BashCommands::new(&session.inner);
    let current = Fixture {
        dir,
        session,
        bridge,
    };
    let listed = current.task(json!({"action": "list"})).await;
    assert!(
        listed.text.contains(&format!("{id}\trunning\t")),
        "{}",
        listed.text
    );
    assert!(listed.text.contains("generation 1"), "{}", listed.text);
    let stale = fixture.request(&old_call, LIST, Value::Null).await;
    assert!(
        stale
            .error
            .is_some_and(|error| error.contains("conversation generation"))
    );
    fixture.release("gate").await;
    let waited = current.task(json!({"action": "wait", "id": id})).await;
    assert!(waited.text.contains("done"), "{}", waited.text);
}
