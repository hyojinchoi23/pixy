use super::*;
use crate::core::extensions::{CoreBindings, ExtensionActions, ExtensionRunner};

#[cfg(unix)]
struct CleanupControl {
    leader_at_cleanup: parking_lot::Mutex<Vec<bool>>,
}

#[cfg(unix)]
impl ProcessControl for CleanupControl {
    fn signal_group(
        &self,
        pid: u32,
        signal: crate::utils::shell::KillSignal,
    ) -> std::io::Result<()> {
        use crate::utils::shell::KillSignal;
        if matches!(signal, KillSignal::Stop | KillSignal::Kill) {
            self.leader_at_cleanup.lock().push(
                SystemProcessControl
                    .signal_process(pid, KillSignal::Probe)
                    .is_ok(),
            );
        }
        SystemProcessControl.signal_group(pid, signal)
    }

    fn signal_process(
        &self,
        pid: u32,
        signal: crate::utils::shell::KillSignal,
    ) -> std::io::Result<()> {
        SystemProcessControl.signal_process(pid, signal)
    }

    fn spawn_taskkill(&self, taskkill: &str, args: &[String]) -> std::io::Result<()> {
        SystemProcessControl.spawn_taskkill(taskkill, args)
    }

    fn run_taskkill(
        &self,
        taskkill: &str,
        args: &[String],
        timeout: Duration,
    ) -> std::io::Result<()> {
        SystemProcessControl.run_taskkill(taskkill, args, timeout)
    }
}

#[cfg(unix)]
#[tokio::test]
async fn shell_group_cleanup_keeps_the_leader_until_the_last_signal() {
    let dir = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let control = Arc::new(CleanupControl {
        leader_at_cleanup: Default::default(),
    });
    let operations = LocalShellOperations::new(
        "bash",
        environment,
        Arc::new(|_| {
            Ok(ShellConfig {
                shell: "/bin/bash".to_owned(),
                args: vec!["-c".to_owned()],
                command_transport: None,
            })
        }),
    )
    .with_process_control(control.clone());
    let result = operations
        .exec_with_task_process(
            "/bin/sleep 60 & exit 7".to_owned(),
            dir.path().to_owned(),
            ExecOptions {
                on_data: Arc::new(|_| {}),
                data_gate: None,
                signal: None,
                timeout: Some(5.0),
                env: None,
            },
            Arc::new(ShellTaskProcess::new(false, true)),
        )
        .await
        .unwrap();
    assert_eq!(result.exit_code, Some(7));
    assert_eq!(*control.leader_at_cleanup.lock(), [true, true]);
}

#[cfg(unix)]
#[tokio::test]
async fn shell_group_cleanup_signals_even_when_the_count_is_zero() {
    let mut leader = tokio::process::Command::new("/bin/bash")
        .args(["-c", "exit 0"])
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = leader.id().unwrap();
    wait_for_unreaped_child(pid).await.unwrap();
    let control = CleanupControl {
        leader_at_cleanup: Default::default(),
    };
    assert_eq!(stop_shell_leftovers(pid, &control).await, Some(0));
    assert!(leader.wait().await.unwrap().success());
    assert_eq!(*control.leader_at_cleanup.lock(), [true, true]);
}

#[cfg(unix)]
#[tokio::test]
async fn shell_group_membership_wait_does_not_depend_on_signalling_permission() {
    let mut leader = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = leader.id().unwrap();
    let mut member = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .process_group(i32::try_from(pid).unwrap())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    leader.start_kill().unwrap();
    tokio::time::timeout(Duration::from_secs(2), wait_for_unreaped_child(pid))
        .await
        .unwrap()
        .unwrap();
    let waited = tokio::time::timeout(Duration::from_millis(250), wait_for_shell_group(pid)).await;
    member.kill().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), wait_for_shell_group(pid))
        .await
        .unwrap()
        .unwrap();
    leader.wait().await.unwrap();
    assert!(
        waited.is_err(),
        "returned while a group member was still running"
    );
}

#[test]
fn bash_description_matches_the_effective_output_shape() {
    for (settings, expected) in [
        (
            json!({"toolMode": "direct"}),
            "Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full output is saved to a temp file.",
        ),
        (
            json!({"toolMode": "shell"}),
            "Long output keeps its first and last lines within 16.0KB, with the omitted line range and the path of the saved full output.",
        ),
        (
            json!({"toolMode": "shell", "experimental": {"bash": {"outputShape": "middle", "inlineBytes": 40000}}}),
            "Long output keeps its first and last halves within 39.1KB, with the path of the saved full output.",
        ),
    ] {
        let settings = effective_bash_settings(settings.as_object().unwrap());
        let tool = create_bash_tool_definition(Some(&BashToolOptions {
            truncation_description: bash_truncation_description(&settings),
            ..Default::default()
        }));
        assert_eq!(
            tool.declaration.description,
            format!(
                "Execute a bash command in the current working directory. Returns stdout and stderr. {expected} Optionally provide a timeout in seconds."
            )
        );
    }
}

#[test]
fn bash_command_description_is_opt_in() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let baseline = bash_description_notes(&Value::Null, &environment, None, ToolName::Bash);
    let disabled = json!({"commands": false});
    assert_eq!(
        bash_description_notes(&disabled, &environment, None, ToolName::Bash),
        baseline
    );
    let enabled = json!({"commands": true});
    let notes = bash_description_notes(&enabled, &environment, None, ToolName::Bash);
    assert_eq!(&notes[..1], baseline);
    assert_eq!(
        notes[1..],
        [
            "Pixy commands in this shell: webfetch URL (use instead of curl for pages); pixy tool --list | pixy tool NAME --help for other tools (images from read are attached). Set `background: true` to start a task. Manage tasks with `pixy task`. MCP servers the person has set up are reached from this shell: `mcp list` lists their tools, `mcp describe SERVER TOOL` shows one with its input schema, and `mcp call SERVER TOOL '<JSON arguments>'` calls it."
        ]
    );
}

#[test]
fn bash_commands_note_overrides_only_the_enabled_commands_note() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let custom = "Custom shell commands";
    for (enabled, note, expected) in [
        (
            true,
            custom,
            vec![custom.to_owned(), BASH_IMAGE_HINT.to_owned()],
        ),
        (
            true,
            "",
            bash_description_notes(
                &json!({"commands": true, "imageHint": true}),
                &environment,
                None,
                ToolName::Bash,
            )[1..]
                .to_vec(),
        ),
        (false, custom, Vec::new()),
    ] {
        let settings = json!({"commands": enabled, "commandsNote": note, "imageHint": true});
        assert_eq!(
            bash_description_notes(&settings, &environment, None, ToolName::Bash)[1..],
            expected
        );
    }
}

#[test]
fn bash_image_hint_needs_the_commands_setting() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let without_commands = json!({"imageHint": true});
    assert!(
        !bash_description_notes(&without_commands, &environment, None, ToolName::Bash)
            .iter()
            .any(|note| note == BASH_IMAGE_HINT)
    );
    let commands = json!({"commands": true});
    let with_hint = json!({"commands": true, "imageHint": true});
    let base = bash_description_notes(&commands, &environment, None, ToolName::Bash);
    let notes = bash_description_notes(&with_hint, &environment, None, ToolName::Bash);
    assert_eq!(notes.len(), base.len() + 1);
    assert_eq!(notes.last().map(String::as_str), Some(BASH_IMAGE_HINT));
}

#[tokio::test]
async fn bash_tool_commands_default_and_explicit_opt_out_match() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let runner = ExtensionRunner::new(environment.clone());
    let mut observed = Vec::new();
    for settings in [Value::Null, json!({"commands": false})] {
        let operations = Arc::new(|_, _, options: ExecOptions| -> BoxFuture<'static, _> {
            Box::pin(async move {
                let env = options.env.unwrap();
                assert!(!env.contains_key("PIXY_TOOL_SOCKET"));
                assert!(!env.contains_key("PIXY_TOOL_CALL"));
                (options.on_data)(b"unchanged\n");
                Ok(ExecOutcome { exit_code: Some(0) })
            })
        });
        let definition = create_bash_tool_definition(Some(&BashToolOptions {
            operations: Some(operations),
            description_notes: bash_description_notes(
                &settings,
                &environment,
                None,
                ToolName::Bash,
            ),
            ..BashToolOptions::default()
        }));
        let result = (definition.execute)((
            ToolExecution {
                tool_call_id: "bash-call".to_owned(),
                args: json!({"command": "echo unchanged"}),
                signal: None,
                on_update: Arc::new(|_| {}),
            },
            runner.create_tool_context("bash-call", None),
        ))
        .await
        .unwrap();
        observed.push((
            serde_json::to_string(&definition.declaration).unwrap(),
            serde_json::to_string(&result.content).unwrap(),
        ));
    }
    assert_eq!(observed[0], observed[1]);
}

#[tokio::test]
async fn bash_no_match_requires_an_enabled_setting_an_empty_result_and_a_single_search() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let runner = ExtensionRunner::new(environment);
    for (command, stdout, exit_code, setting, no_match) in [
        ("rg x .", "", 1, "ok", true),
        ("cat f | grep -c y", "", 1, "ok", false),
        ("cat f | grep -c y", "0\n", 1, "ok", false),
        ("rg x . && false", "matched\n", 1, "ok", false),
        ("rg x . && false", "", 1, "ok", false),
        ("grep x f; ls missing", "", 2, "ok", false),
        ("grep x f; ls missing", "", 1, "ok", false),
        ("false || git grep x\n", "", 1, "ok", false),
        ("egrep 'a|b; grep' f # trailing comment", "", 1, "ok", true),
        ("fgrep x f", "", 1, "ok", true),
        ("false 'a; grep x f'", "", 1, "ok", false),
        ("git status grep", "", 1, "ok", false),
        ("rg x .", "\n", 1, "ok", false),
        ("rg x .", "", 2, "ok", false),
        ("rg x .", "", 1, "other", false),
        ("rg x .", "", 1, "", false),
        ("rg x .", "", 0, "ok", false),
    ] {
        let settings = if setting.is_empty() {
            Map::from_iter([("toolMode".into(), json!("direct"))])
        } else {
            json!({"toolMode": "direct", "experimental": {"bash": {"noMatch": setting}}})
                .as_object()
                .unwrap()
                .clone()
        };
        runner
            .bind_core(CoreBindings {
                actions: ExtensionActions {
                    get_settings: Some(Arc::new(move || settings.clone())),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap();
        let options = BashToolOptions {
            operations: Some(Arc::new(move |_, _, options: ExecOptions| {
                let future: BoxFuture<'static, _> = Box::pin(async move {
                    if !stdout.is_empty() {
                        (options.on_data)(stdout.as_bytes());
                    }
                    Ok(ExecOutcome {
                        exit_code: Some(exit_code),
                    })
                });
                future
            })),
            ..Default::default()
        };
        let tool = create_bash_tool_definition(Some(&options));
        let result = (tool.execute)((
            ToolExecution {
                tool_call_id: "bash-call".to_owned(),
                args: json!({"command": command}),
                signal: None,
                on_update: Arc::new(|_| {}),
            },
            runner.create_tool_context("bash-call", None),
        ))
        .await
        .unwrap();
        let structured = result.structured_content.unwrap();
        assert_eq!(
            result.is_error,
            (exit_code != 0 && !no_match).then_some(true),
            "{command}"
        );
        assert_eq!(
            structured["exit_code"],
            if no_match { 0 } else { exit_code },
            "{command}"
        );
        assert_eq!(
            structured["output"],
            if no_match { "(no matches)" } else { stdout },
            "{command}"
        );
        assert_eq!(structured["truncated"], false);
        assert!(structured["wall_time_seconds"].is_number());
        let expected = match (no_match, exit_code, stdout) {
            (true, _, _) => "(no matches)".to_owned(),
            (false, 0, "") => "(no output)".to_owned(),
            (false, _, "") => format!("(no output)\n\nCommand exited with code {exit_code}"),
            (false, _, _) => format!("{stdout}\n\nCommand exited with code {exit_code}"),
        };
        let Some([InputContent::Text(text)]) = result.content.as_deref() else {
            panic!("expected Bash text for {command}");
        };
        assert_eq!(text.text, expected, "{command}");
    }
}

#[test]
fn bash_no_match_refuses_searches_with_line_continuations() {
    for command in [
        "grep -Eq $\\\n'a|can\\'t' f && false # don't continue",
        "grep -Eq a \\\nf",
        "grep -Eq a \\\r\nf",
    ] {
        assert!(!no_match::is_single_search(command, false), "{command:?}");
    }
    assert!(!no_match::is_single_search("grep a `\nf", true));
}

#[tokio::test]
async fn shell_tools_clean_model_output_in_every_mode() {
    use crate::core::tools::powershell::create_power_shell_tool_definition;

    let dir = tempfile::TempDir::new().unwrap();
    type Case = (
        &'static str,
        &'static [&'static [u8]],
        &'static str,
        Option<&'static str>,
    );
    const CASES: &[Case] = &[
        ("direct", &[b"ab\0cd"], "", Some("5B")),
        ("codemode", &[b"\xff\xfe", b"\xe2\x82"], "", Some("4B")),
        ("shell", &[b"123456789", b"\xff"], "", Some("10B")),
        ("direct", &[b"1234567890\xff"], "1234567890�", None),
        (
            "codemode",
            &[
                "한".as_bytes(),
                &[0xf0, 0x9f],
                &[0x98, 0x80],
                "�".as_bytes(),
            ],
            "한😀�",
            None,
        ),
        (
            "shell",
            &[b"\x1b[3", b"1mred\x1b[0m\x01\tcolumn\r\nnext\n"],
            "red\tcolumn\r\nnext\n",
            None,
        ),
    ];
    for &(mode, chunks, expected, size) in CASES {
        let temp = dir.path().to_string_lossy().into_owned();
        let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", move |key| {
            matches!(key, "TMPDIR" | "TEMP").then(|| temp.clone())
        }));
        runner
            .bind_core(CoreBindings {
                actions: ExtensionActions {
                    get_settings: Some(Arc::new(move || {
                        Map::from_iter([("toolMode".into(), json!(mode))])
                    })),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await
            .unwrap();
        let options = BashToolOptions {
            operations: Some(Arc::new(move |_, _, options: ExecOptions| {
                let future: BoxFuture<'static, _> = Box::pin(async move {
                    for chunk in chunks {
                        (options.on_data)(chunk);
                    }
                    Ok(ExecOutcome { exit_code: Some(0) })
                });
                future
            })),
            ..Default::default()
        };
        for tool in [
            create_bash_tool_definition(Some(&options)),
            create_power_shell_tool_definition(Some(&options)),
        ] {
            let result = (tool.execute)((
                ToolExecution {
                    tool_call_id: "shell-call".to_owned(),
                    args: json!({"command": "output"}),
                    signal: None,
                    on_update: Arc::new(|_| {}),
                },
                runner.create_tool_context("shell-call", None),
            ))
            .await
            .unwrap();
            let Some([InputContent::Text(text)]) = result.content.as_deref() else {
                panic!("expected shell text");
            };
            let structured = result.structured_content.unwrap();
            assert_eq!(structured["output"], text.text);
            if let Some(size) = size {
                let path = text
                    .text
                    .strip_prefix(&format!("[binary output suppressed: {size}. Full output: "))
                    .and_then(|text| text.strip_suffix(']'))
                    .unwrap_or_else(|| panic!("expected binary notice, got {:?}", text.text));
                assert_eq!(std::fs::read(path).unwrap(), chunks.concat());
            } else {
                assert_eq!(text.text, expected, "{mode}");
            }
        }
    }
}

fn numbered_lines(count: usize) -> String {
    (1..=count).map(|n| format!("line {n}\n")).collect()
}

fn shape_limits(total_lines: usize, total_bytes: usize) -> shape::ShapeLimits<'static> {
    shape::ShapeLimits {
        total_lines,
        total_bytes,
        max_bytes: 1000,
        max_lines: 2000,
        full_output: Ok("/tmp/full.log"),
        power_shell: false,
    }
}

async fn shaped(
    text: &str,
    shape: shape::OutputShape,
    limits: &shape::ShapeLimits<'_>,
    from_start: bool,
) -> Option<String> {
    let scanned = shape::scan_output(
        text.as_bytes(),
        shape,
        limits.max_bytes,
        limits.max_lines,
        from_start,
    )
    .await
    .unwrap();
    shape::shape_output(&scanned, shape, limits)
}

const HEAD_TAIL: shape::OutputShape = shape::OutputShape {
    kind: BashOutputShape::HeadTail,
    line_bytes: None,
    inline_bytes: None,
    head_percent: None,
};

#[tokio::test]
async fn head_tail_shape_keeps_both_ends_and_names_the_omitted_lines() {
    let text = numbered_lines(5000);
    let shaped = shaped(&text, HEAD_TAIL, &shape_limits(5000, text.len()), true)
        .await
        .unwrap();
    let lines: Vec<&str> = shaped.lines().collect();
    assert_eq!(lines.first(), Some(&"line 1"));
    assert_eq!(lines.last(), Some(&"line 5000"));
    let at = lines
        .iter()
        .position(|line| line.starts_with("[... lines "))
        .unwrap();
    let head_last: usize = lines[at - 1].trim_start_matches("line ").parse().unwrap();
    let tail_first: usize = lines[at + 1].trim_start_matches("line ").parse().unwrap();
    assert!(lines[at].starts_with(&format!(
        "[... lines {}-{} omitted ({} of 5000 lines",
        head_last + 1,
        tail_first - 1,
        tail_first - head_last - 1
    )));
    assert!(lines[at].contains(&format!("sed -n '{},", head_last + 1)));
    assert!(shaped.len() <= 1000 + lines[at].len() + 1);
}

#[tokio::test]
async fn middle_shape_leaves_output_within_byte_limit_unchanged() {
    let text = "long line\n\n";
    let shape =
        shape::OutputShape::from_bash_settings(&json!({"outputShape": "middle", "lineBytes": 1}));
    let mut limits = shape_limits(2, text.len());
    limits.max_bytes = text.len();
    limits.max_lines = 1;
    assert_eq!(shaped(text, shape, &limits, true).await, None);
}

#[tokio::test]
async fn middle_shape_keeps_exact_halves_and_ignores_line_cap() {
    let text = "ab\ncd012345\nwx\nyz";
    let mut limits = shape_limits(4, text.len());
    limits.max_bytes = 9;
    let expected = Some("ab\nc\n…[8 bytes truncated; full output: /tmp/full.log]…\nwx\nyz".into());
    for line_bytes in [0, 1] {
        let settings = json!({
            "toolMode": "shell",
            "experimental": {"bash": {"outputShape": "middle", "inlineBytes": 9, "lineBytes": line_bytes}}
        });
        let settings = effective_bash_settings(settings.as_object().unwrap());
        let shape = shape::OutputShape::from_bash_settings(&settings);
        assert!(shape.reshapes());
        assert_eq!(shape.inline_bytes, Some(limits.max_bytes));
        assert_eq!(shaped(text, shape, &limits, true).await, expected);
    }
}

#[tokio::test]
async fn middle_shape_cuts_on_utf8_boundaries_and_counts_omitted_bytes() {
    let text = "a🦀middle한z";
    let shape = shape::OutputShape::from_bash_settings(&json!({"outputShape": "middle"}));
    let mut limits = shape_limits(1, text.len());
    limits.max_bytes = 6;
    assert_eq!(
        shaped(text, shape, &limits, true).await.as_deref(),
        Some("a\n…[13 bytes truncated; full output: /tmp/full.log]…\nz")
    );
}

#[tokio::test]
async fn middle_shape_uses_retained_tail_when_full_output_could_not_be_saved() {
    let shape = shape::OutputShape::from_bash_settings(&json!({"outputShape": "middle"}));
    let mut limits = shape_limits(1, 20);
    limits.max_bytes = 6;
    limits.full_output = Err("disk full");
    assert_eq!(
        shaped("uvwxyz", shape, &limits, false).await.as_deref(),
        Some("\n…[17 bytes truncated; Could not save the full output: disk full]…\nxyz")
    );
}

#[tokio::test]
async fn retained_tail_is_numbered_from_the_end_without_a_head() {
    let text = "line 9998\nline 9999\nline 10000\n";
    let mut limits = shape_limits(10000, 120_000);
    limits.full_output = Err("disk full");
    assert_eq!(
        shaped(text, HEAD_TAIL, &limits, false).await.unwrap(),
        "[... lines 1-9997 omitted (9997 of 10000 lines). Could not save the full output: disk full]\nline 9998\nline 9999\nline 10000"
    );
}

#[tokio::test]
async fn line_cap_keeps_the_lines_after_a_huge_line_in_the_head() {
    let text = format!("match:1\n{}\n{}", "m".repeat(300_000), numbered_lines(3000));
    let shape = shape::OutputShape {
        kind: BashOutputShape::HeadTail,
        line_bytes: Some(100),
        inline_bytes: None,
        head_percent: None,
    };
    let mut limits = shape_limits(3002, text.len());
    limits.max_bytes = 4000;
    let shaped = shaped(&text, shape, &limits, true).await.unwrap();
    let lines: Vec<&str> = shaped.lines().collect();
    assert_eq!(lines[0], "match:1");
    assert_eq!(
        lines[1],
        format!("{} …[line 2 cut: 100B of 293.0KB]", "m".repeat(100))
    );
    assert_eq!(lines[2], "line 1");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("[... lines "))
            .count(),
        1
    );
    assert_eq!(
        lines.last(),
        Some(
            &"[1 long line cut. Full output: /tmp/full.log; one line: sed -n 'Np' /tmp/full.log | cut -c1-4000]"
        )
    );
}

#[tokio::test]
async fn shape_leaves_output_within_limits_unchanged() {
    let text = format!("{}{}\n", numbered_lines(10), "y".repeat(900));
    let shape = shape::OutputShape {
        kind: BashOutputShape::HeadTail,
        line_bytes: Some(100),
        inline_bytes: None,
        head_percent: None,
    };
    assert_eq!(
        shaped(&text, shape, &shape_limits(11, text.len()), true).await,
        None
    );
}

#[test]
fn output_shape_reads_experimental_bash_settings() {
    assert_eq!(
        shape::OutputShape::from_bash_settings(
            &json!({"outputShape": "headTail", "lineBytes": 1024, "inlineBytes": 16384})
        ),
        shape::OutputShape {
            kind: BashOutputShape::HeadTail,
            line_bytes: Some(1024),
            inline_bytes: Some(16384),
            head_percent: None,
        }
    );
    assert_eq!(
        shape::OutputShape::from_bash_settings(&json!({"outputShape": "tail", "lineBytes": 0})),
        shape::OutputShape::default()
    );
    assert!(!shape::OutputShape::default().reshapes());
}

#[test]
fn shell_mode_output_shape_override_keeps_the_other_limits() {
    for (settings, kind) in [
        (json!({"toolMode": "shell"}), BashOutputShape::HeadTail),
        (
            json!({"toolMode": "shell", "experimental": {"bash": {"outputShape": "tail"}}}),
            BashOutputShape::Tail,
        ),
    ] {
        let settings = effective_bash_settings(settings.as_object().unwrap());
        assert_eq!(
            shape::OutputShape::from_bash_settings(&settings),
            shape::OutputShape {
                kind,
                line_bytes: Some(1024),
                inline_bytes: Some(16384),
                head_percent: None,
            }
        );
    }
}

#[tokio::test]
async fn bash_tool_applies_the_experimental_output_shape() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let runner = ExtensionRunner::new(environment.clone());
    let settings = json!({"experimental": {"bash": {"outputShape": "headTail", "lineBytes": 1024, "inlineBytes": 16384}}})
        .as_object()
        .unwrap()
        .clone();
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                get_settings: Some(Arc::new(move || settings.clone())),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let stdout = format!("{}{}\n", numbered_lines(5000), "x".repeat(3000));
    let emitted = stdout.clone();
    let options = BashToolOptions {
        operations: Some(Arc::new(move |_, _, options: ExecOptions| {
            let emitted = emitted.clone();
            let future: BoxFuture<'static, _> = Box::pin(async move {
                (options.on_data)(emitted.as_bytes());
                Ok(ExecOutcome { exit_code: Some(0) })
            });
            future
        })),
        ..Default::default()
    };
    let tool = create_bash_tool_definition(Some(&options));
    let result = (tool.execute)((
        ToolExecution {
            tool_call_id: "bash-call".to_owned(),
            args: json!({"command": "big"}),
            signal: None,
            on_update: Arc::new(|_| {}),
        },
        runner.create_tool_context("bash-call", None),
    ))
    .await
    .unwrap();
    let Some([InputContent::Text(text)]) = result.content.as_deref() else {
        panic!("expected Bash text");
    };
    let text = &text.text;
    assert!(text.starts_with("line 1\nline 2\n"), "{text}");
    assert!(text.contains(&format!(
        "{} …[line 5001 cut: 1.0KB of 2.9KB]",
        "x".repeat(1024)
    )));
    let notice = text
        .lines()
        .find(|line| line.starts_with("[... lines "))
        .expect("omission notice");
    assert!(notice.contains("of 5001 lines"), "{notice}");
    let path = notice
        .split("Full output: ")
        .nth(1)
        .and_then(|rest| rest.split(". Read part").next())
        .unwrap();
    let path = path
        .strip_prefix('\'')
        .and_then(|path| path.strip_suffix('\''))
        .unwrap_or(path);
    assert_eq!(std::fs::read_to_string(path).unwrap(), stdout);
    std::fs::remove_file(path).unwrap();
    assert!(text.len() < 16384 + 1024, "{}", text.len());
}

#[test]
fn command_shell_tools_are_bash_and_powershell() {
    let shells: Vec<ToolName> = crate::core::tools::ALL_TOOL_NAMES
        .into_iter()
        .filter(|tool| is_command_shell_tool(tool.as_str()))
        .collect();
    assert_eq!(shells, [ToolName::Bash, ToolName::Powershell]);
}

#[test]
fn shell_mode_powershell_description_uses_powershell_notes() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let shell_mode = json!({"toolMode": "shell"});
    let settings = effective_bash_settings(shell_mode.as_object().unwrap());
    let notes = bash_description_notes(&settings, &environment, None, ToolName::Powershell);
    assert!(notes.contains(&"For multi-line programs or text containing quotes, use a single-quoted here-string (@'...'@ on its own lines) piped to the program instead of -c/-e strings.".to_owned()));
    let bash_notes = bash_description_notes(&settings, &environment, None, ToolName::Bash);
    let commands = bash_notes[bash_notes.len() - 2]
        .strip_suffix(" `mcp call SERVER TOOL '<JSON arguments>'` calls it.")
        .unwrap();
    assert!(notes.contains(&format!(
        "{commands} `'<JSON arguments>' | mcp call SERVER TOOL` calls it with the JSON on stdin."
    )));
    assert_eq!(notes.last().map(String::as_str), Some(BASH_IMAGE_HINT));
    let custom = json!({"commands": true, "commandsNote": "Custom shell commands"});
    assert_eq!(
        bash_description_notes(&custom, &environment, None, ToolName::Powershell),
        [notes[0].as_str(), "Custom shell commands"]
    );
    let tool = crate::core::tools::create_power_shell_tool_definition(Some(&BashToolOptions {
        description_notes: notes.clone(),
        truncation_description: bash_truncation_description(&settings),
        ..Default::default()
    }));
    assert_eq!(
        tool.declaration.description,
        format!(
            "Execute a PowerShell command in the current working directory. Returns stdout and stderr. Long output keeps its first and last lines within 16.0KB, with the omitted line range and the path of the saved full output. Optionally provide a timeout in seconds.\n{}",
            notes.join("\n")
        )
    );
}

#[tokio::test]
async fn head_percent_moves_the_split_between_kept_head_and_tail() {
    let text = numbered_lines(5000);
    let limits = shape_limits(5000, text.len());
    let mut head_lines = Vec::new();
    for percent in [None, Some(25)] {
        let shape = shape::OutputShape {
            head_percent: percent,
            ..HEAD_TAIL
        };
        let shaped = shaped(&text, shape, &limits, true).await.unwrap();
        head_lines.push(
            shaped
                .lines()
                .position(|line| line.starts_with("[... lines "))
                .unwrap(),
        );
    }
    assert!(head_lines[1] > 0);
    assert!(head_lines[1] * 5 < head_lines[0] * 3, "{head_lines:?}");
}

#[tokio::test]
async fn shape_notices_quote_a_windows_full_output_path_for_each_shell() {
    let text = format!("{}\n{}", "x".repeat(3000), numbered_lines(5000));
    let shape = shape::OutputShape {
        kind: BashOutputShape::HeadTail,
        line_bytes: Some(100),
        inline_bytes: None,
        head_percent: None,
    };
    for (power_shell, read_part, one_line) in [
        (
            false,
            "p' 'C:\\Users\\Test User\\full.log'; search: rg -n PATTERN 'C:\\Users\\Test User\\full.log']",
            "sed -n 'Np' 'C:\\Users\\Test User\\full.log' | cut -c1-4000]",
        ),
        (
            true,
            "Get-Content 'C:\\Users\\Test User\\full.log' | Select-Object -Skip ",
            "-join (Get-Content 'C:\\Users\\Test User\\full.log' -TotalCount N)[-1][0..3999]]",
        ),
    ] {
        let mut limits = shape_limits(5001, text.len());
        limits.full_output = Ok(r"C:\Users\Test User\full.log");
        limits.power_shell = power_shell;
        let shaped = shaped(&text, shape, &limits, true).await.unwrap();
        let omitted = shaped
            .lines()
            .find(|line| line.starts_with("[... lines "))
            .unwrap();
        assert!(omitted.contains(read_part), "{omitted}");
        assert!(shaped.ends_with(one_line), "{shaped}");
    }
}

#[tokio::test]
async fn power_shell_omitted_range_notice_suggests_power_shell_commands() {
    let text = numbered_lines(5000);
    let mut limits = shape_limits(5000, text.len());
    limits.power_shell = true;
    let shaped = shaped(&text, HEAD_TAIL, &limits, true).await.unwrap();
    let notice = shaped
        .lines()
        .find(|line| line.starts_with("[... lines "))
        .unwrap();
    let first: usize = notice["[... lines ".len()..]
        .split('-')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(notice.ends_with(&format!(
        "Full output: /tmp/full.log. Read part: Get-Content /tmp/full.log | Select-Object -Skip {} -First 200; search: Select-String -Path /tmp/full.log -Pattern PATTERN]",
        first - 1
    )));
}
