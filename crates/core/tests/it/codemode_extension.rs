use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::{AgentTool, AgentToolCallOutcome, AgentToolResult, ToolExecution};
use pixy_ai::types::{InputContent, TextContent, Tool, ToolCall};
use pixy_core::{
    core::{extensions::*, session_environment::SessionEnvironment},
    extensions::{
        built_in_extensions_with,
        codemode::execute::{Admission, CodemodeWorkerLimiter},
    },
};
use serde_json::{Value, json};

type Entries = Vec<(String, Option<Value>)>;

fn runner() -> ExtensionRunner {
    ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None))
}

fn text(text: &str) -> InputContent {
    InputContent::Text(TextContent {
        text: text.to_owned(),
        text_signature: None,
    })
}

fn load_built_ins(runner: &ExtensionRunner) {
    for extension in built_in_extensions_with(Default::default(), None) {
        let factory = extension.factory.clone();
        runner
            .register_extension(extension.name, move |api| factory(api))
            .unwrap();
    }
}

fn execution(code: &str) -> ToolExecution {
    ToolExecution {
        tool_call_id: "call-1".to_owned(),
        args: json!({ "code": code }),
        signal: None,
        on_update: Arc::new(|_| {}),
    }
}

fn result_text(result: &AgentToolResult) -> Vec<String> {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn registers_codemode_and_tool_search_inactive_and_model_only() {
    let runner = runner();
    load_built_ins(&runner);
    let tools = runner.get_all_registered_tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.definition.name()).collect();
    assert_eq!(names, ["codemode", "tool_search"]);
    for tool in &tools {
        assert_eq!(tool.definition.options.default_active, Some(false));
        assert_eq!(tool.definition.options.exposure, ToolExposure::ModelOnly);
    }
    let codemode = &tools[0].definition;
    assert!(codemode.declaration.constrained_sampling.is_some());
    let reach = codemode.options.reaches_tools.as_ref().unwrap();
    assert!(matches!(
        reach(
            json!({ "code": "await searchTools('x')" })
                .as_object()
                .unwrap()
        ),
        ToolReach::All
    ));
    match reach(
        json!({ "code": "tools.mcp__docs__search({})" })
            .as_object()
            .unwrap(),
    ) {
        ToolReach::Names(words) => assert!(words.contains(&"mcp__docs__search".to_owned())),
        ToolReach::All => panic!("expected names"),
    }
}

#[tokio::test]
async fn tool_search_loads_matching_deferred_tools() {
    let runner = runner();
    runner
        .register_extension("docs", |api| {
            let mut definition = ToolDefinition::new(
                Tool {
                    name: "mcp__docs__search".to_owned(),
                    description: "Search the documentation.".to_owned(),
                    parameters: json!({ "type": "object", "properties": {} }),
                    constrained_sampling: None,
                },
                "search",
                Arc::new(|_| async { Ok(AgentToolResult::default()) }.boxed()),
            );
            definition.options.exposure = ToolExposure::Deferred;
            api.register_tool(definition)
        })
        .unwrap();
    load_built_ins(&runner);
    let registered = runner.get_all_registered_tools();
    let active = Arc::new(Mutex::new(vec!["tool_search".to_owned()]));
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                get_all_tools: Some(Arc::new(move || registered.clone())),
                get_active_tools: Some({
                    let active = active.clone();
                    Arc::new(move || active.lock().clone())
                }),
                set_active_tools: Some({
                    let active = active.clone();
                    Arc::new(move |names| *active.lock() = names)
                }),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let search = runner
        .get_all_registered_tools()
        .into_iter()
        .find(|tool| tool.definition.name() == "tool_search")
        .unwrap();
    let tool = runner.wrap_registered_tool(&search);
    let result = (tool.execute)(ToolExecution {
        tool_call_id: "call".to_owned(),
        args: json!({ "query": "documentation" }),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap();
    assert_eq!(
        result_text(&result),
        [
            "Loaded 1 tool. They are available from your next call:\n- mcp__docs__search: Search the documentation."
        ]
    );
    assert_eq!(
        result.details,
        Some(json!({ "loaded": ["mcp__docs__search"] }))
    );
    assert_eq!(*active.lock(), ["tool_search", "mcp__docs__search"]);

    let empty = (tool.execute)(ToolExecution {
        tool_call_id: "call".to_owned(),
        args: json!({ "query": "   " }),
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await;
    assert!(empty.is_err());
}

#[tokio::test]
async fn codemode_scripts_call_nested_tools_and_keep_store_writes() {
    let runner = runner();
    load_built_ins(&runner);
    let echo = Arc::new(AgentTool::new(
        Tool {
            name: "echo".to_owned(),
            description: "Echo arguments.".to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
            constrained_sampling: None,
        },
        "echo",
        Arc::new(|_| async { Ok(AgentToolResult::default()) }.boxed()),
    ));
    let entries: Arc<Mutex<Entries>> = Arc::default();
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                append_entry: Some({
                    let entries = entries.clone();
                    Arc::new(move |entry| {
                        entries.lock().push(entry);
                        Ok(())
                    })
                }),
                ..Default::default()
            },
            context: ExtensionContextActions {
                get_callable_tools: Some(Arc::new(move || vec![echo.clone()])),
                execute_tool: Some(Arc::new(|request| {
                    async move {
                        AgentToolCallOutcome {
                            tool_call: ToolCall {
                                id: format!("{}/1", request.caller_id),
                                name: request.name.clone(),
                                arguments: request.args.clone(),
                                thought_signature: None,
                                namespace: None,
                                arguments_error: None,
                            },
                            result: AgentToolResult {
                                content: Some(vec![text(&format!(
                                    "echo:{}",
                                    serde_json::to_string(&request.args).unwrap()
                                ))]),
                                ..Default::default()
                            },
                            is_error: false,
                            duration_ms: Some(1),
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
    let registered = runner
        .get_all_registered_tools()
        .into_iter()
        .find(|tool| tool.definition.name() == "codemode")
        .unwrap();
    let tool = runner.wrap_registered_tool(&registered);
    let result = (tool.execute)(execution(
        "store('seen', 1);\nreturn await tools.echo({ a: 1 });",
    ))
    .await
    .unwrap();
    assert_eq!(result.is_error, None);
    let texts = result_text(&result);
    assert!(texts[0].starts_with("Script completed\nWall time "));
    assert_eq!(texts[1], "echo:{\"a\":1}");
    let calls = &result.details.as_ref().unwrap()["calls"];
    assert_eq!(calls[0]["id"], "call-1/1");
    assert_eq!(calls[0]["name"], "echo");
    assert_eq!(calls[0]["args"], "{\"a\":1}");
    assert_eq!(calls[0]["status"], "ok");
    {
        let entries = entries.lock();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "codemode-store");
        assert_eq!(
            entries[0].1,
            Some(json!({ "set": { "seen": 1 }, "delete": [] }))
        );
    }

    let failed = (tool.execute)(execution("throw new Error('boom')"))
        .await
        .unwrap();
    assert_eq!(failed.is_error, Some(true));
    let failed_text = result_text(&failed);
    assert!(failed_text[0].starts_with("Script failed\n"));
    assert!(
        failed_text
            .iter()
            .any(|text| text.contains("Script error:"))
    );

    let rejected = (tool.execute)(execution("// @options: {\"timeout_ms\": 5}")).await;
    assert!(rejected.is_err());
}

#[tokio::test]
async fn codemode_registered_for_two_sessions_shares_the_host_worker_limiter() {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    let mut tools = Vec::new();
    let mut runners = Vec::new();
    for _ in 0..2 {
        let runner = runner();
        for extension in built_in_extensions_with(limiter.clone(), None) {
            let factory = extension.factory.clone();
            runner
                .register_extension(extension.name, move |api| factory(api))
                .unwrap();
        }
        runner.bind_core(CoreBindings::default()).await.unwrap();
        let registered = runner
            .get_all_registered_tools()
            .into_iter()
            .find(|tool| tool.definition.name() == "codemode")
            .unwrap();
        tools.push(runner.wrap_registered_tool(&registered));
        runners.push(runner);
    }
    for _ in 0..2 {
        assert_eq!(
            limiter
                .reserve(None, std::time::Duration::from_secs(1), 2)
                .await,
            Admission::Reserved
        );
    }
    for tool in &tools {
        let blocked = (tool.execute)(execution("// @options: {\"timeout_ms\": 50}\nreturn 1"))
            .await
            .unwrap();
        assert_eq!(blocked.is_error, Some(true));
        assert!(
            result_text(&blocked)
                .iter()
                .any(|text| text.contains("while waiting for a free codemode worker"))
        );
    }
    limiter.release();
    limiter.release();
}

#[tokio::test]
async fn codemode_reports_a_store_write_the_session_could_not_record() {
    let runner = runner();
    load_built_ins(&runner);
    runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                append_entry: Some(Arc::new(|_| Err("disk full".to_owned()))),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let registered = runner
        .get_all_registered_tools()
        .into_iter()
        .find(|tool| tool.definition.name() == "codemode")
        .unwrap();
    let tool = runner.wrap_registered_tool(&registered);
    let error = (tool.execute)(execution("store('seen', 1); return 1"))
        .await
        .expect_err("store write failure");
    assert!(error.to_string().contains("disk full"), "{error}");
}

#[tokio::test]
async fn codemode_tool_names_the_installed_docs_file_by_absolute_path() {
    let runner = runner();
    for extension in built_in_extensions_with(
        Arc::new(CodemodeWorkerLimiter::new()),
        Some("/opt/pixy/docs/codemode.md".to_owned()),
    ) {
        let factory = extension.factory.clone();
        runner
            .register_extension(extension.name, move |api| factory(api))
            .unwrap();
    }
    let registered = runner
        .get_all_registered_tools()
        .into_iter()
        .find(|tool| tool.definition.name() == "codemode")
        .unwrap();
    let description = &registered.definition.declaration.description;
    assert!(description.contains("Read /opt/pixy/docs/codemode.md first."));
    assert!(!description.contains(" docs/codemode.md"));
}
