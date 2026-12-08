use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::AgentTool;
use pixy_ai::{
    providers::faux::{FauxResponseStep, faux_assistant_message},
    types::InputContent,
    utils::transcript::get_current_tools,
};
use pixy_core::{
    cli::args::parse_args,
    core::{
        agent_session::{ExtensionBindings, PromptOptions},
        extensions::{AskAnswer, AskQuestion, ExtensionFuture, ExtensionMode, ExtensionUIContext},
        sdk::{ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::SettingsManager,
    },
    extensions::built_in_extensions_with,
};
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{
    agent_session_compaction::settings,
    session_support::{Harness, HarnessOptions, create_harness},
    tool_support::{run_tool, run_tool_error, text_output},
};

#[derive(Default)]
struct AskUi {
    answers: Option<Vec<AskAnswer>>,
    requests: Mutex<Vec<(Vec<AskQuestion>, Option<CancellationToken>)>>,
    opened: Option<Notify>,
}

impl ExtensionUIContext for AskUi {
    fn ask(
        &self,
        questions: Vec<AskQuestion>,
        signal: Option<CancellationToken>,
    ) -> ExtensionFuture<'_, Option<Vec<AskAnswer>>> {
        Box::pin(async move {
            self.requests.lock().push((questions, signal.clone()));
            if let Some(opened) = &self.opened {
                opened.notify_one();
                signal.as_ref().unwrap().cancelled().await;
            }
            Ok(self.answers.clone())
        })
    }
}

async fn setup(tool_mode: &str, options: HarnessOptions) -> Harness {
    create_harness(HarnessOptions {
        settings: Some(settings(json!({"toolMode": tool_mode}))),
        uses_default_tools: true,
        builtin_extension_factories: built_in_extensions_with(Default::default(), None)
            .into_iter()
            .map(|extension| (extension.name.to_owned(), extension.factory))
            .collect(),
        ..options
    })
    .await
}

async fn bind(harness: &Harness, mode: ExtensionMode, ui: Option<Arc<AskUi>>) {
    harness
        .session
        .bind_extensions(ExtensionBindings {
            mode: Some(mode),
            ui_context: ui.map(|ui| ui as Arc<dyn ExtensionUIContext>),
            ..Default::default()
        })
        .await;
}

async fn assert_declaration(harness: &Harness, expected: bool) {
    let declared = Arc::new(Mutex::new(None));
    let seen = declared.clone();
    harness.set_responses(vec![FauxResponseStep::Factory(Arc::new(move |request| {
        let seen = seen.clone();
        async move {
            let tools = get_current_tools(request.context.messages.iter());
            *seen.lock() = Some(tools.iter().any(|tool| tool.name == "ask"));
            Ok(faux_assistant_message("ok", Default::default()))
        }
        .boxed()
    }))]);
    harness
        .session
        .prompt("first", PromptOptions::default())
        .await
        .unwrap();
    assert_eq!(*declared.lock(), Some(expected));
}

async fn ask_tool(ui: Arc<AskUi>) -> (Harness, Arc<AgentTool>) {
    let harness = setup("direct", HarnessOptions::default()).await;
    bind(&harness, ExtensionMode::Rpc, Some(ui)).await;
    let tool = harness
        .session
        .state()
        .tools
        .into_iter()
        .find(|tool| tool.declaration().name == "ask")
        .expect("ask must be active in a UI session");
    (harness, tool)
}

#[tokio::test]
async fn declares_ask_in_every_tool_mode_with_tui_or_rpc_ui() {
    for tool_mode in ["shell", "codemode", "direct"] {
        for mode in [ExtensionMode::Tui, ExtensionMode::Rpc] {
            let harness = setup(tool_mode, HarnessOptions::default()).await;
            bind(&harness, mode, Some(Arc::default())).await;
            assert_declaration(&harness, true).await;
        }
    }
}

#[tokio::test]
async fn keeps_ask_inactive_without_an_answering_ui() {
    for (mode, ui) in [
        (ExtensionMode::Print, None),
        (ExtensionMode::Json, None),
        (ExtensionMode::Rpc, None),
        (ExtensionMode::Tui, None),
        (ExtensionMode::Print, Some(Arc::default())),
        (ExtensionMode::Json, Some(Arc::default())),
    ] {
        let harness = setup(
            "direct",
            HarnessOptions {
                allowed_tool_names: Some(vec!["ask".into()]),
                ..Default::default()
            },
        )
        .await;
        bind(&harness, mode, ui).await;
        assert_declaration(&harness, false).await;
        assert!(harness.session.get_active_tool_names().is_empty());
    }
}

#[tokio::test]
async fn updates_ask_when_the_bound_mode_stops_accepting_answers() {
    let harness = setup("shell", HarnessOptions::default()).await;
    bind(&harness, ExtensionMode::Rpc, Some(Arc::default())).await;
    assert_declaration(&harness, true).await;
    bind(&harness, ExtensionMode::Print, None).await;
    assert_declaration(&harness, false).await;
    assert!(
        !harness
            .session
            .get_active_tool_names()
            .iter()
            .any(|name| name == "ask")
    );
}

#[tokio::test]
async fn applies_tool_allowlists_and_exclusions_to_default_active_ask() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let settings = SettingsManager::in_memory(&environment, Default::default(), Default::default());
    for (args, expected) in [
        (&["--tools", "ask"][..], true),
        (&["--tools", "read"][..], false),
        (&["--exclude-tools", "ask"][..], false),
        (&["--tools", "ask", "--exclude-tools", "ask"][..], false),
    ] {
        let args = parse_args(args);
        let selection = resolve_tool_selection(
            &settings,
            &ToolSelectionOptions {
                tools: args.tools,
                exclude_tools: args.exclude_tools,
                ..Default::default()
            },
        )
        .unwrap();
        let harness = setup(
            "shell",
            HarnessOptions {
                initial_active_tool_names: Some(selection.initial_active_tool_names),
                allowed_tool_names: selection.allowed_tool_names,
                excluded_tool_names: selection.excluded_tool_names,
                ..Default::default()
            },
        )
        .await;
        bind(&harness, ExtensionMode::Rpc, Some(Arc::default())).await;
        assert_declaration(&harness, expected).await;
        assert_eq!(
            harness
                .session
                .get_active_tool_names()
                .iter()
                .any(|name| name == "ask"),
            expected
        );
    }
}

#[tokio::test]
async fn rejects_invalid_questions_before_calling_the_ui() {
    let ui = Arc::new(AskUi::default());
    let (_harness, tool) = ask_tool(ui.clone()).await;
    for (questions, problem) in [
        (json!([]), "questions must not be empty"),
        (
            json!([{"question": " \t"}]),
            "questions[0].question must not be blank",
        ),
        (
            json!([{"question": "Which?", "options": [{"label": "\n"}]}]),
            "questions[0].options[0].label must not be blank",
        ),
        (
            json!([{"question": "Which?", "options": [
                {"label": "First", "recommended": true},
                {"label": "Second", "recommended": true}
            ]}]),
            "questions[0] has more than one recommended option",
        ),
    ] {
        let error = run_tool_error(&tool, json!({"questions": questions})).await;
        assert!(error.contains(problem), "{error}");
    }
    assert!(ui.requests.lock().is_empty());
}

#[tokio::test]
async fn reports_answers_in_question_order_with_original_question_details() {
    let questions = json!([
        {"question": "Which targets?", "multiple": true, "options": [
            {"label": "macOS", "recommended": true, "description": "Local"},
            {"label": "Linux", "recommended": false}
        ]},
        {"question": "Which branch?", "options": [], "multiple": false}
    ]);
    let answers = json!([
        {"picked": [1, 0], "text": "With debug symbols"},
        {"picked": [], "text": "release"}
    ]);
    let ui = Arc::new(AskUi {
        answers: Some(serde_json::from_value(answers.clone()).unwrap()),
        ..Default::default()
    });
    let (_harness, tool) = ask_tool(ui.clone()).await;
    let signal = CancellationToken::new();
    let result = run_tool(&tool, json!({"questions": questions}), Some(signal.clone()))
        .await
        .unwrap();

    let blocks: Vec<_> = result
        .content
        .as_ref()
        .unwrap()
        .iter()
        .map(|block| match block {
            InputContent::Text(text) => text.text.as_str(),
            _ => panic!("expected text blocks"),
        })
        .collect();
    let [targets, branch] = blocks.as_slice() else {
        panic!("expected one block per question");
    };
    assert!(targets.contains("Which targets?") && targets.contains("Linux, macOS"));
    assert!(targets.contains("With debug symbols"));
    assert!(branch.contains("Which branch?") && branch.contains("release"));
    assert_eq!(
        result.details,
        Some(json!({"questions": questions, "answers": answers}))
    );
    let requests = ui.requests.lock();
    let [(received_questions, received_signal)] = requests.as_slice() else {
        panic!("expected one question batch");
    };
    assert_eq!(
        *received_questions,
        serde_json::from_value::<Vec<AskQuestion>>(questions).unwrap()
    );
    signal.cancel();
    assert!(received_signal.as_ref().unwrap().is_cancelled());
}

#[tokio::test]
async fn reports_an_explicit_decline_as_deferral() {
    let questions = json!([{"question": "Which branch?"}]);
    let (_harness, tool) = ask_tool(Arc::default()).await;
    let result = run_tool(
        &tool,
        json!({"questions": questions}),
        Some(CancellationToken::new()),
    )
    .await
    .unwrap();
    assert!(!text_output(&result).is_empty());
    assert_eq!(
        result.details,
        Some(json!({"questions": questions, "cancelled": true}))
    );
}

#[tokio::test]
async fn aborts_an_open_ask_even_if_the_ui_returns_an_answer() {
    let ui = Arc::new(AskUi {
        opened: Some(Notify::new()),
        answers: Some(vec![AskAnswer {
            picked: vec![],
            text: Some("release".into()),
        }]),
        ..Default::default()
    });
    let (_harness, tool) = ask_tool(ui.clone()).await;
    let signal = CancellationToken::new();
    let (result, ()) = tokio::join!(
        run_tool(
            &tool,
            json!({"questions": [{"question": "Which branch?"}]}),
            Some(signal.clone()),
        ),
        async {
            ui.opened.as_ref().unwrap().notified().await;
            signal.cancel();
        }
    );
    assert_eq!(result.unwrap_err().message, "Operation aborted");
}
