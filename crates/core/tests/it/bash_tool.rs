use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use pixy_core::{
    core::tools::bash::{
        BashExecError, BashOperations, BashToolOptions, ExecOptions, ExecOutcome,
        LocalShellOperations, create_bash_tool_definition, create_local_bash_operations,
    },
    utils::{
        child_process::{StdioActivity, wait_for_child_process},
        platform::HostPlatform,
        shell::{
            CommandTransport, ProbeOutput, ShellConfig, ShellContext, ShellProbe, SystemShellProbe,
            get_shell_config,
        },
    },
};
use pixy_identity::{
    ENV_MODEL, ENV_PROVIDER, ENV_REASONING_LEVEL, ENV_SESSION_FILE, ENV_SESSION_ID,
};
use regex::Regex;
use serde_json::{Value, json};
use tokio::{process::Command, sync::mpsc};

use super::bash_support::{
    FaultyFileSystem, Sandbox, environment, numbers, printing, run_tool, scripted, text_of,
};

fn bash(options: BashToolOptions) -> pixy_core::core::extensions::types::ToolDefinition {
    create_bash_tool_definition(Some(&options))
}

fn with_operations(operations: Arc<dyn BashOperations>) -> BashToolOptions {
    BashToolOptions {
        operations: Some(operations),
        ..BashToolOptions::default()
    }
}

fn truncation(details: &Option<Value>) -> &Value {
    &details.as_ref().expect("details")["truncation"]
}

fn silent() -> ExecOptions {
    ExecOptions {
        on_data: Arc::new(|_| {}),
        data_gate: None,
        signal: None,
        timeout: None,
        env: None,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bash_commands_reach_inactive_tools_and_attach_images_to_the_call_that_read_them() {
    use std::{fs, os::unix::fs::PermissionsExt};

    use pixy_agent::types::{AgentMessage, AgentToolResult};
    use pixy_ai::{
        providers::faux::{FauxAssistantMessageOptions, faux_assistant_message, faux_tool_call},
        types::{InputContent, Message, StopReason},
    };
    use pixy_core::core::{agent_session::PromptOptions, extensions::ToolExposure};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixStream,
    };

    use crate::session_support::{HarnessOptions, create_harness, text_tool};

    async fn request(socket: &str, call: &str, tool: &str, args: Value) -> Value {
        let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
        let line = json!({"call": call, "tool": tool, "args": args});
        stream
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        stream.read_line(&mut reply).await.unwrap();
        assert!(reply.ends_with('\n'));
        serde_json::from_str(&reply).unwrap()
    }

    let mut mcp = text_tool("mcp__test__echo", |_| {
        Box::pin(async {
            Ok(AgentToolResult {
                content: Some(vec![InputContent::Text("MCP result".into())]),
                ..Default::default()
            })
        })
    });
    mcp.options.exposure = ToolExposure::Codemode;
    let mut hidden = mcp.clone();
    Arc::make_mut(&mut hidden.declaration).name = "mcp__test__hidden".to_owned();
    hidden.options.exposure = ToolExposure::Hidden;
    let harness = create_harness(HarnessOptions {
        tools: vec![mcp, hidden],
        settings: Some(
            serde_json::from_value(json!({
                "toolMode": "direct", "experimental": {"bash": {"commands": true}},
            }))
            .unwrap(),
        ),
        initial_active_tool_names: Some(vec!["bash".into()]),
        ..Default::default()
    })
    .await;
    assert_eq!(harness.session.get_active_tool_names(), ["bash"]);
    let project = harness.root.join("project");
    let png = project.join("a.png");
    image::RgbImage::from_pixel(1, 1, image::Rgb([0, 0, 0]))
        .save(&png)
        .unwrap();
    fs::write(project.join("note.txt"), "visible text").unwrap();
    for fifo in ["first.done", "second.done"] {
        let status = std::process::Command::new("mkfifo")
            .arg(project.join(fifo))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let calls = ["first", "second"].map(|id| {
        faux_tool_call(
            "bash",
            json!({"command": format!(
                "printf '%s\\n' \"$PIXY_TOOL_SOCKET\" \"$PIXY_TOOL_CALL\" \"${{PATH%%:*}}\" > {id}.tmp && mv {id}.tmp {id}.ready; read -r _ < {id}.done"
            ), "timeout": 8}),
            Some(id.to_owned()),
        )
    }).to_vec();
    harness.set_responses(vec![
        faux_assistant_message(
            calls,
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    let prompt = harness.session.prompt("go", PromptOptions::default());
    tokio::pin!(prompt);
    let run = async {
        let read_endpoint = |id: &str| {
            let path = project.join(format!("{id}.ready"));
            async move {
                loop {
                    match tokio::fs::read_to_string(&path).await {
                        Ok(endpoint) => break endpoint,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => panic!("{error}"),
                    }
                }
            }
        };
        let (first, second) = tokio::join!(read_endpoint("first"), read_endpoint("second"));
        let endpoints = [first, second];
        let endpoints = endpoints
            .each_ref()
            .map(|line| line.lines().collect::<Vec<_>>());
        let [socket, first, bin] = endpoints[0].as_slice() else {
            panic!("invalid first endpoint")
        };
        let [second_socket, second, second_bin] = endpoints[1].as_slice() else {
            panic!("invalid second endpoint")
        };
        assert_eq!(socket, second_socket);
        assert_eq!(bin, second_bin);
        assert_ne!(first, second);
        let bin = PathBuf::from(bin);
        assert_eq!(
            fs::metadata(&bin).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::read_link(bin.join("pixy")).unwrap(),
            std::env::current_exe().unwrap()
        );

        let list = request(socket, first, "--list", Value::Null).await;
        let list = list["text"].as_str().unwrap();
        for name in [
            "read",
            "write",
            "edit",
            "grep",
            "find",
            "webfetch",
            "mcp__test__echo",
        ] {
            assert!(
                list.lines()
                    .any(|line| line.starts_with(&format!("{name} {{"))),
                "{list}"
            );
        }
        for name in ["bash", "codemode", "mcp__test__hidden"] {
            assert!(
                !list
                    .lines()
                    .any(|line| line.starts_with(&format!("{name} {{"))),
                "{list}"
            );
        }
        let describe = request(socket, first, "--describe", json!("read")).await;
        let schema: Value = serde_json::from_str(describe["text"].as_str().unwrap()).unwrap();
        assert!(
            schema["parameters"]["required"]
                .as_array()
                .unwrap()
                .contains(&json!("path"))
        );
        let invalid = request(socket, first, "read", json!({})).await;
        assert_eq!(invalid["ok"], false);
        assert!(invalid["error"].as_str().unwrap().contains("path"));
        let missing = request(socket, first, "read", json!({"path":"missing.txt"})).await;
        assert_eq!(missing["ok"], false);
        assert!(missing["error"].as_str().unwrap().contains("missing.txt"));
        let mcp = request(socket, first, "mcp__test__echo", json!({})).await;
        assert_eq!(mcp, json!({"ok":true,"text":"MCP result","error":null}));
        let image = request(socket, second, "read", json!({"path":"a.png"})).await;
        assert_eq!(image["ok"], true);
        assert!(
            image["text"]
                .as_str()
                .unwrap()
                .lines()
                .any(|line| line == "[image attached: a.png]")
        );
        let plain = request(socket, first, "read", json!({"path":"note.txt"})).await;
        assert!(plain["text"].as_str().unwrap().contains("visible text"));
        for id in ["first", "second"] {
            let path = project.join(format!("{id}.done"));
            tokio::task::spawn_blocking(move || fs::write(path, "\n").unwrap())
                .await
                .unwrap();
        }
        (socket.to_string(), second.to_string())
    };
    let (socket, call) = tokio::select! {
        result = &mut prompt => panic!("Bash calls ended before the bridge was exercised: {result:?}\n{:?}", harness.session.messages()),
        endpoint = tokio::time::timeout(Duration::from_secs(60), run) => endpoint.expect("bridge exercise did not finish within 60 s"),
    };
    prompt.await.unwrap();
    let expired = request(&socket, &call, "--list", Value::Null).await;
    assert_eq!(expired["ok"], false);
    assert!(expired["error"].as_str().unwrap().contains("expired"));

    let results = harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    for result in results {
        assert!(!result.is_error);
        let images = result
            .content
            .iter()
            .filter(|block| matches!(block, InputContent::Image(_)))
            .count();
        assert_eq!(images, usize::from(result.tool_call_id == "second"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shell_tool_mode_enables_bash_description_and_runtime_features_by_default() {
    use pixy_agent::types::AgentMessage;
    use pixy_ai::{
        providers::faux::{FauxAssistantMessageOptions, faux_assistant_message, faux_tool_call},
        types::{InputContent, Message, StopReason},
    };
    use pixy_core::core::agent_session::PromptOptions;

    use crate::session_support::{HarnessOptions, create_harness};

    let harness = create_harness(HarnessOptions {
        settings: Some(serde_json::from_value(json!({"toolMode": "shell"})).unwrap()),
        uses_default_tools: true,
        ..Default::default()
    })
    .await;

    assert_eq!(harness.session.get_active_tool_names(), ["bash"]);
    let definition = harness.session.get_tool_definition("bash").unwrap();
    let description = &definition.declaration.description;
    for note in [
        "Runs on ",
        "use a quoted heredoc",
        "Pixy commands in this shell:",
        "To look at an image file, run pixy tool read",
    ] {
        assert!(description.contains(note), "{description}");
    }
    let calls = [
        ("shell-search", "grep -F absent /dev/null"),
        ("shell-socket", "test -S \"$PIXY_TOOL_SOCKET\""),
    ]
    .map(|(id, command)| faux_tool_call("bash", json!({"command": command}), Some(id.to_owned())));
    harness.set_responses(vec![
        faux_assistant_message(
            calls.to_vec(),
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();

    let results = harness
        .session
        .messages()
        .into_iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) => Some(result),
            _ => None,
        })
        .collect::<Vec<_>>();
    let result = results
        .iter()
        .find(|result| result.tool_call_id == "shell-search")
        .unwrap();
    assert!(!result.is_error, "{result:?}");
    let socket = results
        .iter()
        .find(|result| result.tool_call_id == "shell-socket")
        .unwrap();
    assert!(!socket.is_error, "{socket:?}");
    assert!(
        matches!(&result.content[..], [InputContent::Text(text)] if text.text == "(no matches)")
    );
}

#[tokio::test]
async fn shell_tool_mode_respects_an_explicit_commands_opt_out() {
    use crate::session_support::{HarnessOptions, create_harness};

    let harness = create_harness(HarnessOptions {
        settings: Some(
            serde_json::from_value(json!({
                "toolMode": "shell", "experimental": {"bash": {"commands": false}},
            }))
            .unwrap(),
        ),
        uses_default_tools: true,
        ..Default::default()
    })
    .await;
    assert_eq!(harness.session.get_active_tool_names(), ["bash"]);
    let definition = harness.session.get_tool_definition("bash").unwrap();
    assert!(definition.options.reaches_tools.is_none());
    let description = &definition.declaration.description;
    assert!(!description.contains("Pixy commands in this shell:"));
    assert!(!description.contains("pixy tool read"));
    assert!(description.contains("use a quoted heredoc"));
}

#[tokio::test]
async fn shell_tool_description_appends_the_detach_hint_only_when_enabled() {
    use crate::session_support::{HarnessOptions, create_harness};

    let hint = "For a job that should keep running, start it detached and log to a file: nohup CMD > LOG 2>&1 &  then read LOG later.";
    for (bash, enabled) in [
        (json!({}), false),
        (json!({"detachHint": false}), false),
        (json!({"detachHint": true}), true),
    ] {
        let harness = create_harness(HarnessOptions {
            settings: Some(
                serde_json::from_value(
                    json!({"toolMode": "shell", "experimental": {"bash": bash}}),
                )
                .unwrap(),
            ),
            uses_default_tools: true,
            ..Default::default()
        })
        .await;
        let definition = harness.session.get_tool_definition("bash").unwrap();
        assert_eq!(definition.declaration.description.contains(hint), enabled);
        if enabled {
            assert!(definition.declaration.description.ends_with(hint));
        }
    }
}

#[tokio::test]
async fn direct_and_codemode_add_only_the_platform_note_to_the_baseline_bash_description() {
    use crate::session_support::{HarnessOptions, create_harness};

    let baseline = create_bash_tool_definition(None);
    for mode in ["direct", "codemode"] {
        let harness = create_harness(HarnessOptions {
            settings: Some(serde_json::from_value(json!({"toolMode": mode})).unwrap()),
            uses_default_tools: true,
            ..Default::default()
        })
        .await;
        let definition = harness.session.get_tool_definition("bash").unwrap();
        let (description, platform_note) =
            definition.declaration.description.split_once('\n').unwrap();
        assert_eq!(description, baseline.declaration.description, "{mode}");
        assert!(
            platform_note.starts_with("Runs on ") && !platform_note.contains('\n'),
            "{mode}: {platform_note}"
        );
        assert!(definition.options.reaches_tools.is_none(), "{mode}");
    }
}

#[tokio::test]
async fn should_execute_simple_commands() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo 'test output'"}),
        None,
    )
    .await;
    let result = run.ok();
    assert!(text_of(result).contains("test output"));
    assert!(result.details.is_none());
}

#[tokio::test]
async fn should_report_non_zero_exit_codes_as_error_results_with_structured_content() {
    let sandbox = Sandbox::new();
    let runner = sandbox.runner();
    let tool = bash(BashToolOptions::default());

    let failed = run_tool(&tool, &runner, json!({"command": "echo out; exit 3"}), None).await;
    let result = failed.ok();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(text_of(result), "out\n\n\nCommand exited with code 3");
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["output"], "out\n");
    assert_eq!(structured["truncated"], false);
    assert_eq!(structured["exit_code"], 3);
    assert!(structured["wall_time_seconds"].is_number());
    assert!(structured.get("full_output_path").is_none());

    let fine = run_tool(&tool, &runner, json!({"command": "echo fine"}), None).await;
    let ok = fine.ok();
    assert_eq!(ok.is_error, None);
    let structured = ok.structured_content.as_ref().unwrap();
    assert_eq!(structured["output"], "fine\n");
    assert_eq!(structured["exit_code"], 0);

    let empty = run_tool(&tool, &runner, json!({"command": "true"}), None).await;
    let empty = empty.ok();
    assert_eq!(text_of(empty), "(no output)");
    let structured = empty.structured_content.as_ref().unwrap();
    assert_eq!(structured["output"], "");
    assert_eq!(structured["truncated"], false);
}

#[tokio::test]
async fn should_return_up_to_1_mib_of_output_in_structured_content() {
    let sandbox = Sandbox::new();
    let runner = sandbox.runner();
    let tool = bash(BashToolOptions::default());

    let medium = run_tool(&tool, &runner, json!({"command": "seq 1 3000"}), None).await;
    let medium = medium.ok();
    assert!(!text_of(medium).contains("\n1\n2\n"));
    assert_eq!(truncation(&medium.details)["truncated"], true);
    let structured = medium.structured_content.as_ref().unwrap();
    assert_eq!(structured["truncated"], false);
    assert_eq!(structured["output"], numbers(3000));

    let large = run_tool(&tool, &runner, json!({"command": "seq 1 300000"}), None).await;
    let large = large.ok();
    let structured = large.structured_content.as_ref().unwrap();
    assert_eq!(structured["truncated"], true);
    let output = structured["output"].as_str().unwrap();
    assert!(output.starts_with("1\n2\n3\n"));
    assert!(output.ends_with("299999\n300000\n"));
    assert!(
        Regex::new(r"\n\n\[\.\.\. \d+ bytes omitted \.\.\.\]\n\n")
            .unwrap()
            .is_match(output)
    );
    assert!(output.len() < 1024 * 1024 + 100);
    let path = structured["full_output_path"].as_str().unwrap();
    assert_eq!(
        Some(path),
        large.details.as_ref().unwrap()["fullOutputPath"].as_str()
    );
    assert!(std::fs::read_to_string(path).unwrap().ends_with("300000\n"));
}

#[cfg(not(windows))]
#[tokio::test]
async fn should_map_signal_killed_commands_to_128_plus_the_signal_number() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None);
    for (signal, exit_code) in [("KILL", 137), ("TERM", 143)] {
        let result = operations
            .exec(format!("kill -{signal} $$"), sandbox.cwd.clone(), silent())
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(exit_code));
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn should_report_signal_killed_commands_as_errors_while_preserving_partial_output() {
    let sandbox = Sandbox::new();
    let runner = sandbox.runner();
    let tool = bash(BashToolOptions::default());
    for (signal, exit_code) in [("KILL", 137), ("TERM", 143)] {
        let run = run_tool(
            &tool,
            &runner,
            json!({"command": format!("printf 'before-kill\\n'; kill -{signal} $$")}),
            None,
        )
        .await;
        let result = run.ok();
        assert_eq!(result.is_error, Some(true));
        let pattern = format!(r"before-kill\s+Command exited with code {exit_code}$");
        assert!(
            Regex::new(&pattern).unwrap().is_match(&text_of(result)),
            "{}",
            text_of(result)
        );
    }
}

#[tokio::test]
async fn should_reject_a_null_exit_code_from_custom_operations() {
    let sandbox = Sandbox::new();
    let operations = scripted(Box::new(|options| {
        (options.on_data)(b"partial\n");
        Ok(ExecOutcome { exit_code: None })
    }));
    let tool = bash(with_operations(operations));
    let run = run_tool(&tool, &sandbox.runner(), json!({"command": "remote"}), None).await;
    assert!(
        Regex::new(r"partial\s+Command terminated without an exit code$")
            .unwrap()
            .is_match(run.error()),
        "{}",
        run.error()
    );
}

#[tokio::test]
async fn should_respect_timeout() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "sleep 30", "timeout": 0.05}),
        None,
    )
    .await;
    assert!(
        run.error().to_lowercase().contains("timed out"),
        "{}",
        run.error()
    );
}

#[tokio::test]
async fn should_include_full_output_path_for_truncated_timeout_and_abort_errors() {
    let sandbox = Sandbox::new();
    let runner = sandbox.runner();
    let showing = Regex::new(r"\[Showing lines \d+-\d+ of \d+\. Full output: ").unwrap();
    let full_output_path = Regex::new(r"Full output: ([^\]\n]+)").unwrap();
    for (error, expected) in [
        (
            BashExecError::Timeout {
                timeout: "5".to_owned(),
                shell_exit: None,
            },
            "Command timed out after 5 seconds",
        ),
        (BashExecError::Aborted, "Command aborted"),
    ] {
        let operations = scripted(Box::new(move |options| {
            for i in 1..=3000 {
                (options.on_data)(format!("{i}\n").as_bytes());
            }
            Err(error.clone())
        }));
        let tool = bash(with_operations(operations));
        let run = run_tool(&tool, &runner, json!({"command": "chatty-fail"}), None).await;
        let message = run.error();
        assert!(message.contains(expected), "{message}");
        assert!(showing.is_match(message));
        assert!(!message.contains("Full output: undefined"));
        let path = full_output_path.captures(message).unwrap()[1].to_owned();
        let full_output = std::fs::read_to_string(&path).unwrap();
        assert!(full_output.contains("1\n2\n3"));
        assert!(full_output.contains("2998\n2999\n3000"));
    }
}

#[tokio::test]
async fn should_throw_error_when_cwd_does_not_exist() {
    let sandbox = Sandbox::new();
    let missing = PathBuf::from("/this/directory/definitely/does/not/exist/12345");
    let runner = pixy_core::core::extensions::runner::ExtensionRunner::new(environment(
        &missing,
        sandbox.temp.path(),
    ));
    let tool = bash(BashToolOptions::default());
    let run = run_tool(&tool, &runner, json!({"command": "echo test"}), None).await;
    assert!(run.error().contains("Working directory does not exist"));
}

#[tokio::test]
async fn should_handle_process_spawn_errors() {
    let sandbox = Sandbox::new();
    let operations = LocalShellOperations::new(
        "bash",
        sandbox.environment(),
        Arc::new(|_| {
            Ok(ShellConfig {
                shell: "/nonexistent-shell-path-xyz123".into(),
                args: vec!["-c".into()],
                command_transport: None,
            })
        }),
    );
    let tool = bash(with_operations(Arc::new(operations)));
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo test"}),
        None,
    )
    .await;
    assert!(run.error().contains("ENOENT"), "{}", run.error());
}

#[tokio::test]
async fn should_pass_shell_path_through_to_shell_resolution() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let operations = scripted(Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let tool = bash(BashToolOptions {
        shell_path: Some("/custom/bash".into()),
        operations: Some(operations),
        ..BashToolOptions::default()
    });
    run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo test"}),
        None,
    )
    .await
    .ok();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let local = create_local_bash_operations(sandbox.environment(), Some("/custom/bash".into()));
    let error = local
        .exec("echo test".into(), sandbox.cwd.clone(), silent())
        .await
        .unwrap_err();
    assert_eq!(error.message(), "Custom shell path not found: /custom/bash");
}

#[tokio::test]
async fn should_send_commands_over_stdin_when_shell_resolution_requires_it() {
    let sandbox = Sandbox::new();
    let operations = LocalShellOperations::new(
        "bash",
        sandbox.environment(),
        Arc::new(|environment| {
            let bash = get_shell_config(
                &ShellContext {
                    platform: HostPlatform::current(),
                    environment,
                    probe: &SystemShellProbe::for_session(environment),
                },
                None,
            )?;
            Ok(ShellConfig {
                shell: bash.shell,
                args: vec!["-c".into(), "cat".into()],
                command_transport: Some(CommandTransport::Stdin),
            })
        }),
    );
    let chunks = Arc::new(Mutex::new(Vec::new()));
    let sink = chunks.clone();
    let command = "name='World'; echo \"Hello, ${name}!\"; count=3; for i in $(seq 1 ${count}); do echo \"Iteration ${i} of ${count}\"; done";
    let result = operations
        .exec(
            command.to_owned(),
            sandbox.cwd.clone(),
            ExecOptions {
                on_data: Arc::new(move |data| sink.lock().unwrap().extend_from_slice(data)),
                ..silent()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(
        String::from_utf8(chunks.lock().unwrap().clone()).unwrap(),
        command
    );
}

struct EverythingExists;

impl ShellProbe for EverythingExists {
    fn path_exists(&self, _path: &str) -> bool {
        true
    }

    fn run(&self, _program: &str, _args: &[&str], _timeout: Duration) -> ProbeOutput {
        ProbeOutput::default()
    }
}

#[test]
fn should_resolve_legacy_wsl_bash_exe_to_stdin_command_transport() {
    let sandbox = Sandbox::new();
    let environment = sandbox.environment();
    let shell_path = "C:\\Windows\\System32\\bash.exe";
    let config = get_shell_config(
        &ShellContext {
            platform: HostPlatform::Win32,
            environment: &environment,
            probe: &EverythingExists,
        },
        Some(shell_path),
    )
    .unwrap();
    assert_eq!(
        config,
        ShellConfig {
            shell: shell_path.into(),
            args: vec!["-s".into()],
            command_transport: Some(CommandTransport::Stdin),
        }
    );
}

#[tokio::test]
async fn should_prepend_command_prefix_when_configured() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions {
        command_prefix: Some("export TEST_VAR=hello".into()),
        ..BashToolOptions::default()
    });
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo $TEST_VAR"}),
        None,
    )
    .await;
    assert_eq!(text_of(run.ok()).trim(), "hello");
}

#[tokio::test]
async fn should_include_output_from_both_prefix_and_command() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions {
        command_prefix: Some("echo prefix-output".into()),
        ..BashToolOptions::default()
    });
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo command-output"}),
        None,
    )
    .await;
    assert_eq!(text_of(run.ok()).trim(), "prefix-output\ncommand-output");
}

#[tokio::test]
async fn should_work_without_command_prefix() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "echo no-prefix"}),
        None,
    )
    .await;
    assert_eq!(text_of(run.ok()).trim(), "no-prefix");
}

#[tokio::test]
async fn should_coalesce_streaming_updates_for_chatty_output() {
    let sandbox = Sandbox::new();
    let operations = scripted(Box::new(|options| {
        for i in 0..5000 {
            (options.on_data)(format!("line {i}\n").as_bytes());
        }
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let tool = bash(with_operations(operations));
    let run = run_tool(&tool, &sandbox.runner(), json!({"command": "chatty"}), None).await;
    assert!(run.updates.len() < 25, "{}", run.updates.len());
    assert!(text_of(run.ok()).contains("line 4999"));
}

#[tokio::test]
async fn should_not_count_a_trailing_newline_as_an_extra_truncated_bash_output_line() {
    let sandbox = Sandbox::new();
    let operations = scripted(Box::new(|options| {
        for i in 1..=4000 {
            (options.on_data)(format!("line-{i:04}\n").as_bytes());
        }
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let tool = bash(with_operations(operations));
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "many-lines"}),
        None,
    )
    .await;
    let result = run.ok();
    let output = text_of(result);
    assert_eq!(truncation(&result.details)["totalLines"], 4000);
    assert_eq!(truncation(&result.details)["outputLines"], 2000);
    assert!(output.contains("line-2001"));
    assert!(output.contains("line-4000"));
    assert!(
        Regex::new(r"\[Showing lines 2001-4000 of 4000\. Full output: ")
            .unwrap()
            .is_match(&output)
    );
    assert!(!output.contains("4001"));
}

fn chunked(data: Vec<u8>, size: usize) -> Arc<dyn BashOperations> {
    scripted(Box::new(move |options| {
        for chunk in data.chunks(size) {
            (options.on_data)(chunk);
        }
        Ok(ExecOutcome { exit_code: Some(0) })
    }))
}

#[tokio::test]
async fn should_show_the_end_of_an_over_long_last_line_after_a_short_line() {
    let sandbox = Sandbox::new();
    let long_line = format!("{}END", "y".repeat(219_000));
    let operations = chunked(format!("first line\n{long_line}\n").into_bytes(), 8192);
    let tool = bash(with_operations(operations));
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "grep -n x bundle.min.js"}),
        None,
    )
    .await;
    let result = run.ok();
    let output = text_of(result);
    assert_eq!(truncation(&result.details)["lastLinePartial"], true);
    assert!(output.contains("yyyyEND"));
    assert!(
        Regex::new(r"\[Showing last 50\.0KB of line 2 ")
            .unwrap()
            .is_match(&output)
    );
}

#[tokio::test]
async fn should_show_the_end_of_an_over_long_line_followed_by_a_blank_line() {
    let sandbox = Sandbox::new();
    let line_end = Regex::new(r"^y+END\r?\n").unwrap();
    let showing_last = Regex::new(r"\[Showing last 50\.0KB of line 2 ").unwrap();
    for (length, eol) in [(60_000, "\n"), (219_000, "\n"), (219_000, "\r\n")] {
        let long_line = format!("{}END", "y".repeat(length));
        let operations = chunked(
            format!("first line{eol}{long_line}{eol}{eol}").into_bytes(),
            8192,
        );
        let tool = bash(with_operations(operations));
        let run = run_tool(
            &tool,
            &sandbox.runner(),
            json!({"command": "long-line"}),
            None,
        )
        .await;
        let result = run.ok();
        let output = text_of(result);
        assert_eq!(truncation(&result.details)["lastLinePartial"], true);
        assert!(line_end.is_match(&output), "{length} {eol:?}");
        assert!(showing_last.is_match(&output));
    }
}

#[tokio::test]
async fn should_decode_utf_8_characters_split_across_output_chunks() {
    let sandbox = Sandbox::new();
    let euro = "€\n".as_bytes().to_vec();
    let operations = scripted(Box::new(move |options| {
        (options.on_data)(&euro[..1]);
        (options.on_data)(&euro[1..]);
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let tool = bash(with_operations(operations));
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "split-utf8"}),
        None,
    )
    .await;
    assert_eq!(text_of(run.ok()).trim(), "€");
}

#[tokio::test]
async fn should_expose_local_bash_operations_for_extension_reuse() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None);
    let chunks = Arc::new(Mutex::new(Vec::new()));
    let sink = chunks.clone();
    let mut env = indexmap::IndexMap::new();
    env.insert(
        "TEST_LOCAL_BASH_OPS".to_owned(),
        Some("from-local-ops".to_owned()),
    );
    let result = operations
        .exec(
            "echo $TEST_LOCAL_BASH_OPS".into(),
            sandbox.cwd.clone(),
            ExecOptions {
                on_data: Arc::new(move |data| sink.lock().unwrap().extend_from_slice(data)),
                env: Some(env),
                ..silent()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(0));
    assert_eq!(
        String::from_utf8(chunks.lock().unwrap().clone())
            .unwrap()
            .trim(),
        "from-local-ops"
    );
}

#[tokio::test]
async fn should_persist_full_output_when_truncation_happens_by_line_count_only() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "seq 3000"}),
        None,
    )
    .await;
    let result = run.ok();
    let output = text_of(result);
    let details = result.details.as_ref().unwrap();
    assert_eq!(details["truncation"]["truncated"], true);
    assert_eq!(details["truncation"]["truncatedBy"], "lines");
    let path = details["fullOutputPath"]
        .as_str()
        .expect("full output path");
    assert!(
        Regex::new(r"\[Showing lines \d+-\d+ of \d+\. Full output: ")
            .unwrap()
            .is_match(&output)
    );
    assert!(!output.contains("Full output: undefined"));
    let full_output = std::fs::read_to_string(path).unwrap();
    assert!(full_output.contains("1\n2\n3"));
    assert!(full_output.contains("2998\n2999\n3000"));
}

#[tokio::test]
async fn bash_uses_ctx_cwd_when_provided() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions {
        expose_session_environment: false,
        ..BashToolOptions::default()
    });
    let run = run_tool(&tool, &sandbox.runner(), json!({"command": "pwd"}), None).await;
    let expected = sandbox.cwd.to_str().unwrap();
    let expected = if cfg!(windows) {
        let mut chars = expected.chars();
        let drive = chars.next().unwrap().to_ascii_lowercase();
        format!("/{drive}{}", chars.as_str()[1..].replace('\\', "/"))
    } else {
        expected.to_owned()
    };
    assert!(text_of(run.ok()).contains(&expected));
}

#[tokio::test]
async fn ignores_output_callbacks_after_bash_operations_resolve() {
    let sandbox = Sandbox::new();
    let operations = scripted(Box::new(|options| {
        (options.on_data)(b"before\n");
        let late = options.on_data.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            late(b"late\n");
        });
        Ok(ExecOutcome { exit_code: Some(0) })
    }));
    let tool = bash(with_operations(operations));
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "late-output"}),
        None,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(text_of(run.ok()).trim(), "before");
}

#[cfg(not(windows))]
async fn run_expecting_timeout(command: &str, timeout: f64) -> Result<String, String> {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": command, "timeout": timeout}),
        None,
    )
    .await;
    match run.result {
        Err(message) => Ok(message),
        Ok(_) => Err("the command finished before the timeout".to_owned()),
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn reports_the_shell_s_exit_code_and_stops_a_background_writer() {
    let sandbox = Sandbox::new();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "(while :; do echo tick; done) & echo boom >&2; exit 3", "timeout": 1.0}),
        None,
    )
    .await;
    let result = run.ok();
    assert_eq!(result.is_error, Some(true));
    let output = text_of(result);
    let full_output = result
        .details
        .as_ref()
        .and_then(|details| details["fullOutputPath"].as_str())
        .map(|path| std::fs::read_to_string(path).unwrap());
    assert!(
        full_output.as_deref().unwrap_or(&output).contains("boom"),
        "{output}"
    );
    assert!(output.contains("Command exited with code 3"), "{output}");
    assert!(output.contains("Stopped "), "{output}");
    assert!(!output.contains("background: true"), "{output}");
}

#[cfg(not(windows))]
#[tokio::test]
async fn keeps_the_plain_timeout_message_when_the_shell_was_still_running_at_the_deadline() {
    let message = run_expecting_timeout("echo started; sleep 30", 0.3)
        .await
        .unwrap();
    assert!(
        Regex::new(r"started\s+Command timed out after 0\.3 seconds$")
            .unwrap()
            .is_match(&message),
        "{message}"
    );
}

#[tokio::test]
async fn keeps_the_output_tail_when_the_temp_file_open_fails() {
    let sandbox = Sandbox::new();
    let missing = sandbox.temp.path().join("missing");
    let environment = environment(&sandbox.cwd, &missing);
    let runner = pixy_core::core::extensions::runner::ExtensionRunner::new(environment);
    let tool = bash(with_operations(printing(numbers(300_000), 0)));
    let run = run_tool(&tool, &runner, json!({"command": "seq 300000"}), None).await;
    assert_failed_output_file(run.ok(), "ENOENT", &[]);
}

#[tokio::test]
async fn keeps_the_output_tail_when_the_temp_file_write_fails() {
    let sandbox = Sandbox::new();
    let file_system = Arc::new(FaultyFileSystem::new());
    let tool = bash(BashToolOptions {
        operations: Some(printing(numbers(300_000), 0)),
        output_file_system: Some(file_system.clone()),
        ..BashToolOptions::default()
    });
    let run = run_tool(
        &tool,
        &sandbox.runner(),
        json!({"command": "seq 300000"}),
        None,
    )
    .await;
    let created = file_system.created.lock().unwrap().clone();
    assert_failed_output_file(run.ok(), "ENOSPC", &created);
}

fn assert_failed_output_file(
    result: &pixy_agent::types::AgentToolResult,
    code: &str,
    created: &[PathBuf],
) {
    let text = text_of(result);
    assert!(text.contains("\n299999\n300000\n"));
    assert!(
        Regex::new(&format!(
            r"\[Showing lines \d+-300000 of 300000\. Could not save the full output: .*{code}"
        ))
        .unwrap()
        .is_match(&text),
        "{text}"
    );
    let details = result.details.as_ref().unwrap();
    assert!(details.get("fullOutputPath").is_none());
    assert!(details["fullOutputError"].as_str().unwrap().contains(code));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["truncated"], true);
    assert!(structured.get("full_output_path").is_none());
    assert!(
        structured["full_output_error"]
            .as_str()
            .unwrap()
            .contains(code)
    );
    let output = structured["output"].as_str().unwrap();
    assert!(
        Regex::new(r"^\[\.\.\. [1-9]\d* bytes omitted \.\.\.\]\n\n")
            .unwrap()
            .is_match(output)
    );
    assert!(output.ends_with("299999\n300000\n"));
    for path in created {
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn gives_scripts_the_whole_output_when_it_all_fits_in_memory() {
    let sandbox = Sandbox::new();
    let missing = sandbox.temp.path().join("missing");
    let runner = pixy_core::core::extensions::runner::ExtensionRunner::new(environment(
        &sandbox.cwd,
        &missing,
    ));
    let tool = bash(with_operations(printing(numbers(3000), 0)));
    let run = run_tool(&tool, &runner, json!({"command": "seq 3000"}), None).await;
    let result = run.ok();
    assert_eq!(truncation(&result.details)["truncated"], true);
    assert!(
        result.details.as_ref().unwrap()["fullOutputError"]
            .as_str()
            .unwrap()
            .contains("ENOENT")
    );
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["output"], numbers(3000));
    assert_eq!(structured["truncated"], false);
    assert!(structured.get("full_output_error").is_none());
}

#[tokio::test]
async fn keeps_the_end_of_one_over_long_line_for_scripts() {
    let sandbox = Sandbox::new();
    let missing = sandbox.temp.path().join("missing");
    let runner = pixy_core::core::extensions::runner::ExtensionRunner::new(environment(
        &sandbox.cwd,
        &missing,
    ));
    let tool = bash(with_operations(printing(
        format!("{}\n", "x".repeat(300_000)),
        0,
    )));
    let run = run_tool(&tool, &runner, json!({"command": "long-line"}), None).await;
    let structured = run.ok().structured_content.as_ref().unwrap().clone();
    assert_eq!(structured["truncated"], true);
    assert!(
        Regex::new(r"^\[\.\.\. [1-9]\d* bytes omitted \.\.\.\]\n\nx{1000,}\n$")
            .unwrap()
            .is_match(structured["output"].as_str().unwrap())
    );
}

async fn exited_child() -> tokio::process::Child {
    let mut child = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
    child.wait().await.unwrap();
    child
}

#[tokio::test(start_paused = true)]
async fn captures_output_emitted_after_exit_while_a_descendant_holds_stdout_open() {
    let mut child = exited_child().await;
    let (sender, mut receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for _ in 1..=6 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = sender.send(StdioActivity::Data);
        }
        std::future::pending::<()>().await;
    });
    let started = tokio::time::Instant::now();
    let code = wait_for_child_process(&mut child, &mut receiver, true, false)
        .await
        .unwrap();
    assert_eq!(code, Some(0));
    assert_eq!(started.elapsed(), Duration::from_millis(400));
}

#[tokio::test(start_paused = true)]
async fn resolves_after_the_grace_when_a_descendant_holds_stdout_open_but_stays_quiet() {
    let mut child = exited_child().await;
    let (sender, mut receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let _held = sender;
        std::future::pending::<()>().await;
    });
    let started = tokio::time::Instant::now();
    let code = wait_for_child_process(&mut child, &mut receiver, true, false)
        .await
        .unwrap();
    assert_eq!(code, Some(0));
    assert_eq!(started.elapsed(), Duration::from_millis(100));
}

#[tokio::test]
async fn exposes_current_session_state_to_the_bash_tool_environment() {
    use pixy_ai::types::{Model, ThinkingLevel};
    use pixy_core::core::{
        extensions::types::{CoreBindings, ExtensionActions, ExtensionContextActions},
        session_manager::{NewSessionOptions, SessionManager, SessionStorage, share_session},
    };

    let sandbox = Sandbox::new();
    let runner = sandbox.runner();
    let manager = SessionManager::in_memory(
        &sandbox.environment(),
        NewSessionOptions::default(),
        Vec::new(),
    )
    .unwrap();
    let session_id = manager.get_session_id().to_owned();
    let model: Arc<Model> = Arc::new(
        serde_json::from_value(json!({
            "id": "probe-model", "name": "probe-model", "provider": "probe-provider", "api": "openai-completions",
            "baseUrl": "https://example.invalid", "reasoning": true, "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 128000, "maxTokens": 8192,
        }))
        .unwrap(),
    );
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                get_thinking_level: Some(Arc::new(|| ThinkingLevel::High)),
                ..ExtensionActions::default()
            },
            context: ExtensionContextActions {
                get_model: Some(Arc::new(move || Some(model.clone()))),
                ..ExtensionContextActions::default()
            },
            session_manager: Some(share_session(manager)),
            ..CoreBindings::default()
        })
        .await
        .unwrap();
    let tool = bash(BashToolOptions::default());
    let run = run_tool(
        &tool,
        &runner,
        json!({"command": format!(r#"printf '%s\n' "${ENV_SESSION_ID}" "${ENV_PROVIDER}" "${ENV_MODEL}" "${ENV_REASONING_LEVEL}""#)}),
        None,
    )
    .await;
    let output = text_of(run.ok());
    assert_eq!(
        output.lines().collect::<Vec<_>>(),
        [session_id.as_str(), "probe-provider", "probe-model", "high"]
    );
}

#[tokio::test]
async fn removes_the_session_variables_when_exposing_them_is_off() {
    let sandbox = Sandbox::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let tool = bash(BashToolOptions {
        operations: Some(printing(String::new(), 0)),
        expose_session_environment: false,
        spawn_hook: Some(Arc::new(move |context| {
            *sink.lock().unwrap() = context.env.clone().into_iter().collect::<Vec<_>>();
            context
        })),
        ..BashToolOptions::default()
    });
    run_tool(&tool, &sandbox.runner(), json!({"command": "env"}), None)
        .await
        .ok();
    let seen = seen.lock().unwrap().clone();
    for name in [
        ENV_SESSION_ID,
        ENV_SESSION_FILE,
        ENV_PROVIDER,
        ENV_MODEL,
        ENV_REASONING_LEVEL,
    ] {
        assert!(
            seen.iter()
                .any(|(key, value)| key == name && value.is_none()),
            "{name}"
        );
    }
}

#[cfg(unix)]
#[derive(Default)]
struct CountingControl(AtomicUsize);

#[cfg(unix)]
impl pixy_core::utils::shell::ProcessControl for CountingControl {
    fn signal_group(
        &self,
        _pid: u32,
        _signal: pixy_core::utils::shell::KillSignal,
    ) -> std::io::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn signal_process(
        &self,
        _pid: u32,
        _signal: pixy_core::utils::shell::KillSignal,
    ) -> std::io::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn spawn_taskkill(&self, _taskkill: &str, _args: &[String]) -> std::io::Result<()> {
        Ok(())
    }

    fn run_taskkill(
        &self,
        _taskkill: &str,
        _args: &[String],
        _timeout: Duration,
    ) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_dropped_execution_leaves_no_pid_for_the_session_tracker() {
    let sandbox = Sandbox::new();
    let operations = create_local_bash_operations(sandbox.environment(), None)
        .with_process_control(Arc::new(CountingControl::default()));
    let dropped = tokio::time::timeout(
        Duration::from_millis(300),
        operations.exec("sleep 2".into(), sandbox.cwd.clone(), silent()),
    )
    .await;
    assert!(dropped.is_err());
    let control = CountingControl::default();
    operations.detached_children().kill_all(
        HostPlatform::current(),
        &sandbox.environment(),
        &control,
    );
    assert_eq!(control.0.load(Ordering::SeqCst), 0);
}
