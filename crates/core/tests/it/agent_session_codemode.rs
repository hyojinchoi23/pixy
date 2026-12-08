use std::{path::PathBuf, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::{AgentMessage, AgentToolResult, BeforeToolCallResult, ToolExecution};
use pixy_ai::{
    providers::faux::{
        FauxAssistantMessageOptions, FauxResponseStep, faux_assistant_message, faux_tool_call,
    },
    types::{
        ImageContent, InputContent, Message, StopReason, TextContent, Tool, ToolResultMessage,
        Usage, UsageCost,
    },
    utils::transcript::get_current_tools,
};
use pixy_core::{
    cli::args::parse_args,
    core::{
        agent_session::{AgentSessionEvent, ExtensionBindings, PromptOptions, ReloadOptions},
        extensions::{
            ExtensionRunner, ToolCallEvent, ToolDefinition, ToolExposure, ToolLoadoutChanges,
            ToolResultEvent, ToolResultEventResult,
        },
        sdk::{NoTools, ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::SettingsManager,
    },
    extensions::{
        built_in_extensions_with,
        codemode::{
            create_codemode_extension,
            execute::{CodemodeWorkerLimiter, read_codemode_store},
            tool::{
                CODEMODE_STORE_ENTRY_TYPE, CodemodeToolOptions, DIRECT_TOOL_CALL_NOTICE,
                create_codemode_tool_definition,
            },
        },
    },
};
use regex::Regex;
use serde_json::{Value, json};

use crate::{
    agent_session_compaction::settings,
    session_support::{Factory, Harness, HarnessOptions, create_harness, factory},
};

const TINY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn declaration(name: &str, description: &str, parameters: Value) -> Tool {
    Tool {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
        constrained_sampling: None,
    }
}

fn text(text: &str) -> InputContent {
    InputContent::Text(TextContent {
        text: text.to_owned(),
        text_signature: None,
    })
}

fn tool(
    name: &str,
    description: &str,
    parameters: Value,
    output_schema: Option<Value>,
    run: impl Fn(Value) -> AgentToolResult + Send + Sync + 'static,
) -> ToolDefinition {
    let mut definition = ToolDefinition::new(
        declaration(name, description, parameters),
        name,
        Arc::new(move |(execution, _ctx)| {
            let result = run(execution.args);
            async move { Ok(result) }.boxed()
        }),
    );
    definition.options.output_schema = output_schema;
    definition
}

fn plain_result(content: Vec<InputContent>) -> AgentToolResult {
    AgentToolResult {
        content: Some(content),
        details: Some(json!({})),
        ..Default::default()
    }
}

fn echo_tool() -> ToolDefinition {
    tool(
        "echo",
        "Echo text back.\n\nSecond paragraph.",
        json!({
            "type": "object",
            "properties": { "text": { "type": "string", "description": "Text to echo" } },
            "required": ["text"],
        }),
        None,
        |args| {
            plain_result(vec![text(&format!(
                "echo: {}",
                args["text"].as_str().unwrap_or_default()
            ))])
        },
    )
}

fn stats_tool() -> ToolDefinition {
    tool(
        "stats",
        "Return structured stats",
        json!({ "type": "object", "properties": {} }),
        Some(json!({
            "type": "object",
            "properties": {
                "files": { "type": "number" },
                "names": { "type": "array", "items": { "type": "string" } },
            },
            "required": ["files", "names"],
        })),
        |_| AgentToolResult {
            structured_content: Some(json!({ "files": 2, "names": ["a", "b"] })),
            ..plain_result(vec![text("2 files")])
        },
    )
}

fn screenshot_tool() -> ToolDefinition {
    tool(
        "screenshot",
        "Return a screenshot",
        json!({ "type": "object", "properties": {} }),
        None,
        |_| {
            plain_result(vec![
                text("captured"),
                InputContent::Image(ImageContent {
                    data: TINY_PNG_BASE64.to_owned(),
                    mime_type: "image/png".to_owned(),
                }),
            ])
        },
    )
}

fn usage(input: i64, cost: f64) -> Usage {
    Usage {
        input,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        total_tokens: input,
        cost: UsageCost {
            input: cost,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
            total: cost,
            total_from_provider: None,
        },
        ..Default::default()
    }
}

fn tools_factory(make: impl Fn() -> Vec<ToolDefinition> + Send + Sync + 'static) -> Factory {
    factory(move |api| {
        for definition in make() {
            api.register_tool(definition)?;
        }
        Ok(())
    })
}

async fn setup(extra: Vec<Factory>) -> Harness {
    let mut factories = vec![
        factory(create_codemode_extension(Default::default())),
        tools_factory(|| vec![echo_tool(), stats_tool(), screenshot_tool()]),
    ];
    factories.extend(extra);
    harness_with(factories, &["codemode"]).await
}

async fn harness_with(factories: Vec<Factory>, active: &[&str]) -> Harness {
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(active.iter().map(|name| (*name).to_owned()).collect()),
        extension_factories: factories,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    harness
}

async fn plain_setup() -> Harness {
    harness_with(
        vec![factory(create_codemode_extension(Default::default()))],
        &["codemode"],
    )
    .await
}

fn description(harness: &Harness, name: &str) -> String {
    harness
        .session
        .state()
        .tools
        .iter()
        .find(|tool| tool.declaration().name == name)
        .map(|tool| tool.declaration().description.clone())
        .unwrap_or_default()
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn codemode_result(harness: &Harness) -> Arc<ToolResultMessage> {
    harness
        .session
        .messages()
        .into_iter()
        .rev()
        .find_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) if result.tool_name == "codemode" => {
                Some(result)
            }
            _ => None,
        })
        .expect("a codemode tool result")
}

fn result_text(message: &ToolResultMessage) -> String {
    let header =
        Regex::new(r"^Script (completed|failed)\nWall time \d+\.\d seconds\nOutput:\n$").unwrap();
    let (first, items) = message.content.split_first().expect("a header block");
    let InputContent::Text(first) = first else {
        panic!("the result starts with a text header");
    };
    assert!(header.is_match(&first.text), "{:?}", first.text);
    items
        .iter()
        .map(|block| match block {
            InputContent::Text(text) => text.text.clone(),
            InputContent::Image(_) => "<image>".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn check_saved_images(text: &str) -> String {
    let label = Regex::new(r"^\[Image saved to (\S+\.png) \(image/png, \d+B\)\]$").unwrap();
    text.split('\n')
        .map(|line| {
            let Some(captures) = label.captures(line) else {
                return line.to_owned();
            };
            let path = PathBuf::from(&captures[1]);
            let bytes = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            assert_eq!(STANDARD.encode(bytes), TINY_PNG_BASE64);
            "<saved>".to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn details(result: &ToolResultMessage) -> Value {
    result.metadata["details"].clone()
}

fn calls(result: &ToolResultMessage) -> Vec<Value> {
    details(result)["calls"].as_array().unwrap().clone()
}

fn tool_use(code: &str) -> FauxResponseStep {
    faux_assistant_message(
        vec![faux_tool_call("codemode", json!({ "code": code }), None)],
        FauxAssistantMessageOptions {
            stop_reason: Some(StopReason::ToolUse),
            ..Default::default()
        },
    )
    .into()
}

fn done() -> FauxResponseStep {
    faux_assistant_message("done", Default::default()).into()
}

async fn run(harness: &Harness, code: &str) -> Arc<ToolResultMessage> {
    harness.set_responses(vec![tool_use(code), done()]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    codemode_result(harness)
}

async fn output(harness: &Harness, code: &str) -> String {
    let result = run(harness, code).await;
    result_text(&result)
}

#[derive(Clone)]
struct Seen {
    tools: Arc<Mutex<Vec<Vec<String>>>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

fn recording(seen: &Seen) -> FauxResponseStep {
    let seen = seen.clone();
    FauxResponseStep::Factory(Arc::new(move |request| {
        let seen = seen.clone();
        async move {
            seen.tools.lock().push(
                get_current_tools(request.context.messages.iter())
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect(),
            );
            let resolved =
                pixy_ai::utils::transcript::resolve_transcript(request.context.clone(), false);
            seen.prompts.lock().push(match resolved.messages.first() {
                Some(Message::System(system)) => pixy_ai::utils::get_system_message_text(system),
                _ => String::new(),
            });
            Ok(faux_assistant_message("ok", Default::default()))
        }
        .boxed()
    }))
}

fn apply_settings(harness: &Harness, value: Value) {
    harness
        .session
        .settings_manager()
        .lock()
        .apply_overrides(&settings(value));
}

#[tokio::test]
async fn declares_initial_tools_from_defaults_and_cli_overrides() {
    let direct = ["read", "bash", "edit", "write"];
    let enabled = [
        "read", "bash", "edit", "write", "grep", "find", "webfetch", "codemode",
    ];
    let environment = SessionEnvironment::new("/", "/", |_| None);
    let shell = if cfg!(windows) {
        ["powershell"]
    } else {
        ["bash"]
    };
    for (args, config, active, declared) in [
        (&[][..], json!({}), shell.as_slice(), shell.as_slice()),
        (
            &["--tools", "read,find,codemode"][..],
            json!({"toolMode": "direct"}),
            &["read", "find", "codemode"],
            &["read", "find", "codemode"],
        ),
        (
            &[],
            json!({"toolMode": "direct"}),
            direct.as_slice(),
            direct.as_slice(),
        ),
        (
            &[],
            json!({"toolMode": "unknown"}),
            shell.as_slice(),
            shell.as_slice(),
        ),
        (
            &[],
            json!({"defaultTools": direct}),
            direct.as_slice(),
            direct.as_slice(),
        ),
        (
            &["--tools", "webfetch,codemode"],
            json!({"toolMode": "codemode"}),
            &["webfetch", "codemode"],
            &["codemode"],
        ),
        (
            &[],
            json!({"toolMode": "codemode", "defaultTools": ["webfetch", "codemode"]}),
            &["webfetch", "codemode"],
            &["codemode"],
        ),
        (
            &[],
            json!({"toolMode": "codemode", "extensions": ["-builtin:codemode"]}),
            &enabled[..7],
            &enabled[..7],
        ),
        (
            &[],
            json!({"toolMode": "direct", "defaultTools": ["+find", "-write"]}),
            &["read", "bash", "edit", "find"],
            &["read", "bash", "edit", "find"],
        ),
        (
            &[],
            json!({"toolMode": "codemode"}),
            enabled.as_slice(),
            &["codemode"],
        ),
        (
            &[],
            json!({"toolMode": "codemode", "experimental": {"codemode": {"direct": ["bash"]}}}),
            enabled.as_slice(),
            &["bash", "codemode"],
        ),
        (&["--no-tools"], json!({}), &[], &[]),
        (&["--no-builtin-tools"], json!({}), &[], &[]),
        (&["--no-tools"], json!({"toolMode": "direct"}), &[], &[]),
        (
            &["--no-builtin-tools"],
            json!({"toolMode": "direct"}),
            &[],
            &[],
        ),
    ] {
        let args = parse_args(args);
        let config = settings(config);
        let selection = resolve_tool_selection(
            &SettingsManager::in_memory(&environment, config.clone(), Default::default()),
            &ToolSelectionOptions {
                tools: args.tools,
                no_tools: if args.no_tools {
                    Some(NoTools::All)
                } else if args.no_builtin_tools {
                    Some(NoTools::Builtin)
                } else {
                    None
                },
                ..Default::default()
            },
        )
        .unwrap();
        let harness = create_harness(HarnessOptions {
            builtin_extension_factories: built_in_extensions_with(Default::default(), None)
                .into_iter()
                .map(|extension| (extension.name.to_owned(), extension.factory))
                .collect(),
            initial_active_tool_names: Some(selection.initial_active_tool_names),
            allowed_tool_names: selection.allowed_tool_names,
            settings: Some(config),
            ..Default::default()
        })
        .await;
        harness
            .session
            .bind_extensions(ExtensionBindings::default())
            .await;
        let seen = Seen {
            tools: Arc::default(),
            prompts: Arc::default(),
        };
        harness.set_responses(vec![recording(&seen)]);
        harness
            .session
            .prompt("first", PromptOptions::default())
            .await
            .unwrap();
        assert_eq!(seen.tools.lock()[0], names(declared));
        assert_eq!(harness.session.get_active_tool_names(), names(active));
    }
}

#[tokio::test]
async fn exposes_webfetch_to_codemode_only_when_enabled() {
    let harness = create_harness(HarnessOptions {
        extension_factories: vec![factory(create_codemode_extension(Default::default()))],
        uses_default_tools: true,
        settings: Some(settings(
            json!({"toolMode": "codemode", "defaultTools": ["codemode"]}),
        )),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    assert!(
        !harness
            .session
            .get_active_tool_names()
            .contains(&"webfetch".to_owned())
    );
    assert!(!description(&harness, "codemode").contains("### `webfetch`"));
    harness
        .session
        .set_active_tools_by_name(&names(&["webfetch", "codemode"]));
    assert!(description(&harness, "codemode").contains("### `webfetch`"));

    harness.set_responses(vec![
        tool_use(r#"try { await tools.webfetch({url: "file:///tmp/fixture"}) } catch (error) { text(error.message) }"#),
        faux_assistant_message("done", Default::default()).into(),
    ]);
    harness
        .session
        .prompt("fetch", PromptOptions::default())
        .await
        .unwrap();
    assert!(result_text(&codemode_result(&harness)).contains("Invalid webfetch URL"));
}

#[tokio::test]
async fn default_codemode_exposes_webfetch_and_default_direct_omits_it() {
    let codemode = create_harness(HarnessOptions {
        extension_factories: vec![factory(create_codemode_extension(Default::default()))],
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "codemode"}))),
        ..Default::default()
    })
    .await;
    codemode
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    assert!(description(&codemode, "codemode").contains("### `webfetch`"));

    let direct = create_harness(HarnessOptions {
        extension_factories: vec![factory(create_codemode_extension(Default::default()))],
        uses_default_tools: true,
        settings: Some(settings(json!({"toolMode": "direct"}))),
        ..Default::default()
    })
    .await;
    direct
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    assert_eq!(
        direct.session.get_active_tool_names(),
        names(&["read", "bash", "edit", "write"])
    );
}

#[tokio::test]
async fn low_level_session_resolves_default_tools_from_settings() {
    let harness = create_harness(HarnessOptions {
        uses_default_tools: true,
        settings: Some(settings(json!({
            "toolMode": "direct",
            "defaultTools": ["+find", "-write"],
        }))),
        ..Default::default()
    })
    .await;
    assert_eq!(
        harness.session.get_active_tool_names(),
        names(&["read", "bash", "edit", "find"])
    );
}

#[tokio::test]
async fn direct_scripts_can_discover_and_call_tools_hidden_by_another_loadout_hook() {
    let harness = setup(vec![tools_factory(|| {
        let mut hide = tool(
            "hide_echo",
            "Hide the echo declaration",
            json!({"type": "object"}),
            None,
            |_| plain_result(Vec::new()),
        );
        hide.options.prepare_loadout = Some(Arc::new(|_| {
            Some(ToolLoadoutChanges {
                hidden_declarations: names(&["echo"]),
                ..Default::default()
            })
        }));
        vec![hide]
    })])
    .await;
    apply_settings(&harness, json!({"toolMode": "direct"}));
    harness
        .session
        .set_active_tools_by_name(&names(&["codemode", "echo", "hide_echo", "read"]));
    let seen = Seen {
        tools: Arc::default(),
        prompts: Arc::default(),
    };
    harness.set_responses(vec![recording(&seen)]);
    harness
        .session
        .prompt("inspect declarations", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(
        seen.tools.lock()[0],
        names(&["codemode", "hide_echo", "read"])
    );
    let catalog = description(&harness, "codemode");
    assert!(catalog.contains("### `echo`"));
    for name in ["read", "hide_echo", "grep", "find"] {
        assert!(!catalog.contains(&format!("### `{name}`")), "{name}");
    }

    let result = run(
        &harness,
        r#"const matches = await searchTools("echo");
           return [matches.map(x => x.name), "read" in tools, "grep" in tools,
                   "find" in tools, await tools.echo({text: "reachable"})];"#,
    )
    .await;
    assert!(!result.is_error, "{:?}", result_text(&result));
    let output: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(
        output,
        json!([["echo"], false, false, false, "echo: reachable"])
    );
}

async fn run_repl(harness: &Harness, code: &str) -> Arc<ToolResultMessage> {
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("js_repl", json!({ "code": code }), None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        done(),
    ]);
    harness
        .session
        .prompt("go", PromptOptions::default())
        .await
        .unwrap();
    harness
        .session
        .messages()
        .into_iter()
        .rev()
        .find_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) if result.tool_name == "js_repl" => {
                Some(result)
            }
            _ => None,
        })
        .expect("a js_repl result")
}

fn lean_repl(harness: &Harness) {
    apply_settings(
        harness,
        json!({"experimental": {"codemode": {
            "persistent": true, "result": "lean",
        }}}),
    );
}

fn repl_text(result: &ToolResultMessage) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn codemode_repl_retains_bindings_and_tools_and_isolates_sessions() {
    let codemode = factory(create_codemode_extension(Default::default()));
    let calls_seen = Arc::new(Mutex::new(Vec::new()));
    let hooks = factory({
        let calls_seen = calls_seen.clone();
        move |api| {
            let calls_seen = calls_seen.clone();
            api.on_sync::<ToolCallEvent>(move |event, _ctx| {
                calls_seen.lock().push(event.call.tool_name.clone());
                Ok(None)
            })?;
            Ok(())
        }
    });
    let harness = harness_with(
        vec![codemode.clone(), tools_factory(|| vec![echo_tool()]), hooks],
        &["codemode"],
    )
    .await;
    lean_repl(&harness);
    let first = run_repl(
        &harness,
        r#"
        const base = await Promise.resolve(2);
        let count = 3;
        var offset = 4;
        function sum() { return base + count + offset; }
        class Boxed { value() { return sum(); } }
        globalThis.label = "saved";
        store("key", label);
        console.log(label);
    "#,
    )
    .await;
    assert!(!first.is_error, "{}", repl_text(&first));
    assert_eq!(
        repl_text(&first),
        "<console_output>\nsaved\n</console_output>"
    );
    let second = run_repl(
        &harness,
        r#"
        count++;
        [new Boxed().value(), await tools.echo({text: label}), load("key")]
    "#,
    )
    .await;
    assert!(!second.is_error, "{}", repl_text(&second));
    assert_eq!(repl_text(&second), r#"[10,"echo: saved","saved"]"#);
    assert_eq!(*calls_seen.lock(), names(&["codemode", "codemode", "echo"]));

    let other = harness_with(vec![codemode], &["codemode"]).await;
    lean_repl(&other);
    let isolated = run_repl(
        &other,
        r#"[typeof base, typeof sum, typeof label, load("key")]"#,
    )
    .await;
    assert_eq!(
        repl_text(&isolated),
        r#"["undefined","undefined","undefined",null]"#
    );
    let rejected = run_repl(&harness, "return 24;").await;
    assert!(rejected.is_error);
    let subsequent = run_repl(&harness, "sum()").await;
    assert_eq!(repl_text(&subsequent), "10");
    let exited = run_repl(&harness, "text(label); exit(); text('unreachable');").await;
    assert!(!exited.is_error);
    assert_eq!(repl_text(&exited), "saved");
}

#[tokio::test]
async fn codemode_repl_timeout_reports_lost_state_once() {
    let harness = setup(Vec::new()).await;
    lean_repl(&harness);
    assert!(!run_repl(&harness, "let saved = 1").await.is_error);
    let timed_out = run_repl(
        &harness,
        "// @options: {\"timeout_ms\": 100}\nwhile (true) {}",
    )
    .await;
    assert!(timed_out.is_error);
    assert!(repl_text(&timed_out).contains("Script timed out"));
    let fresh = run_repl(&harness, "typeof saved").await;
    assert_eq!(
        repl_text(&fresh),
        "Earlier JavaScript state was lost.\nundefined"
    );
    let next = run_repl(&harness, "let saved = 2; saved").await;
    assert_eq!(repl_text(&next), "2");
}

#[tokio::test]
async fn codemode_repl_discards_state_after_a_caught_memory_limit_error() {
    let harness = plain_setup().await;
    lean_repl(&harness);
    assert!(!run_repl(&harness, "const saved = 42").await.is_error);
    let exhausted = run_repl(
        &harness,
        "try { new ArrayBuffer(300 * 1024 * 1024) } catch {}",
    )
    .await;
    assert!(exhausted.is_error);
    assert!(repl_text(&exhausted).contains("JavaScript memory limit exceeded"));
    let fresh = run_repl(&harness, "typeof saved").await;
    assert_eq!(
        repl_text(&fresh),
        "Earlier JavaScript state was lost.\nundefined"
    );
}

#[tokio::test]
async fn codemode_repl_discards_state_after_an_in_flight_abort() {
    let harness = setup(Vec::new()).await;
    lean_repl(&harness);
    assert!(!run_repl(&harness, "const saved = 42").await.is_error);
    let repl = harness
        .session
        .state()
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "js_repl")
        .cloned()
        .unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = tokio_util::sync::CancellationToken::new();
    let execution = (repl.execute)(ToolExecution {
        tool_call_id: "aborted-repl".to_owned(),
        args: json!({"code": "await tools.echo({text: 'started'}); while (true) {}"}),
        signal: Some(signal.clone()),
        on_update: Arc::new({
            let started = started.clone();
            move |update| {
                if update
                    .details
                    .as_ref()
                    .and_then(|details| details.pointer("/calls/0"))
                    .is_some()
                {
                    started.notify_one();
                }
            }
        }),
    });
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(execution, async {
            started.notified().await;
            signal.cancel();
        })
    })
    .await
    .unwrap();
    let result = outcome.unwrap();
    assert_eq!(result.is_error, Some(true));
    let fresh = run_repl(&harness, "typeof saved").await;
    assert_eq!(
        repl_text(&fresh),
        "Earlier JavaScript state was lost.\nundefined"
    );
}

#[tokio::test]
async fn codemode_repl_is_declared_on_the_first_request_and_starts_fresh_on_reload() {
    let harness = create_harness(HarnessOptions {
        initial_active_tool_names: Some(names(&["codemode"])),
        extension_factories: vec![factory(create_codemode_extension(Default::default()))],
        settings: Some(settings(
            json!({"toolMode": "codemode", "experimental": {"codemode": {
                "persistent": true, "description": "slim", "result": "lean",
            }}}),
        )),
        ..Default::default()
    })
    .await;
    harness
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    let seen = Seen {
        tools: Arc::default(),
        prompts: Arc::default(),
    };
    harness.set_responses(vec![recording(&seen)]);
    harness
        .session
        .prompt("inspect tools", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(seen.tools.lock()[0], names(&["js_repl"]));
    let catalog = description(&harness, "js_repl");
    assert!(catalog.contains("persist between calls"));
    assert!(catalog.contains("completion value"));
    assert!(!run_repl(&harness, "var saved = 42").await.is_error);
    harness
        .session
        .reload(ReloadOptions::default())
        .await
        .unwrap();
    let repl = harness
        .session
        .state()
        .tools
        .iter()
        .find(|tool| tool.declaration().name == "js_repl")
        .cloned()
        .unwrap();
    let fresh = (repl.execute)(ToolExecution {
        tool_call_id: "fresh-repl".to_owned(),
        args: json!({"code": "typeof saved"}),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap();
    assert_eq!(fresh.is_error, None);
    assert!(matches!(
        fresh.content.as_deref(),
        Some([InputContent::Text(text)]) if text.text == "undefined"
    ));
}

#[tokio::test]
async fn codemode_mixed_bash_is_direct_on_the_first_request_and_unavailable_inside_scripts() {
    let harness = plain_setup().await;
    apply_settings(
        &harness,
        json!({"experimental": {"codemode": {"direct": ["bash"]}}}),
    );
    harness
        .session
        .set_active_tools_by_name(&names(&["codemode", "bash", "read"]));
    let seen = Seen {
        tools: Arc::default(),
        prompts: Arc::default(),
    };
    harness.set_responses(vec![recording(&seen)]);
    harness
        .session
        .prompt("inspect tools", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(seen.tools.lock()[0], names(&["codemode", "bash"]));
    let catalog = description(&harness, "codemode");
    assert!(!catalog.contains("### `bash`"));
    assert!(catalog.contains("### `read`"));
    let result = run(&harness, "await tools.bash({command: 'echo unreachable'});").await;
    assert!(result.is_error);
    assert!(result_text(&result).contains("tools.bash does not exist."));
    assert!(calls(&result).is_empty());
}

#[tokio::test]
async fn codemode_default_retains_async_function_output_and_fresh_scope() {
    let harness = plain_setup().await;
    assert_eq!(
        output(
            &harness,
            "const value = 42; return await Promise.resolve(value);"
        )
        .await,
        "42"
    );
    assert_eq!(output(&harness, "return typeof value;").await, "undefined");
}

#[tokio::test]
async fn presents_callable_tools_per_tool_mode() {
    let harness = setup(vec![tools_factory(|| {
        let mut definition = tool(
            "nested",
            "Script-only tool",
            json!({"type": "object"}),
            None,
            |_| plain_result(vec![text("nested result")]),
        );
        definition.options.exposure = ToolExposure::Codemode;
        vec![definition]
    })])
    .await;
    let seen = Seen {
        tools: Arc::default(),
        prompts: Arc::default(),
    };

    apply_settings(&harness, json!({ "toolMode": "direct" }));
    harness
        .session
        .set_active_tools_by_name(&names(&["read", "echo", "codemode"]));
    assert_eq!(
        description(&harness, "echo"),
        "Echo text back.\n\nSecond paragraph."
    );
    assert!(!description(&harness, "codemode").contains("### `echo`"));
    assert!(description(&harness, "codemode").contains(DIRECT_TOOL_CALL_NOTICE));
    harness.set_responses(vec![recording(&seen)]);
    harness
        .session
        .prompt("direct", PromptOptions::default())
        .await
        .unwrap();
    for name in ["read", "echo", "codemode"] {
        assert!(seen.tools.lock()[0].contains(&name.to_owned()), "{name}");
    }
    assert!(seen.prompts.lock()[0].contains("\n- read: "));

    assert!(description(&harness, "codemode").contains("### `nested`"));
    let result = run(&harness, "return await tools.nested({});").await;
    assert!(!result.is_error);
    assert_eq!(result_text(&result), "nested result");

    apply_settings(&harness, json!({ "toolMode": "codemode" }));
    harness
        .session
        .set_active_tools_by_name(&names(&["read", "echo", "codemode"]));
    assert!(!description(&harness, "echo").contains("Codemode: `tools.echo"));
    assert!(description(&harness, "codemode").contains("### `echo`"));
    assert!(!description(&harness, "codemode").contains(DIRECT_TOOL_CALL_NOTICE));
    assert!(!description(&harness, "codemode").contains("### `stats`"));
    harness.set_responses(vec![recording(&seen)]);
    harness
        .session
        .prompt("codemode", PromptOptions::default())
        .await
        .unwrap();
    let (tools, prompts) = (seen.tools.lock().clone(), seen.prompts.lock().clone());
    assert!(tools[1].contains(&"codemode".to_owned()));
    assert!(!tools[1].contains(&"echo".to_owned()));
    assert!(!tools[1].contains(&"read".to_owned()));
    assert!(!prompts[1].contains("\n- read: "));
    assert!(prompts[1].contains("\n- codemode: "));
    assert!(!harness.session.system_prompt().contains("\n- read: "));
    assert!(!prompts[1].contains("Use read to examine files"));
    assert!(
        description(&harness, "codemode")
            .contains("- Use read to examine files instead of cat or sed.")
    );

    harness.session.set_active_tools_by_name(&names(&["echo"]));
    assert_eq!(
        description(&harness, "echo"),
        "Echo text back.\n\nSecond paragraph."
    );
}

#[tokio::test]
async fn shows_the_guidelines_of_tools_that_do_not_fit_the_inline_budget_through_describe_tool() {
    let harness = setup(Vec::new()).await;
    apply_settings(&harness, json!({ "codemode": { "inlineBudget": 0 } }));
    harness
        .session
        .set_active_tools_by_name(&names(&["read", "codemode"]));
    assert!(!description(&harness, "codemode").contains("### `read`"));

    let result = run(&harness, "text(await describeTool(\"read\"))").await;

    assert!(result_text(&result).contains("- Use read to examine files instead of cat or sed."));
}

#[tokio::test]
async fn runs_nested_calls_in_parallel_and_returns_only_the_script_result() {
    let harness = setup(Vec::new()).await;
    let result = run(
        &harness,
        r#"
            const [a, b, stats] = await Promise.all([
                tools.echo({ text: "one" }),
                tools.echo({ text: "two" }),
                tools.stats({}),
            ]);
            console.log("files", stats.files);
            text(ALL_TOOLS.map((tool) => tool.name).join(","));
            return { a, b, names: stats.names };
        "#,
    )
    .await;

    assert!(!result.is_error);
    assert_eq!(
        result_text(&result),
        "==> text 1/2 <==\necho,stats,screenshot\n==> text 2/2 <==\n{\"a\":\"echo: one\",\"b\":\"echo: two\",\"names\":[\"a\",\"b\"]}\n<console_output>\nfiles 2\n</console_output>"
    );
    let nested = calls(&result);
    let summary: Vec<_> = nested
        .iter()
        .map(|call| {
            (
                call["name"].as_str().unwrap(),
                call["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(summary, [("echo", "ok"), ("echo", "ok"), ("stats", "ok")]);
    let prefix = format!("{}/", result.tool_call_id);
    assert!(
        nested
            .iter()
            .all(|call| call["id"].as_str().unwrap().starts_with(&prefix))
    );
    let tool_results = harness
        .session
        .messages()
        .into_iter()
        .filter(|message| matches!(message, AgentMessage::Llm(Message::ToolResult(_))))
        .count();
    assert_eq!(tool_results, 1);
}

#[tokio::test]
async fn routes_nested_calls_through_extension_hooks() {
    let harness = setup(vec![factory(|api| {
        api.on_sync::<ToolCallEvent>(|event, _ctx| {
            if event.call.tool_name == "echo" && event.input["text"] == "forbidden" {
                return Ok(Some(BeforeToolCallResult {
                    block: true,
                    reason: Some("echo of forbidden text is blocked".to_owned()),
                    terminate: None,
                }));
            }
            Ok(None)
        })?;
        api.on_sync::<ToolResultEvent>(|event, _ctx| {
            if event.call.tool_name == "stats" {
                return Ok(Some(ToolResultEventResult {
                    content: Some(vec![text("redacted")]),
                    ..Default::default()
                }));
            }
            Ok(None)
        })?;
        Ok(())
    })])
    .await;
    let result = run(
        &harness,
        r#"
            let blocked;
            try {
                await tools.echo({ text: "forbidden" });
            } catch (error) {
                blocked = error.message;
            }
            const stats = await tools.stats({});
            return { blocked, stats };
        "#,
    )
    .await;

    let value: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(
        value,
        json!({ "blocked": "echo of forbidden text is blocked", "stats": "redacted" })
    );
    let statuses: Vec<_> = calls(&result)
        .iter()
        .map(|call| call["status"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(statuses, ["error", "ok"]);
}

#[tokio::test]
async fn adds_the_usage_of_nested_results_to_the_codemode_result() {
    let harness = setup(vec![tools_factory(|| {
        vec![tool(
            "billed",
            "Run a model",
            json!({ "type": "object", "properties": {} }),
            None,
            |_| AgentToolResult {
                usage: Some(usage(100, 0.25)),
                ..plain_result(vec![text("ran")])
            },
        )]
    })])
    .await;
    let result = run(
        &harness,
        r#"await tools.billed({}); await tools.billed({}); await tools.echo({ text: "x" });"#,
    )
    .await;

    let usage = &result.metadata["usage"];
    assert_eq!(usage["input"], 200);
    assert_eq!(usage["totalTokens"], 200);
    assert!((usage["cost"]["total"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    let persisted = harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "toolResult")
        .map(|entry| entry["message"]["usage"].clone())
        .unwrap();
    assert_eq!(persisted, *usage);
    assert!((harness.session.get_session_stats().cost - 0.5).abs() < 1e-9);
}

#[tokio::test]
async fn keeps_structured_content_that_tool_result_handlers_replace_along_with_the_content() {
    let harness = setup(vec![factory(|api| {
        api.on_sync::<ToolResultEvent>(|event, _ctx| {
            if event.call.tool_name == "stats" {
                return Ok(Some(ToolResultEventResult {
                    content: Some(vec![text("0 files")]),
                    structured_content: Some(json!({ "files": 0, "names": [] })),
                    ..Default::default()
                }));
            }
            Ok(None)
        })?;
        api.on_sync::<ToolResultEvent>(|event, _ctx| {
            if event.call.tool_name == "stats" {
                return Ok(Some(ToolResultEventResult {
                    details: Some(json!({ "audited": true })),
                    ..Default::default()
                }));
            }
            Ok(None)
        })?;
        Ok(())
    })])
    .await;
    let result = run(&harness, "return await tools.stats({});").await;
    let value: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(value, json!({ "files": 0, "names": [] }));
}

#[tokio::test]
async fn attaches_only_the_images_the_script_passes_to_image_in_output_order_each_after_its_saved_path()
 {
    let harness = setup(Vec::new()).await;
    let code = format!(
        "const shot = await tools.screenshot({{}});\ntext(shot);\nimage(\"data:image/png;base64,{TINY_PNG_BASE64}\");\nimage(\"data:image/png;base64,{TINY_PNG_BASE64}\");\ntext(\"after\");"
    );
    let result = run(&harness, &code).await;

    let output = result_text(&result);
    let lines: Vec<&str> = output.split('\n').collect();
    assert_eq!(
        lines,
        [
            "==> text 1/2 <==",
            "captured",
            lines[2],
            "<image>",
            lines[2],
            "<image>",
            "==> text 2/2 <==",
            "after",
        ]
    );
    assert_eq!(check_saved_images(lines[2]), "<saved>");
    let InputContent::Image(image) = &result.content[2] else {
        panic!("an image block");
    };
    assert_eq!(
        (image.data.as_str(), image.mime_type.as_str()),
        (TINY_PNG_BASE64, "image/png")
    );
}

#[tokio::test]
async fn marks_where_each_text_item_starts_and_puts_console_lines_last_in_one_text_block() {
    let harness = setup(Vec::new()).await;
    let result = run(
        &harness,
        "text(\"one\\ntwo\");\nconsole.log(\"a\");\nconsole.log(\"b\");\ntext(\"three\\n\");\nreturn 4;",
    )
    .await;

    assert_eq!(result.content.len(), 2);
    assert_eq!(
        result_text(&result),
        "==> text 1/3 <==\none\ntwo\n==> text 2/3 <==\nthree\n==> text 3/3 <==\n4\n<console_output>\na\nb\n</console_output>"
    );
}

#[tokio::test]
async fn reports_script_failures_as_results_that_keep_partial_output_and_the_calls_that_ran() {
    let harness = setup(Vec::new()).await;
    let result = run(
        &harness,
        "text(\"partial\");\nconsole.log(\"log\");\nawait tools.echo({ text: \"x\" });\nthrow new Error(\"boom\");",
    )
    .await;

    assert!(result.is_error);
    let InputContent::Text(header) = &result.content[0] else {
        panic!("a text header");
    };
    assert!(header.text.starts_with("Script failed\n"));
    let output = result_text(&result);
    let expected = Regex::new(
        r"^partial\n<console_output>\nlog\n</console_output>\nScript error:\nError: boom\n",
    )
    .unwrap();
    assert!(expected.is_match(&output), "{output}");
    assert!(output.contains("codemode.js:4"), "{output}");
    assert!(output.contains("Tool calls made before the failure (they are not undone): echo (ok)"));
    let called: Vec<_> = calls(&result)
        .iter()
        .map(|call| call["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(called, ["echo"]);
}

const INCREMENT: &str =
    "const next = (load(\"count\") ?? 0) + 1;\nstore(\"count\", next);\nreturn next;";

fn store_entries(harness: &Harness) -> Vec<Value> {
    harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .filter(|entry| {
            entry["type"] == "custom" && entry["customType"] == CODEMODE_STORE_ENTRY_TYPE
        })
        .map(|entry| entry["data"].clone())
        .collect()
}

#[tokio::test]
async fn applies_the_timeout_ms_option_and_rejects_invalid_options() {
    let harness = plain_setup().await;
    let timed_out = run(
        &harness,
        "// @options: {\"timeout_ms\": 200}\nwhile (true) {}",
    )
    .await;
    assert!(timed_out.is_error);
    assert!(result_text(&timed_out).contains("Script error:\nScript timed out"));

    let invalid = run(&harness, "// @options: {\"yield\": 1}\ntext(1)").await;
    assert!(invalid.is_error);
    assert_eq!(invalid.content.len(), 1);
    let InputContent::Text(message) = &invalid.content[0] else {
        panic!("a text block");
    };
    assert_eq!(
        message.text,
        "@options only supports `max_output_tokens` and `timeout_ms`; got `yield`"
    );

    let misplaced = run(
        &harness,
        "// count\n// @options: {\"timeout_ms\": 200}\nwhile (true) {}",
    )
    .await;
    assert!(misplaced.is_error);
    let InputContent::Text(message) = &misplaced.content[0] else {
        panic!("a text block");
    };
    assert_eq!(
        message.text,
        "The // @options: line must be the first line of the input; found one on line 2"
    );
}

#[tokio::test]
async fn truncates_output_to_the_token_budget_and_spills_the_full_text() {
    let harness = plain_setup().await;
    let code = format!(
        "// @options: {{\"max_output_tokens\": 30}}\nfor (let i = 0; i < 100; i++) text(\"row \" + i);\nimage(\"data:image/png;base64,{TINY_PNG_BASE64}\");"
    );
    let result = run(&harness, &code).await;
    let path = details(&result)["fullOutputPath"]
        .as_str()
        .expect("a spill file")
        .to_owned();
    let output = result_text(&result);
    assert!(output.starts_with("Warning: truncated output"), "{output}");
    assert!(output.contains("row 0\n"));
    assert!(output.contains("tokens truncated"));
    assert!(output.contains("row 99\n"));
    assert!(!output.contains("row 50\n"));
    assert!(output.contains(&format!("[Full output: {path} (read with offset/limit)]")));
    let InputContent::Image(image) = result.content.last().unwrap() else {
        panic!("an image block");
    };
    assert_eq!(image.data, TINY_PNG_BASE64);
    let lines: Vec<&str> = output.split('\n').collect();
    assert_eq!(check_saved_images(lines[lines.len() - 2]), "<saved>");
    let spilled = std::fs::read_to_string(&path).unwrap();
    let expected: Vec<String> = (0..100)
        .map(|i| format!("==> text {}/100 <==\nrow {i}", i + 1))
        .collect();
    assert_eq!(spilled, expected.join("\n"));
    let _ = std::fs::remove_file(&path);

    let small = run(&harness, "return { ok: true };").await;
    assert!(
        details(&small)
            .get("fullOutputPath")
            .is_none_or(Value::is_null)
    );
}

#[tokio::test]
async fn formats_output_at_the_item_limit_in_linear_time() {
    let harness = plain_setup().await;
    let started = std::time::Instant::now();
    let result = run(&harness, "for (let i = 0; i < 100000; i++) text(\"\");").await;
    let elapsed = started.elapsed();
    if let Some(path) = details(&result)["fullOutputPath"].as_str() {
        let _ = std::fs::remove_file(path);
    }
    assert!(!result.is_error);
    assert!(result_text(&result).contains("==> text 100000/100000 <=="));
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
}

#[tokio::test]
async fn resolves_bash_calls_to_structured_results_also_for_non_zero_exit_codes() {
    let harness = harness_with(
        vec![factory(create_codemode_extension(Default::default()))],
        &["codemode", "bash"],
    )
    .await;
    let result = run(
        &harness,
        "const r = await tools.bash({ command: \"echo out; exit 3\" });\ntext(JSON.stringify([r.output, r.exit_code, typeof r.wall_time_seconds]));",
    )
    .await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(result_text(&result), "[\"out\\n\",3,\"number\"]");
}

#[tokio::test]
async fn resolves_read_calls_to_text_for_text_files_and_to_image_blocks_that_image_shows() {
    let harness = harness_with(
        vec![factory(create_codemode_extension(Default::default()))],
        &["codemode", "read"],
    )
    .await;
    let cwd = harness.root.join("project");
    std::fs::write(cwd.join("notes.txt"), "hello").unwrap();
    std::fs::write(
        cwd.join("pixel.png"),
        STANDARD.decode(TINY_PNG_BASE64).unwrap(),
    )
    .unwrap();
    let result = run(
        &harness,
        "text(await tools.read({ path: \"notes.txt\" }));\nconst shot = await tools.read({ path: \"pixel.png\" });\ntext(shot.note);\nimage(shot);",
    )
    .await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(
        check_saved_images(&result_text(&result)),
        "==> text 1/2 <==\n1|hello\n==> text 2/2 <==\nRead image file [image/png]\n<saved>\n<image>"
    );
    let InputContent::Image(image) = result.content.last().unwrap() else {
        panic!("an image block");
    };
    assert_eq!(image.data, TINY_PNG_BASE64);
}

#[tokio::test]
async fn auto_output_shows_a_returned_read_image() {
    for enabled in [false, true] {
        let harness = harness_with(
            vec![factory(create_codemode_extension(Default::default()))],
            &["codemode", "read"],
        )
        .await;
        apply_settings(
            &harness,
            json!({"experimental": {"codemode": {"autoOutput": enabled}}}),
        );
        std::fs::write(
            harness.root.join("project").join("pixel.png"),
            STANDARD.decode(TINY_PNG_BASE64).unwrap(),
        )
        .unwrap();
        let result = run(
            &harness,
            "const shot = await tools.read({ path: \"pixel.png\" });\nreturn shot;",
        )
        .await;
        assert!(!result.is_error, "{}", result_text(&result));
        let images = result
            .content
            .iter()
            .filter_map(|block| match block {
                InputContent::Image(image) => Some(image.data.as_str()),
                InputContent::Text(_) => None,
            })
            .collect::<Vec<_>>();
        let expected: &[&str] = if enabled { &[TINY_PNG_BASE64] } else { &[] };
        assert_eq!(images, expected, "{}", result_text(&result));
    }
}

async fn direct_read(harness: &Harness, args: Value) -> Arc<ToolResultMessage> {
    let previous = harness.session.get_active_tool_names();
    harness.session.set_active_tools_by_name(&names(&["read"]));
    harness.set_responses(vec![
        faux_assistant_message(
            vec![faux_tool_call("read", args, None)],
            FauxAssistantMessageOptions {
                stop_reason: Some(StopReason::ToolUse),
                ..Default::default()
            },
        )
        .into(),
        done(),
    ]);
    harness
        .session
        .prompt("direct", PromptOptions::default())
        .await
        .unwrap();
    harness.session.set_active_tools_by_name(&previous);
    harness
        .session
        .messages()
        .into_iter()
        .rev()
        .find_map(|message| match message {
            AgentMessage::Llm(Message::ToolResult(result)) if result.tool_name == "read" => {
                Some(result)
            }
            _ => None,
        })
        .unwrap()
}

fn read_text(result: &ToolResultMessage) -> String {
    result
        .content
        .iter()
        .map(|block| match block {
            InputContent::Text(text) => text.text.as_str(),
            InputContent::Image(_) => panic!("expected text"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn read_value_matches_direct_text_without_changing_images_or_errors() {
    let harness = plain_setup().await;
    harness
        .session
        .set_active_tools_by_name(&names(&["codemode", "read"]));
    let cwd = harness.root.join("project");
    std::fs::write(cwd.join("data.json"), "{\n  \"count\": 2\n}").unwrap();
    std::fs::write(
        cwd.join("pixel.png"),
        STANDARD.decode(TINY_PNG_BASE64).unwrap(),
    )
    .unwrap();
    let script = r#"
        const data = await tools.read({path: "data.json"});
        let parsed;
        try {
            parsed = JSON.parse(data);
        } catch (error) {
            if (!(error instanceof SyntaxError)) throw error;
            parsed = error.name;
        }
        const image = await tools.read({path: "pixel.png"});
        const failure = await tools.read({path: "missing.txt"}).then(
            () => null,
            error => error.message,
        );
        const window = await tools.read({path: "data.json", offset: 2, limit: 1});
        return {data, parsed, image, failure, window};
    "#;
    let result = run(&harness, script).await;
    assert!(!result.is_error, "{}", result_text(&result));
    let value: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(value["parsed"], "SyntaxError");
    assert_eq!(
        value["image"],
        json!({
            "type": "image",
            "data": TINY_PNG_BASE64,
            "mimeType": "image/png",
            "note": "Read image file [image/png]",
        })
    );

    for (key, args) in [
        ("data", json!({ "path": "data.json" })),
        (
            "window",
            json!({ "path": "data.json", "offset": 2, "limit": 1 }),
        ),
    ] {
        let direct = direct_read(&harness, args).await;
        assert!(!direct.is_error);
        assert_eq!(read_text(&direct), value[key].as_str().unwrap());
    }
    let failure = direct_read(&harness, json!({ "path": "missing.txt" })).await;
    assert!(failure.is_error);
    assert_eq!(value["failure"], read_text(&failure));
}

#[tokio::test]
async fn read_override_returns_its_structured_value_without_the_builtin_note() {
    let harness = harness_with(
        vec![
            factory(create_codemode_extension(Default::default())),
            tools_factory(|| {
                vec![tool(
                    "read",
                    "Read extension data",
                    json!({ "type": "object", "properties": {} }),
                    Some(json!({
                        "type": "object",
                        "properties": { "value": { "type": "number" } },
                        "required": ["value"],
                    })),
                    |_| AgentToolResult {
                        structured_content: Some(json!({ "value": 42 })),
                        ..plain_result(vec![text("extension data")])
                    },
                )]
            }),
        ],
        &["read", "codemode"],
    )
    .await;
    let description = description(&harness, "codemode");
    assert!(description.contains("Read extension data"));
    assert!(!description.contains(r#".replace(/^\d+\|/gm, "")"#));
    let result = run(&harness, "return await tools.read({});").await;
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&result)).unwrap(),
        json!({ "value": 42 })
    );
}

#[tokio::test]
async fn read_value_note_appears_whenever_read_is_callable_and_restores_content() {
    let harness = plain_setup().await;
    let expression = r#".replace(/^\d+\|/gm, "")"#;
    assert!(!description(&harness, "codemode").contains(expression));
    apply_settings(&harness, json!({ "toolMode": "direct" }));
    harness
        .session
        .set_active_tools_by_name(&names(&["read", "codemode"]));
    assert!(!description(&harness, "codemode").contains(expression));
    apply_settings(&harness, json!({ "toolMode": "codemode" }));
    harness
        .session
        .set_active_tools_by_name(&names(&["read", "codemode"]));
    let documented = description(&harness, "codemode");
    let replace = documented
        .split('`')
        .find(|part| part.starts_with(".replace("))
        .expect("codemode description documents how to strip line numbers");
    assert_eq!(replace, expression);

    let original = "{\n\n  \"value\": \"12|literal\"\n}";
    std::fs::write(harness.root.join("project/data.json"), original).unwrap();
    let result = run(
        &harness,
        &format!(
            r#"const numbered = await tools.read({{path: "data.json"}}); const raw = numbered{replace}; return [numbered, raw, JSON.parse(raw)];"#
        ),
    )
    .await;
    assert!(!result.is_error, "{}", result_text(&result));
    let values: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(
        values,
        json!([
            "1|{\n2|\n3|  \"value\": \"12|literal\"\n4|}",
            original,
            {"value": "12|literal"}
        ])
    );
}

#[tokio::test]
async fn read_value_returns_the_direct_read_text_after_hooks_once() {
    let harness = harness_with(
        vec![
            factory(create_codemode_extension(Default::default())),
            factory(|api| {
                api.on_sync::<ToolResultEvent>(|event, _ctx| {
                    if event.call.tool_name != "read" || event.input["path"] != "annotated.txt" {
                        return Ok(None);
                    }
                    let mut content = event.result.content.clone().unwrap();
                    content.push(text("[reviewed]"));
                    Ok(Some(ToolResultEventResult {
                        content: Some(content),
                        structured_content: Some(json!("script-only")),
                        ..Default::default()
                    }))
                })?;
                Ok(())
            }),
        ],
        &["codemode", "read"],
    )
    .await;
    for (path, suffix) in [("notes.txt", ""), ("annotated.txt", "\n[reviewed]")] {
        std::fs::write(harness.root.join("project").join(path), "one\ntwo\nthree").unwrap();
        let direct = direct_read(&harness, json!({ "path": path, "offset": 2, "limit": 1 })).await;
        assert!(!direct.is_error);
        let direct_text = read_text(&direct);
        assert_eq!(
            direct_text,
            format!("2|two\n\n[1 more lines in file. Use offset=3 to continue.]{suffix}")
        );
        let nested = run(
            &harness,
            &format!("return await tools.read({{path: '{path}', offset: 2, limit: 1}});"),
        )
        .await;
        assert!(!nested.is_error, "{}", result_text(&nested));
        assert_eq!(result_text(&nested), direct_text);
        assert_eq!(calls(&nested).len(), 1);
        assert_eq!(calls(&nested)[0]["name"], "read");
    }
}

#[tokio::test]
async fn persists_store_writes_as_custom_entries_for_later_calls() {
    let harness = plain_setup().await;
    assert_eq!(output(&harness, INCREMENT).await, "1");
    assert_eq!(output(&harness, INCREMENT).await, "2");
    assert_eq!(
        store_entries(&harness),
        [
            json!({ "set": { "count": 1 }, "delete": [] }),
            json!({ "set": { "count": 2 }, "delete": [] })
        ]
    );
    let appended = harness
        .events
        .lock()
        .iter()
        .filter(|event| match event {
            AgentSessionEvent::EntryAppended { entry } => {
                entry["type"] == "custom" && entry["customType"] == CODEMODE_STORE_ENTRY_TYPE
            }
            _ => false,
        })
        .count();
    assert_eq!(appended, 2);

    let cleared = run(
        &harness,
        "store(\"count\", undefined);\nreturn load(\"count\") === undefined;",
    )
    .await;
    assert_eq!(result_text(&cleared), "true");
    assert_eq!(
        store_entries(&harness).last().unwrap(),
        &json!({ "set": {}, "delete": ["count"] })
    );
}

#[tokio::test]
async fn appends_nothing_for_failed_scripts_or_scripts_without_writes() {
    let harness = plain_setup().await;
    assert!(
        run(&harness, "store(\"count\", 5);\nthrow new Error(\"boom\");")
            .await
            .is_error
    );
    assert!(
        !run(&harness, "return load(\"count\") ?? \"missing\";")
            .await
            .is_error
    );
    assert!(store_entries(&harness).is_empty());
}

#[tokio::test]
async fn runs_without_a_session_starting_from_an_empty_store() {
    let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
    let definition = create_codemode_tool_definition(CodemodeToolOptions {
        limiter: Arc::new(CodemodeWorkerLimiter::new()),
        ..Default::default()
    });
    let result = (definition.execute)((
        pixy_agent::types::ToolExecution {
            tool_call_id: "direct".to_owned(),
            args: json!({ "code": INCREMENT }),
            signal: None,
            on_update: Arc::new(|_| {}),
        },
        runner.create_tool_context("direct", None),
    ))
    .await
    .unwrap();
    let content = result.content.unwrap();
    let InputContent::Text(output) = &content[1] else {
        panic!("a text block");
    };
    assert_eq!(output.text, "1");
}

#[tokio::test]
async fn loads_the_values_written_on_the_current_branch() {
    let harness = plain_setup().await;
    run(&harness, INCREMENT).await;
    let first_prompt = harness
        .session_manager
        .lock()
        .get_branch(None)
        .iter()
        .find(|entry| entry["type"] == "message")
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .expect("a first prompt entry");
    assert_eq!(output(&harness, INCREMENT).await, "2");

    harness
        .session_manager
        .lock()
        .branch(&first_prompt)
        .unwrap();
    assert_eq!(output(&harness, INCREMENT).await, "1");
}

#[test]
fn folds_store_entries_from_the_root_ignoring_malformed_data() {
    let entry = |data: Value, custom_type: &str| -> Arc<Value> {
        Arc::new(json!({
            "type": "custom",
            "customType": custom_type,
            "data": data,
            "id": "entry",
            "parentId": null,
            "timestamp": "1970-01-01T00:00:00.000Z",
        }))
    };
    let store = read_codemode_store(&[
        entry(
            json!({ "set": { "a": 1, "b": { "c": 2 } }, "delete": [] }),
            CODEMODE_STORE_ENTRY_TYPE,
        ),
        entry(
            json!({ "set": { "a": 3 }, "delete": ["b"] }),
            CODEMODE_STORE_ENTRY_TYPE,
        ),
        entry(json!({ "set": { "z": 1 } }), CODEMODE_STORE_ENTRY_TYPE),
        entry(
            json!({ "set": { "other": 1 }, "delete": [] }),
            "other-extension",
        ),
    ]);
    assert_eq!(Value::Object(store), json!({ "a": 3 }));
}
