use std::sync::Arc;

use futures::{FutureExt, future::BoxFuture};
use pixy_agent::types::{AgentToolCallOutcome, AgentToolResult, ToolExecution};
use pixy_ai::types::{InputContent, ToolCall};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::core::{
    agent_session::tool_loadout::CodemodeLoadout,
    extensions::{
        CallableTool, CoreBindings, ExtensionActions, ExtensionContextActions, ExtensionRunner,
        RegisteredTool, ToolDefinition, ToolLoadout,
    },
    session_environment::SessionEnvironment,
    settings_manager::effective_bash_settings,
    tools::{
        BashToolOptions, ToolsOptions,
        bash::{ExecOutcome, bash_description_notes},
        create_coding_tool_definitions,
    },
};
use crate::extensions::mcp::{config::McpExposure, tools::mcp_test_tool_definition};

use super::{create_codemode_extension, renderer::script_output};

async fn setup(settings: Value) -> (ExtensionRunner, RegisteredTool, ToolLoadout) {
    setup_with_bash(settings, None).await
}

async fn setup_with_bash(
    settings: Value,
    bash: Option<BashToolOptions>,
) -> (ExtensionRunner, RegisteredTool, ToolLoadout) {
    setup_with_tools(settings, bash, None).await
}

async fn setup_with_tools(
    settings: Value,
    bash: Option<BashToolOptions>,
    extra_tool: Option<ToolDefinition>,
) -> (ExtensionRunner, RegisteredTool, ToolLoadout) {
    let runner = ExtensionRunner::new(test_environment());
    let use_bash_definition = bash.is_some();
    for tool in create_coding_tool_definitions(&ToolsOptions {
        bash,
        ..Default::default()
    })
    .into_iter()
    .chain(extra_tool)
    {
        runner
            .register_extension(format!("builtin:{}", tool.name()), |api| {
                api.register_tool(tool)
            })
            .unwrap();
    }
    runner
        .register_extension(
            "builtin:codemode",
            create_codemode_extension(Default::default()),
        )
        .unwrap();
    let registered = runner.get_all_registered_tools();
    let codemode = registered
        .iter()
        .find(|tool| tool.definition.name() == "codemode")
        .unwrap()
        .clone();
    let tools: Vec<_> = registered
        .iter()
        .map(|tool| tool.definition.clone())
        .collect();
    let callable = registered
        .iter()
        .filter(|tool| tool.definition.name() != "codemode")
        .map(|tool| CallableTool {
            tool: Arc::new(runner.wrap_registered_tool(tool)),
            mcp_identity: tool.definition.mcp_identity().cloned(),
        })
        .collect::<Vec<_>>();
    let settings = settings.as_object().unwrap().clone();
    let bash = use_bash_definition.then(|| {
        callable
            .iter()
            .find(|entry| entry.tool.declaration().name == "bash")
            .unwrap()
            .tool
            .clone()
    });
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                get_settings: Some(Arc::new({
                    let settings = settings.clone();
                    move || settings.clone()
                })),
                get_all_tools: Some(Arc::new(move || registered.clone())),
                ..Default::default()
            },
            context: ExtensionContextActions {
                get_codemode_tools: Some(Arc::new(move || callable.clone())),
                execute_tool: Some(Arc::new(move |request| {
                    let bash = bash.clone();
                    async move {
                        let result = match request.name.as_str() {
                            "bash" if let Some(bash) = bash => (bash.execute)(ToolExecution {
                                tool_call_id: "nested-call".to_owned(),
                                args: request.args.clone(),
                                signal: request.options.signal,
                                on_update: request
                                    .options
                                    .on_update
                                    .unwrap_or_else(|| Arc::new(|_| {})),
                            })
                            .await
                            .unwrap(),
                            "bash" => {
                                let exit_code = if request.args["command"] == "fail" {
                                    2
                                } else {
                                    0
                                };
                                let text = if exit_code == 0 {
                                    "bash output"
                                } else {
                                    "bash output\n\nCommand exited with code 2"
                                };
                                AgentToolResult {
                                    content: Some(vec![InputContent::Text(text.into())]),
                                    structured_content: Some(
                                        json!({"output": "bash output", "exit_code": exit_code}),
                                    ),
                                    is_error: (exit_code != 0).then_some(true),
                                    ..Default::default()
                                }
                            }
                            "edit" => AgentToolResult {
                                content: Some(vec![InputContent::Text(
                                    "edit rejected\nmore details".into(),
                                )]),
                                is_error: Some(true),
                                ..Default::default()
                            },
                            "mcp__test__echo" | "registered_echo" => AgentToolResult {
                                content: Some(vec![InputContent::Text("model text".into())]),
                                structured_content: request.args.get("result").cloned(),
                                ..Default::default()
                            },
                            _ => AgentToolResult::default(),
                        };
                        AgentToolCallOutcome {
                            tool_call: ToolCall {
                                id: "nested-call".to_owned(),
                                name: request.name,
                                arguments: request.args,
                                thought_signature: None,
                                namespace: None,
                                arguments_error: None,
                            },
                            is_error: result.is_error.unwrap_or_default(),
                            result,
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
    let mut loadout = ToolLoadout {
        callable: tools,
        ..Default::default()
    };
    loadout.codemode = CodemodeLoadout::for_description_test(&settings, &loadout);
    (runner, codemode, loadout)
}

fn test_environment() -> SessionEnvironment {
    SessionEnvironment::new("/work", "/home", |_| None)
}

async fn describe(settings: Value) -> String {
    let (_runner, codemode, loadout) = setup(settings).await;
    codemode
        .definition
        .options
        .describe_loadout
        .as_ref()
        .unwrap()(&loadout)
}

async fn run(settings: Value, code: &str) -> AgentToolResult {
    let (runner, codemode, _) = setup(settings).await;
    execute(&runner, &codemode, code).await
}

async fn execute(
    runner: &ExtensionRunner,
    codemode: &RegisteredTool,
    code: &str,
) -> AgentToolResult {
    let tool = runner.wrap_registered_tool(codemode);
    (tool.execute)(ToolExecution {
        tool_call_id: "codemode-call".to_owned(),
        args: json!({ "code": code }),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn bash_no_matches_keep_the_nested_result_shape_without_surfacing_a_failure() {
    for persistent in [false, true] {
        for enabled in [false, true] {
            let mut settings = json!({"toolMode": "codemode", "experimental": {"codemode": {
                "failures": "surface", "result": "lean", "persistent": persistent,
            }}});
            if enabled {
                settings["experimental"]["bash"] = json!({"noMatch": "ok"});
            }
            let bash = BashToolOptions {
                operations: Some(Arc::new(|_, _, _| {
                    let future: BoxFuture<'static, _> =
                        Box::pin(async { Ok(ExecOutcome { exit_code: Some(1) }) });
                    future
                })),
                ..Default::default()
            };
            let (runner, codemode, _) = setup_with_bash(settings, Some(bash)).await;
            let result = execute(
                &runner,
                &codemode,
                "const result = await tools.bash({command: 'rg x .'}); text(JSON.stringify(result));",
            )
            .await;
            let expected_failure = "[tools.bash #1 exited 1]";
            let output = script_output(&result);
            assert_eq!(result.is_error, (!enabled).then_some(true), "{output}");
            assert_eq!(output.contains(expected_failure), !enabled, "{output}");
            let output = if enabled {
                output.as_str()
            } else {
                output.strip_prefix("[tools.bash #1 exited 1]\n").unwrap()
            };
            let structured: Value = serde_json::from_str(output).unwrap();
            assert_eq!(structured["exit_code"], if enabled { 0 } else { 1 });
            assert_eq!(
                structured["output"],
                if enabled { "(no matches)" } else { "" }
            );
            assert_eq!(structured["truncated"], false);
            assert!(structured["wall_time_seconds"].is_number());
        }
    }
}

#[tokio::test]
async fn bash_platform_is_unconditional_and_heredoc_is_optional_in_codemode_descriptions() {
    let platform = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        "android" => "Android",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        arch => arch,
    };
    let platform = format!("Runs on {platform} ({arch})");
    let heredoc = "For multi-line programs or text containing quotes, use a quoted heredoc (python3 - <<'PY' ... PY) instead of -c/-e strings.";
    for (description, persistent) in [
        ("full", false),
        ("slim", false),
        ("minimal", false),
        ("minimal", true),
    ] {
        let defaults = json!({"toolMode": "codemode", "experimental": {"codemode": {
            "description": description, "persistent": persistent,
        }}});
        for (platform_note, heredoc_hint) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let mut settings = defaults.clone();
            settings["experimental"]["bash"] =
                json!({"platformNote": platform_note, "heredocHint": heredoc_hint});
            let bash = BashToolOptions {
                description_notes: bash_description_notes(
                    &effective_bash_settings(settings.as_object().unwrap()),
                    &test_environment(),
                    None,
                    crate::core::tools::ToolName::Bash,
                ),
                ..Default::default()
            };
            let (_runner, codemode, loadout) = setup_with_bash(settings, Some(bash)).await;
            let direct = &loadout
                .callable
                .iter()
                .find(|tool| tool.name() == "bash")
                .unwrap()
                .declaration
                .description;
            let nested = codemode
                .definition
                .options
                .describe_loadout
                .as_ref()
                .unwrap()(&loadout);
            for description in [direct, &nested] {
                assert_eq!(
                    description
                        .lines()
                        .filter(|line| line.starts_with(&platform))
                        .count(),
                    1,
                    "{description}"
                );
                assert_eq!(
                    description.lines().filter(|line| *line == heredoc).count(),
                    usize::from(heredoc_hint),
                    "{description}"
                );
            }
        }
    }
}

fn text_blocks(result: &AgentToolResult) -> Vec<&str> {
    result
        .content
        .as_deref()
        .unwrap()
        .iter()
        .map(|block| {
            let InputContent::Text(text) = block else {
                panic!("expected text")
            };
            text.text.as_str()
        })
        .collect()
}

#[tokio::test]
async fn minimal_description_lists_nested_tools_and_keeps_full_discovery() {
    let settings = json!({"experimental": {"codemode": {"description": "minimal"}}});
    let (runner, codemode, mut loadout) = setup(settings.clone()).await;
    let describe_loadout = codemode
        .definition
        .options
        .describe_loadout
        .as_ref()
        .unwrap();
    let cogwm = describe_loadout(&loadout);
    eprintln!("COGWM minimal description: {} bytes", cogwm.len());
    assert!(cogwm.len() < 1_200, "{cogwm}");
    let lines: Vec<_> = cogwm.lines().collect();
    for (name, summary) in [
        ("bash", "command"),
        ("edit", "edits"),
        ("find", "pattern"),
        ("grep", "pattern"),
        ("read", "path"),
        ("webfetch", "url"),
        ("write", "content"),
    ] {
        let tool_lines: Vec<_> = lines
            .iter()
            .filter(|line| line.starts_with(&format!("tools.{name}({{")))
            .collect();
        assert_eq!(tool_lines.len(), 1, "{cogwm}");
        let (args, description) = tool_lines[0].split_once("}) -> ").unwrap();
        let (_, description) = description.split_once(" - ").unwrap();
        assert!(args.contains(summary));
        assert!(description.ends_with('.'));
    }
    for required in [
        "await tools.<name>({...})",
        "text(",
        "return",
        "describeTool(name)",
        "N|",
    ] {
        assert!(cogwm.contains(required), "{required}: {cogwm}");
    }
    assert!(cogwm.contains("tools.write({content, path}) -> string - Write content to a file."));
    assert!(cogwm.contains("tools.bash({command, timeout?}) -> {exit_code, output, truncated, wall_time_seconds, ...} - "));
    assert!(cogwm.contains(
        "tools.read({limit?, offset?, path}) -> string | {data, mimeType, note, type} - "
    ));
    assert!(!cogwm.contains("Creates the file"));
    assert!(!cogwm.contains("declare const tools"));
    assert!(!cogwm.contains("```"));

    loadout.callable.retain(|tool| tool.name() == "bash");
    loadout.codemode =
        CodemodeLoadout::for_description_test(settings.as_object().unwrap(), &loadout);
    let cob = describe_loadout(&loadout);
    eprintln!("COB minimal description: {} bytes", cob.len());
    assert!(!cob.contains("N|"));
    assert_eq!(
        cob.lines().filter(|line| line.contains("}) -> ")).count(),
        1
    );

    drop(runner);
    let declaration = run(settings, "return await describeTool('bash')").await;
    let baseline = run(json!({}), "return await describeTool('bash')").await;
    let declaration = script_output(&declaration);
    assert_eq!(declaration, script_output(&baseline));
    assert!(declaration.contains("declare const tools:"));
    assert!(declaration.contains("exit_code: number"));
    assert!(declaration.contains("Optionally provide a timeout in seconds."));
}

#[tokio::test]
async fn surfaces_nested_failures_even_when_the_script_handles_them() {
    let result = run(
        json!({"experimental": {"codemode": {"failures": "surface"}}}),
        "text((await tools.bash({command: 'fail'})).output); try { await tools.edit({}) } catch {}",
    )
    .await;
    let failures = "[tools.bash #1 exited 2]\n[tools.edit #2 failed: edit rejected]";
    assert_eq!(result.is_error, Some(true));
    assert_eq!(text_blocks(&result)[0], failures);
    assert_eq!(script_output(&result), format!("{failures}\nbash output"));

    let parallel = run(
        json!({"experimental": {"codemode": {"failures": "surface", "result": "lean"}}}),
        "await Promise.allSettled([tools.read({}), tools.edit({}), tools.bash({command: 'fail'})])",
    )
    .await;
    assert_eq!(parallel.is_error, Some(true));
    assert_eq!(
        text_blocks(&parallel),
        ["[tools.edit #2 failed: edit rejected]\n[tools.bash #3 exited 2]"]
    );
}

#[tokio::test]
async fn auto_output_uses_direct_call_text_for_results_and_single_silent_calls() {
    for (code, persistent, expected) in [
        (
            "return await tools.bash({command: 'fail'})",
            false,
            "bash output\n\nCommand exited with code 2",
        ),
        ("await tools.bash({command: 'ok'});", false, "bash output"),
        (
            "await tools.bash({command: 'fail'})",
            true,
            "bash output\n\nCommand exited with code 2",
        ),
        (
            "const r = await tools.bash({command: 'fail'}); text(r.output)",
            false,
            "bash output",
        ),
        (
            "const r = await tools.bash({command: 'fail'}); return {...r}",
            false,
            r#"{"output":"bash output","exit_code":2}"#,
        ),
        (
            "await tools.bash({command: 'ok'}); await tools.bash({command: 'ok'});",
            false,
            "",
        ),
    ] {
        let result = run(
            json!({"experimental": {"codemode": {"autoOutput": true, "persistent": persistent}}}),
            code,
        )
        .await;
        assert_eq!(script_output(&result), expected, "{code}");
    }
}

#[tokio::test]
async fn codemode_auto_output_selects_mcp_payloads_on_return_and_text() {
    let mcp = codemode_mcp_identity_test_tool("mcp__test__echo", "test/echo");
    let results = [
        (
            r#"{"content":[],"structuredContent":{"n":1}}"#,
            r#"{"n":1}"#,
        ),
        (r#"{"content":[],"structuredContent":null}"#, "null"),
        (
            r#"{"content":[],"structuredContent":"value"}"#,
            r#""value""#,
        ),
        (
            r#"{"content":[{"type":"text","text":"  plain text"}]}"#,
            "  plain text",
        ),
        (
            r#"{"content":[{"type":"text","text":"annotated","annotations":{}}]}"#,
            r#"[{"type":"text","text":"annotated","annotations":{}}]"#,
        ),
        (
            r#"{"content":[{"type":"text","text":"one"},{"type":"text","text":"two"}]}"#,
            r#"[{"type":"text","text":"one"},{"type":"text","text":"two"}]"#,
        ),
    ];
    for enabled in [false, true] {
        let (runner, codemode, _) = setup_with_tools(
            json!({"experimental":{"codemode":{"autoOutput":enabled}}}),
            None,
            Some(mcp.clone()),
        )
        .await;
        for (result, selected) in results {
            let expected = if enabled { selected } else { result };
            for show in ["return r", "text(r)"] {
                let code =
                    format!("const r = await tools.mcp__test__echo({{result:{result}}}); {show}");
                let output = execute(&runner, &codemode, &code).await;
                let content = output.content.unwrap();
                let Some(InputContent::Text(body)) = content.last() else {
                    panic!("Missing text output for {code}");
                };
                assert_eq!(body.text, expected, "{code}");
            }
        }
    }
}

fn codemode_identity_test_tool(name: &str, label: &str) -> ToolDefinition {
    let mut tool = ToolDefinition::new(
        pixy_ai::types::Tool {
            name: name.to_owned(),
            description: "Echo a result.".to_owned(),
            parameters: json!({"type":"object","properties":{"result":{"type":"object"}}}),
            constrained_sampling: None,
        },
        label,
        Arc::new(|_| Box::pin(async { unreachable!() })),
    );
    tool.options.output_schema = Some(json!({"type":"object"}));
    tool
}

fn codemode_mcp_identity_test_tool(name: &str, label: &str) -> ToolDefinition {
    let stub = codemode_identity_test_tool(name, label);
    let mut tool = mcp_test_tool_definition(
        "test",
        "echo",
        McpExposure::Direct,
        (*stub.declaration).clone(),
    );
    tool.label = label.to_owned();
    tool.options.output_schema = stub.options.output_schema;
    tool
}

#[tokio::test]
async fn codemode_auto_output_uses_registered_mcp_identity_for_both_labels() {
    for label in ["test/echo", "Echo result"] {
        let tool = codemode_mcp_identity_test_tool("registered_echo", label);
        let (runner, codemode, _) = setup_with_tools(
            json!({"experimental":{"codemode":{"autoOutput":true}}}),
            None,
            Some(tool),
        )
        .await;
        let result = execute(&runner, &codemode, "return await tools.registered_echo({result: {content: [], structuredContent: {n: 1}}})").await;
        assert_eq!(script_output(&result), r#"{"n":1}"#, "{label}");
    }
}

#[tokio::test]
async fn codemode_auto_output_does_not_classify_prefixed_extension_tools_as_mcp() {
    let tool = codemode_identity_test_tool("mcp__test__echo", "test/echo");
    let (runner, codemode, _) = setup_with_tools(
        json!({"experimental":{"codemode":{"autoOutput":true}}}),
        None,
        Some(tool),
    )
    .await;
    let result = execute(
        &runner,
        &codemode,
        "return await tools.mcp__test__echo({result: {content: [], structuredContent: {n: 1}}})",
    )
    .await;
    assert_eq!(script_output(&result), "model text");
}

#[tokio::test]
async fn batch_hint_adds_one_sentence_when_enabled() {
    let hint = "Put independent steps in one script and return only what the next decision needs.";
    for settings in [
        json!({}),
        json!({"description": "slim"}),
        json!({"description": "minimal"}),
    ] {
        let baseline = describe(json!({"experimental": {"codemode": settings}})).await;
        let mut settings = settings;
        settings["batchHint"] = Value::Bool(true);
        let enabled = describe(json!({"experimental": {"codemode": settings}})).await;
        assert!(!baseline.contains(hint));
        assert_eq!(enabled.matches(hint).count(), 1);
        if settings["description"] == "minimal" {
            assert!(enabled.len() < 1_200, "{} bytes", enabled.len());
        }
    }
}

#[tokio::test]
async fn nested_failure_and_auto_output_are_opt_in() {
    let silent = run(json!({}), "await tools.bash({command: 'fail'})").await;
    assert_eq!(silent.is_error, None);
    assert_eq!(script_output(&silent), "");
    let returned = run(json!({}), "return await tools.bash({command: 'fail'})").await;
    assert_eq!(returned.is_error, None);
    assert_eq!(
        script_output(&returned),
        r#"{"output":"bash output","exit_code":2}"#
    );
}

#[tokio::test]
async fn default_description_matches_cogwm_baseline() {
    let baseline = describe(json!({})).await;
    assert_eq!(
        hex::encode(Sha256::digest(&baseline)),
        "ee4d27c1808367f78c76f2eebea5e72f5d26eb3d7045e2f46a3a1a256f0952d0"
    );
    assert_eq!(
        describe(json!({"experimental": {"codemode": {"description": "full", "result": "lean"}}}))
            .await,
        baseline
    );
}

#[tokio::test]
async fn slim_description_keeps_all_cogwm_declarations() {
    let description =
        describe(json!({"experimental": {"codemode": {"description": "slim"}}})).await;
    let (intro, declarations) = description.split_once("\n\nNested tools:\n\n").unwrap();
    eprintln!(
        "COGWM slim description: {} bytes, intro: {} bytes",
        description.len(),
        intro.len()
    );
    assert!(intro.len() <= 600, "{} bytes", intro.len());
    assert!(description.len() <= 2_200, "{} bytes", description.len());
    for rule in [
        "raw JavaScript",
        "await tools.<name>(args)",
        "text(",
        "return",
        "N|",
    ] {
        assert!(intro.contains(rule), "{rule}");
    }
    for signature in [
        "read(args: { limit?: number; offset?: number; path: string; }): Promise<string | { data: string; mimeType: string; note: string; type: \"image\"; }>;",
        "bash(args: { command: string; timeout?: number; }): Promise<{ exit_code: number; full_output_error?: string; full_output_path?: string; output: string; truncated: boolean; wall_time_seconds: number; }>;",
        "edit(args: { edits: Array<{ newText: string; oldText: string; }>; path: string; }): Promise<string>;",
        "write(args: { content: string; path: string; }): Promise<string>;",
        "grep(args: { context?: number; glob?: string; ignoreCase?: boolean; limit?: number; literal?: boolean; path?: string; pattern: string; }): Promise<string>;",
        "find(args: { limit?: number; path?: string; pattern: string; }): Promise<string>;",
        "webfetch(args: { offset?: number; url: string; }): Promise<string>;",
    ] {
        assert!(
            declarations.contains(signature),
            "{signature}\n{declarations}"
        );
    }
    assert_eq!(declarations.matches("declare const tools:").count(), 7);
    assert!(declarations.contains("Write content to a file.\n"));
    assert!(!declarations.contains("Creates the file"));
    assert!(!declarations.contains("//"));
}

#[tokio::test]
async fn default_result_preserves_header_and_body() {
    for settings in [
        json!({}),
        json!({"experimental": {"codemode": {"description": "slim", "result": "other"}}}),
    ] {
        let result = run(settings, "return 'hello'").await;
        let blocks = text_blocks(&result);
        let time = blocks[0]
            .strip_prefix("Script completed\nWall time ")
            .unwrap()
            .strip_suffix(" seconds\nOutput:\n")
            .unwrap();
        assert!(time.parse::<f64>().is_ok());
        assert_eq!(&blocks[1..], ["hello"]);
        assert_eq!(script_output(&result), "hello");
    }
    let result = run(json!({}), "throw 'boom'").await;
    let blocks = text_blocks(&result);
    let time = blocks[0]
        .strip_prefix("Script failed\nWall time ")
        .unwrap()
        .strip_suffix(" seconds\nOutput:\n")
        .unwrap();
    assert!(time.parse::<f64>().is_ok());
    assert_eq!(
        &blocks[1..],
        ["Script error:\nError: boom\n\nNo tool calls were made."]
    );
}

#[tokio::test]
async fn lean_result_preserves_raw_success_and_renders_it() {
    let settings = json!({"experimental": {"codemode": {"result": "lean"}}});
    let hello = run(settings.clone(), "return 'hello'").await;
    assert_eq!(text_blocks(&hello), ["hello"]);
    assert_eq!(script_output(&hello), "hello");
    let header = "Script completed\nWall time 0.1 seconds\nOutput:\n";
    let code = format!("return {}", json!(header));
    let raw = run(settings, &code).await;
    assert_eq!(text_blocks(&raw), [header]);
    assert_eq!(script_output(&raw), header.trim_end());
}

#[tokio::test]
async fn lean_failure_reports_the_error_and_completed_tool_calls() {
    let result = run(
        json!({"experimental": {"codemode": {"result": "lean"}}}),
        "await tools.read({path: 'a'}); text('partial output'); throw new Error('boom')",
    )
    .await;
    let output = script_output(&result);
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        text_blocks(&result)[0].lines().next(),
        Some("Script failed: Error: boom")
    );
    assert!(output.starts_with("Script failed: Error: boom\n"));
    assert!(output.contains("Tool calls made before the failure (they are not undone): read (ok)"));
    assert!(output.ends_with("partial output"));
}

#[tokio::test]
async fn bash_output_cap_limits_script_output_bytes_like_direct_bash() {
    let code = "text('가'.repeat(30000))";
    let default = script_output(&run(json!({}), code).await);
    assert!(!default.contains("Warning: truncated output"));
    assert_eq!(default.matches('가').count(), 30_000);
    let capped = script_output(
        &run(
            json!({"experimental": {"codemode": {"outputCap": "bash"}}}),
            code,
        )
        .await,
    );
    assert!(capped.contains("Warning: truncated output"), "{capped}");
    let kept = capped.matches('가').count() * '가'.len_utf8();
    assert!(kept <= 50 * 1024, "{kept}");
    assert!(kept > 49 * 1024, "{kept}");
}
