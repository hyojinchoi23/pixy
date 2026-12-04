use std::{fs, path::PathBuf, sync::Arc};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_core::core::{
    extensions::{
        AgentActivityOutcome, AgentEndEvent, BoundaryContextPreview, BoundaryProposal,
        CompactOptions, CoreBindings, CustomMessage, ExecResult, ExtensionActions,
        ExtensionContextActions, ExtensionMode, ExtensionRunner, InputEvent, InputEventResult,
        InputSource, MessageContent, MessageDelivery, SendMessageOptions, SendUserMessageOptions,
        StreamingBehavior, TurnEndEvent, UiResponse,
    },
    messages::AgentMessage,
};
use serde_json::{Value, json};

use crate::plugin_support::{
    ExecLog, Plugins, RecordingUi, exec_result, scripted_exec, tool_details,
};

const INPUT_TRANSFORM_STREAMING: &str =
    include_str!("../fixtures/plugins/input-transform-streaming.ts");
const TRIGGER_COMPACT: &str = include_str!("../fixtures/plugins/trigger-compact.ts");
const GIT_MERGE_AND_RESOLVE: &str = include_str!("../fixtures/plugins/git-merge-and-resolve.ts");

async fn bind_exec(runner: &ExtensionRunner, actions: ExtensionActions) {
    runner
        .bind_core(CoreBindings {
            actions,
            ..Default::default()
        })
        .await
        .unwrap();
}

fn input(text: &str, streaming_behavior: Option<StreamingBehavior>) -> InputEvent {
    InputEvent {
        text: text.to_owned(),
        images: None,
        source: InputSource::Interactive,
        streaming_behavior,
    }
}

struct StreamingGate {
    runner: Arc<ExtensionRunner>,
    log: ExecLog,
    _plugins: Plugins,
}

async fn streaming_gate(result: ExecResult) -> StreamingGate {
    let plugins = Plugins::new();
    let path = plugins.write("input-transform-streaming.ts", INPUT_TRANSFORM_STREAMING);
    let runner = plugins.load_paths(&[path]);
    let (actions, log) = scripted_exec(move |_command, _args| result.clone());
    bind_exec(&runner, actions).await;
    StreamingGate {
        runner,
        log,
        _plugins: plugins,
    }
}

const DIFF_OUTPUT: &str =
    " src/index.ts | 5 ++---\n 1 file changed, 2 insertions(+), 3 deletions(-)";

fn git_success() -> ExecResult {
    exec_result(DIFF_OUTPUT, "", 0)
}

#[tokio::test]
async fn skips_exec_during_steering() {
    let gate = streaming_gate(git_success()).await;

    let result = gate
        .runner
        .emit_input(input(
            "what changes did I make?",
            Some(StreamingBehavior::Steer),
        ))
        .await;

    assert!(matches!(result, InputEventResult::Continue));
    assert!(gate.log.lock().is_empty());
}

#[tokio::test]
async fn transforms_when_idle_and_text_matches_trigger() {
    let gate = streaming_gate(git_success()).await;

    let result = gate
        .runner
        .emit_input(input("review my changes", None))
        .await;

    assert_eq!(
        *gate.log.lock(),
        [(
            "git".to_owned(),
            vec!["diff".to_owned(), "--stat".to_owned()]
        )]
    );
    match result {
        InputEventResult::Transform { text, .. } => {
            assert!(text.contains("review my changes"));
            assert!(text.contains("src/index.ts"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn transforms_when_queued_as_follow_up() {
    let gate = streaming_gate(git_success()).await;

    let result = gate
        .runner
        .emit_input(input("show me the diff", Some(StreamingBehavior::FollowUp)))
        .await;

    assert!(!gate.log.lock().is_empty());
    assert!(matches!(result, InputEventResult::Transform { .. }));
}

#[tokio::test]
async fn continues_when_text_does_not_match_trigger() {
    let gate = streaming_gate(git_success()).await;

    let result = gate
        .runner
        .emit_input(input("explain this function", None))
        .await;

    assert!(matches!(result, InputEventResult::Continue));
    assert!(gate.log.lock().is_empty());
}

#[tokio::test]
async fn continues_when_git_diff_is_empty() {
    let gate = streaming_gate(exec_result("", "", 0)).await;

    let result = gate.runner.emit_input(input("any changes?", None)).await;

    assert!(matches!(result, InputEventResult::Continue));
}

#[tokio::test]
async fn continues_when_git_fails() {
    let gate = streaming_gate(exec_result("", "not a git repo", 128)).await;

    let result = gate
        .runner
        .emit_input(input("show modified files", None))
        .await;

    assert!(matches!(result, InputEventResult::Continue));
}

fn turn_end() -> TurnEndEvent {
    TurnEndEvent {
        turn_index: 0,
        message: AgentMessage::new(json!({
            "role": "assistant",
            "content": [],
            "timestamp": 0,
        })),
        tool_results: Vec::new(),
        message_entry_id: "entry-1".to_owned(),
        tool_result_entry_ids: Vec::new(),
        proposal: BoundaryProposal::default(),
        outcome: AgentActivityOutcome::Completed,
    }
}

#[tokio::test]
async fn only_auto_compacts_when_context_usage_crosses_the_threshold() {
    use pixy_core::core::extensions::ContextUsage;

    let plugins = Plugins::new();
    let path = plugins.write("trigger-compact.ts", TRIGGER_COMPACT);
    let runner = plugins.load_paths(&[path]);
    let tokens = Arc::new(Mutex::new(None::<u64>));
    let compactions = Arc::new(Mutex::new(0_usize));
    let (usage_tokens, compaction_count) = (tokens.clone(), compactions.clone());
    runner
        .bind_core(CoreBindings {
            context: ExtensionContextActions {
                get_context_usage: Some(Arc::new(move || {
                    Some(ContextUsage {
                        tokens: *usage_tokens.lock(),
                        context_window: 200_000,
                        percent: None,
                    })
                })),
                compact: Some(Arc::new(move |_options: CompactOptions| {
                    *compaction_count.lock() += 1;
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();

    for (usage, expected) in [(110_000, 0), (120_000, 0), (95_000, 0), (105_000, 1)] {
        *tokens.lock() = Some(usage);
        runner
            .emit_boundary(turn_end(), |_drafts| {
                async { Ok(BoundaryContextPreview::default()) }.boxed()
            })
            .await
            .unwrap();
        assert_eq!(*compactions.lock(), expected, "after {usage} tokens");
    }
}

struct MergeSetup {
    runner: Arc<ExtensionRunner>,
    log: ExecLog,
    messages: Arc<Mutex<Vec<(MessageContent, SendUserMessageOptions)>>>,
    cwd: PathBuf,
    _plugins: Plugins,
}

async fn merge_setup(results: Vec<(&str, ExecResult)>) -> MergeSetup {
    let plugins = Plugins::new();
    let path = plugins.write("git-merge-and-resolve.ts", GIT_MERGE_AND_RESOLVE);
    let runner = plugins.load_paths(&[path]);
    let table: Vec<(String, ExecResult)> = results
        .into_iter()
        .map(|(key, result)| (key.to_owned(), result))
        .collect();
    let (mut actions, log) = scripted_exec(move |command, args| {
        let key = std::iter::once(command)
            .chain(args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        table
            .iter()
            .find(|(candidate, _)| *candidate == key)
            .map_or_else(|| exec_result("", "error", 1), |(_, result)| result.clone())
    });
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sent = messages.clone();
    actions.send_user_message = Some(Arc::new(move |(content, options)| {
        sent.lock().push((content, options));
    }));
    bind_exec(&runner, actions).await;
    let ui = RecordingUi::answering(Vec::new());
    runner.set_ui_context(Some(ui), ExtensionMode::Tui);
    MergeSetup {
        runner,
        log,
        messages,
        cwd: plugins.cwd(),
        _plugins: plugins,
    }
}

impl MergeSetup {
    async fn trigger(&self) {
        self.runner
            .emit(AgentEndEvent {
                messages: Vec::new(),
            })
            .await;
    }

    fn message(&self, index: usize) -> (String, SendUserMessageOptions) {
        let sent = self.messages.lock();
        let (content, options) = &sent[index];
        match content {
            MessageContent::Text(text) => (text.clone(), *options),
            other => panic!("{other:?}"),
        }
    }

    fn ran(&self, command: &str, args: &[&str]) -> bool {
        self.log.lock().iter().any(|(name, given)| {
            name == command && given.iter().map(String::as_str).eq(args.iter().copied())
        })
    }
}

fn ok() -> ExecResult {
    exec_result("", "", 0)
}

fn fail() -> ExecResult {
    exec_result("", "error", 1)
}

fn with_upstream() -> Vec<(&'static str, ExecResult)> {
    vec![
        ("git rev-parse --git-dir", ok()),
        ("git rev-parse MERGE_HEAD", fail()),
        ("git status --porcelain", ok()),
        (
            "git rev-parse --abbrev-ref --symbolic-full-name @{u}",
            exec_result("origin/main\n", "", 0),
        ),
        ("git fetch origin", ok()),
    ]
}

fn override_result(
    mut table: Vec<(&'static str, ExecResult)>,
    key: &'static str,
    result: ExecResult,
) -> Vec<(&'static str, ExecResult)> {
    table.retain(|(candidate, _)| *candidate != key);
    table.push((key, result));
    table
}

#[tokio::test]
async fn skips_when_not_a_git_repository() {
    let setup = merge_setup(vec![("git rev-parse --git-dir", fail())]).await;

    setup.trigger().await;

    assert_eq!(setup.log.lock().len(), 1);
    assert!(setup.messages.lock().is_empty());
}

#[tokio::test]
async fn skips_when_no_upstream_is_configured() {
    let setup = merge_setup(vec![
        ("git rev-parse --git-dir", ok()),
        (
            "git rev-parse --abbrev-ref --symbolic-full-name @{u}",
            fail(),
        ),
    ])
    .await;

    setup.trigger().await;

    assert!(setup.messages.lock().is_empty());
}

#[tokio::test]
async fn re_sends_conflicts_when_in_an_unfinished_merge() {
    let setup = merge_setup(vec![
        ("git rev-parse --git-dir", ok()),
        ("git rev-parse MERGE_HEAD", ok()),
        (
            "git diff --name-only --diff-filter=U",
            exec_result("file.ts\n", "", 0),
        ),
    ])
    .await;
    let conflict = [
        "<<<<<<< HEAD",
        "ours",
        "=======",
        "theirs",
        ">>>>>>> origin/main",
    ]
    .join("\n");
    fs::write(setup.cwd.join("file.ts"), conflict).unwrap();

    setup.trigger().await;

    assert!(!setup.ran("git", &["fetch", "origin"]));
    assert_eq!(setup.messages.lock().len(), 1);
    assert!(setup.message(0).0.contains("file.ts:1-5"));
}

#[tokio::test]
async fn skips_when_working_tree_is_dirty_and_not_in_a_merge() {
    let setup = merge_setup(vec![
        ("git rev-parse --git-dir", ok()),
        ("git rev-parse MERGE_HEAD", fail()),
        (
            "git status --porcelain",
            exec_result(" M src/index.ts\n", "", 0),
        ),
    ])
    .await;

    setup.trigger().await;

    assert!(!setup.ran("git", &["fetch", "origin"]));
    assert!(setup.messages.lock().is_empty());
}

#[tokio::test]
async fn skips_when_fetch_fails() {
    let setup = merge_setup(override_result(with_upstream(), "git fetch origin", fail())).await;

    setup.trigger().await;

    assert!(setup.messages.lock().is_empty());
}

#[tokio::test]
async fn skips_when_merge_is_clean() {
    let mut table = with_upstream();
    table.push(("git merge --no-ff origin/main", ok()));
    let setup = merge_setup(table).await;

    setup.trigger().await;

    assert!(setup.messages.lock().is_empty());
}

#[tokio::test]
async fn sends_conflict_report_as_a_follow_up() {
    let mut table = with_upstream();
    table.push(("git merge --no-ff origin/main", exec_result("", "error", 1)));
    table.push((
        "git diff --name-only --diff-filter=U",
        exec_result("src/index.ts\n", "", 0),
    ));
    let setup = merge_setup(table).await;
    let conflict = [
        "line 1",
        "<<<<<<< HEAD",
        "our change",
        "=======",
        "their change",
        ">>>>>>> origin/main",
        "line 7",
        "<<<<<<< HEAD",
        "second conflict",
        "=======",
        "their second",
        ">>>>>>> origin/main",
    ]
    .join("\n");
    fs::create_dir_all(setup.cwd.join("src")).unwrap();
    fs::write(setup.cwd.join("src/index.ts"), conflict).unwrap();

    setup.trigger().await;

    assert_eq!(setup.messages.lock().len(), 1);
    let (message, options) = setup.message(0);
    assert!(message.contains("src/index.ts:2-6 (ours 3, theirs 5)"));
    assert!(message.contains("src/index.ts:8-12 (ours 9, theirs 11)"));
    assert_eq!(options.deliver_as, Some(StreamingBehavior::FollowUp));
    assert_eq!(options.expand_prompt_templates, None);
}

#[tokio::test]
async fn handles_empty_ours_or_theirs_sections() {
    let mut table = with_upstream();
    table.push(("git merge --no-ff origin/main", exec_result("", "error", 1)));
    table.push((
        "git diff --name-only --diff-filter=U",
        exec_result("empty-ours.ts\n", "", 0),
    ));
    let setup = merge_setup(table).await;
    let conflict = [
        "<<<<<<< HEAD",
        "=======",
        "only theirs",
        ">>>>>>> origin/main",
    ]
    .join("\n");
    fs::write(setup.cwd.join("empty-ours.ts"), conflict).unwrap();

    setup.trigger().await;

    assert_eq!(setup.messages.lock().len(), 1);
    assert!(
        setup
            .message(0)
            .0
            .contains("empty-ours.ts:1-4 (ours empty, theirs 3)")
    );
}

#[tokio::test]
async fn skips_message_when_merge_fails_but_no_conflict_markers_found() {
    let mut table = with_upstream();
    table.push(("git merge --no-ff origin/main", exec_result("", "error", 1)));
    table.push(("git diff --name-only --diff-filter=U", ok()));
    let setup = merge_setup(table).await;

    setup.trigger().await;

    assert!(setup.messages.lock().is_empty());
}

const PLAN_MODE_INDEX: &str = include_str!("../fixtures/plugins/plan-mode/index.ts");
const PLAN_MODE_UTILS: &str = include_str!("../fixtures/plugins/plan-mode/utils.ts");

struct PlanMode {
    runner: Arc<ExtensionRunner>,
    tools: Arc<Mutex<Vec<String>>>,
    set_calls: Arc<Mutex<Vec<Vec<String>>>>,
    messages: Arc<Mutex<Vec<(CustomMessage, SendMessageOptions)>>>,
    user_messages: Arc<Mutex<Vec<(MessageContent, SendUserMessageOptions)>>>,
    ui: Arc<RecordingUi>,
    _plugins: Plugins,
}

async fn plan_mode(active_tools: &[&str], answers: Vec<UiResponse>) -> PlanMode {
    let plugins = Plugins::new();
    plugins.write("plan-mode/utils.ts", PLAN_MODE_UTILS);
    let entry = plugins.write("plan-mode/index.ts", PLAN_MODE_INDEX);
    let runner = plugins.load_paths(&[entry]);
    let tools = Arc::new(Mutex::new(
        active_tools
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>(),
    ));
    let set_calls = Arc::new(Mutex::new(Vec::new()));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let user_messages = Arc::new(Mutex::new(Vec::new()));
    let (read_tools, write_tools, record_calls) = (tools.clone(), tools.clone(), set_calls.clone());
    let (sent, sent_user) = (messages.clone(), user_messages.clone());
    let actions = ExtensionActions {
        get_active_tools: Some(Arc::new(move || read_tools.lock().clone())),
        set_active_tools: Some(Arc::new(move |names: Vec<String>| {
            record_calls.lock().push(names.clone());
            *write_tools.lock() = names;
        })),
        send_message: Some(Arc::new(move |entry| sent.lock().push(entry))),
        send_user_message: Some(Arc::new(move |entry| sent_user.lock().push(entry))),
        append_entry: Some(Arc::new(|_| Ok(()))),
        ..Default::default()
    };
    bind_exec(&runner, actions).await;
    let ui = RecordingUi::answering(answers);
    runner.set_ui_context(Some(ui.clone()), ExtensionMode::Tui);
    PlanMode {
        runner,
        tools,
        set_calls,
        messages,
        user_messages,
        ui,
        _plugins: plugins,
    }
}

impl PlanMode {
    async fn command(&self, name: &str) {
        let command = self.runner.get_command(name).unwrap();
        (command.command.options.handler)((String::new(), self.runner.create_command_context()))
            .await
            .unwrap();
    }

    async fn agent_end(&self, text: &str) {
        let message = AgentMessage::new(json!({
            "role": "assistant",
            "content": [{ "type": "text", "text": text }],
            "api": "anthropic-messages",
            "provider": "anthropic",
            "model": "mock",
            "usage": {
                "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 },
            },
            "stopReason": "stop",
            "timestamp": 0,
        }));
        self.runner
            .emit(AgentEndEvent {
                messages: vec![message],
            })
            .await;
    }

    fn active(&self) -> Vec<String> {
        self.tools.lock().clone()
    }
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn preserves_custom_active_tools_while_toggling_plan_mode() {
    let plan = plan_mode(&["read", "bash", "edit", "write", "echo_tool"], Vec::new()).await;

    plan.command("plan").await;

    let planned = names(&[
        "read",
        "bash",
        "echo_tool",
        "grep",
        "find",
        "ls",
        "questionnaire",
    ]);
    assert_eq!(plan.active(), planned);
    assert_eq!(plan.set_calls.lock().last(), Some(&planned));

    plan.command("plan").await;

    let restored = names(&["read", "bash", "edit", "write", "echo_tool"]);
    assert_eq!(plan.active(), restored);
    assert_eq!(plan.set_calls.lock().last(), Some(&restored));
}

#[tokio::test]
async fn does_not_prompt_when_the_assistant_response_contains_no_plan() {
    let plan = plan_mode(&["read", "bash", "edit", "write"], Vec::new()).await;

    plan.command("plan").await;
    plan.agent_end("This file defines the command-line argument parser.")
        .await;

    assert!(plan.ui.prompts.lock().is_empty());
    assert!(plan.messages.lock().is_empty());
}

#[tokio::test]
async fn queues_plan_refinement_as_a_follow_up_user_message() {
    let plan = plan_mode(
        &["read", "bash", "edit", "write"],
        vec![
            UiResponse::Text("Refine the plan".to_owned()),
            UiResponse::Text("Add a regression test.".to_owned()),
        ],
    )
    .await;

    plan.command("plan").await;
    plan.agent_end("Plan:\n1. Inspect the current implementation\n2. Add a regression test")
        .await;

    let sent = plan.user_messages.lock();
    assert_eq!(sent.len(), 1);
    match &sent[0].0 {
        MessageContent::Text(text) => assert_eq!(text, "Add a regression test."),
        other => panic!("{other:?}"),
    }
    assert_eq!(sent[0].1.deliver_as, Some(StreamingBehavior::FollowUp));
}

#[tokio::test]
async fn queues_plan_execution_as_a_follow_up_custom_message() {
    let plan = plan_mode(
        &["read", "bash", "edit", "write", "echo_tool"],
        vec![UiResponse::Text(
            "Execute the plan (track progress)".to_owned(),
        )],
    )
    .await;

    plan.command("plan").await;
    plan.agent_end("Plan:\n1. Inspect the current implementation\n2. Add a regression test")
        .await;

    assert_eq!(
        plan.active(),
        names(&["read", "bash", "edit", "write", "echo_tool"])
    );
    let sent = plan.messages.lock();
    let execute = sent
        .iter()
        .find(|(message, _)| message.custom_type == "plan-mode-execute")
        .expect("plan-mode-execute message");
    assert_eq!(execute.1.trigger_turn, Some(true));
    assert_eq!(execute.1.deliver_as, Some(MessageDelivery::FollowUp));
}

const PLAN_UTILS_PROBE: &str = r#"
import {
  allStepsComplete,
  cleanStepText,
  extractDoneSteps,
  extractTodoItems,
  isSafeCommand,
  markCompletedSteps,
} from "./plan-mode/utils.ts";

const functions = {
  allStepsComplete,
  cleanStepText,
  extractDoneSteps,
  extractTodoItems,
  isSafeCommand,
  markCompletedSteps,
};

export default function (pixy) {
  pixy.registerTool({
    name: "utils",
    label: "utils",
    description: "plan mode helpers",
    parameters: { type: "object", properties: {} },
    execute: async (_id, params) => {
      const args = params.args;
      const result = functions[params.fn](...args);
      return { content: [], details: { result, args } };
    },
  });
}
"#;

struct PlanUtils {
    runner: Arc<ExtensionRunner>,
    _plugins: Plugins,
}

fn plan_utils() -> PlanUtils {
    let plugins = Plugins::new();
    plugins.write("plan-mode/utils.ts", PLAN_MODE_UTILS);
    let entry = plugins.write("plan-mode-utils.ts", PLAN_UTILS_PROBE);
    let runner = plugins.load_paths(&[entry]);
    PlanUtils {
        runner,
        _plugins: plugins,
    }
}

impl PlanUtils {
    async fn details(&self, function: &str, args: Value) -> Value {
        tool_details(
            &self.runner,
            "utils",
            json!({ "fn": function, "args": args }),
        )
        .await
    }

    async fn call(&self, function: &str, args: Value) -> Value {
        self.details(function, args).await["result"].clone()
    }

    async fn safe(&self, command: &str) -> bool {
        self.call("isSafeCommand", json!([command])).await == json!(true)
    }

    async fn clean(&self, text: &str) -> Value {
        self.call("cleanStepText", json!([text])).await
    }

    async fn items(&self, message: &str) -> Vec<Value> {
        self.call("extractTodoItems", json!([message]))
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    async fn done(&self, message: &str) -> Value {
        self.call("extractDoneSteps", json!([message])).await
    }
}

fn todo(step: u32, text: &str, completed: bool) -> Value {
    json!({ "step": step, "text": text, "completed": completed })
}

#[tokio::test]
async fn allows_basic_read_commands() {
    let utils = plan_utils();
    for command in [
        "ls -la",
        "cat file.txt",
        "head -n 10 file.txt",
        "tail -f log.txt",
        "grep pattern file",
        "find . -name '*.ts'",
    ] {
        assert!(utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn allows_git_read_commands() {
    let utils = plan_utils();
    for command in ["git status", "git log --oneline", "git diff", "git branch"] {
        assert!(utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn allows_npm_yarn_read_commands() {
    let utils = plan_utils();
    for command in ["npm list", "npm outdated", "yarn info react"] {
        assert!(utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn allows_other_safe_commands() {
    let utils = plan_utils();
    for command in ["pwd", "echo hello", "wc -l file.txt", "du -sh .", "df -h"] {
        assert!(utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_file_modification_commands() {
    let utils = plan_utils();
    for command in [
        "rm file.txt",
        "rm -rf dir",
        "mv old new",
        "cp src dst",
        "mkdir newdir",
        "touch newfile",
    ] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_git_write_commands() {
    let utils = plan_utils();
    for command in [
        "git add .",
        "git commit -m 'msg'",
        "git push",
        "git checkout main",
        "git reset --hard",
    ] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_package_manager_installs() {
    let utils = plan_utils();
    for command in [
        "npm install lodash",
        "yarn add react",
        "pip install requests",
        "brew install node",
    ] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_redirects() {
    let utils = plan_utils();
    for command in ["echo hello > file.txt", "cat foo >> bar", ">file.txt"] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_dangerous_commands() {
    let utils = plan_utils();
    for command in ["sudo rm -rf /", "kill -9 1234", "reboot"] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn blocks_editors() {
    let utils = plan_utils();
    for command in ["vim file.txt", "nano file.txt", "code ."] {
        assert!(!utils.safe(command).await, "{command}");
    }
}

#[tokio::test]
async fn requires_command_to_be_in_safe_list_not_just_non_destructive() {
    let utils = plan_utils();
    assert!(!utils.safe("unknown-command").await);
    assert!(!utils.safe("my-script.sh").await);
}

#[tokio::test]
async fn handles_commands_with_leading_whitespace() {
    let utils = plan_utils();
    assert!(utils.safe("  ls -la").await);
    assert!(!utils.safe("  rm file").await);
}

#[tokio::test]
async fn removes_markdown_bold_italic() {
    let utils = plan_utils();
    assert_eq!(utils.clean("**bold text**").await, json!("Bold text"));
    assert_eq!(utils.clean("*italic text*").await, json!("Italic text"));
}

#[tokio::test]
async fn removes_markdown_code() {
    let utils = plan_utils();
    assert_eq!(utils.clean("run `npm install`").await, json!("Npm install"));
    assert_eq!(
        utils.clean("check the `config.json` file").await,
        json!("Config.json file")
    );
}

#[tokio::test]
async fn removes_leading_action_words() {
    let utils = plan_utils();
    assert_eq!(utils.clean("Create the new file").await, json!("New file"));
    assert_eq!(utils.clean("Run the tests").await, json!("Tests"));
    assert_eq!(utils.clean("Check the status").await, json!("Status"));
}

#[tokio::test]
async fn capitalizes_first_letter() {
    let utils = plan_utils();
    assert_eq!(utils.clean("update config").await, json!("Config"));
}

#[tokio::test]
async fn keeps_full_text_truncation_moved_to_the_widget_display() {
    let utils = plan_utils();
    let long_text =
        "This is a very long step description that exceeds the maximum allowed length for display";
    assert_eq!(utils.clean(long_text).await, json!(long_text));
}

#[tokio::test]
async fn normalizes_whitespace() {
    let utils = plan_utils();
    assert_eq!(
        utils.clean("multiple   spaces   here").await,
        json!("Multiple spaces here")
    );
}

#[tokio::test]
async fn extracts_numbered_items_after_plan_header() {
    let utils = plan_utils();
    let items = utils
        .items(
            "Here's what we'll do:\n\nPlan:\n1. First step here\n2. Second step here\n3. Third step here",
        )
        .await;

    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["step"], 1);
    assert_eq!(items[0]["text"], "First step here");
    assert_eq!(items[0]["completed"], false);
}

#[tokio::test]
async fn handles_bold_plan_header() {
    let utils = plan_utils();
    assert_eq!(utils.items("**Plan:**\n1. Do something").await.len(), 1);
}

#[tokio::test]
async fn handles_parenthesis_style_numbering() {
    let utils = plan_utils();
    assert_eq!(
        utils
            .items("Plan:\n1) First item\n2) Second item")
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn returns_empty_array_without_plan_header() {
    let utils = plan_utils();
    assert!(
        utils
            .items("Here are some steps:\n1. First step\n2. Second step")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn filters_out_short_items() {
    let utils = plan_utils();
    let items = utils.items("Plan:\n1. OK\n2. This is a proper step").await;

    assert_eq!(items.len(), 1);
    assert!(items[0]["text"].as_str().unwrap().contains("proper"));
}

#[tokio::test]
async fn keeps_steps_that_start_with_backticks_code_file_steps() {
    let utils = plan_utils();
    let items = utils
        .items("Plan:\n1. `npm install`\n2. Run the build process")
        .await;

    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["text"], "Npm install");
}

#[tokio::test]
async fn extracts_only_the_last_plan_section_thinking_draft_plus_text_plan() {
    let utils = plan_utils();
    let items = utils
        .items(
            "Some reasoning...\nPlan:\n1. Draft one\n2. Draft two\nNow the answer.\nPlan:\n1. Print 1\n2. Print 2\n3. Print 3",
        )
        .await;

    let texts: Vec<&str> = items
        .iter()
        .map(|item| item["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["Print 1", "Print 2", "Print 3"]);
}

#[tokio::test]
async fn extracts_markdown_step_titles_fully() {
    let utils = plan_utils();
    let items = utils
        .items("Plan:\n1. **Explore** the repo structure\n2. `index.ts` — fix getTextContent")
        .await;

    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["text"], "Explore the repo structure");
    assert_eq!(items[1]["text"], "Index.ts — fix getTextContent");
}

#[tokio::test]
async fn extracts_single_done_marker() {
    let utils = plan_utils();
    assert_eq!(
        utils.done("I've completed the first step [DONE:1]").await,
        json!([1])
    );
}

#[tokio::test]
async fn extracts_multiple_done_markers() {
    let utils = plan_utils();
    assert_eq!(
        utils
            .done("Did steps [DONE:1] and [DONE:2] and [DONE:3]")
            .await,
        json!([1, 2, 3])
    );
}

#[tokio::test]
async fn handles_case_insensitivity() {
    let utils = plan_utils();
    assert_eq!(
        utils.done("[done:1] [DONE:2] [Done:3]").await,
        json!([1, 2, 3])
    );
}

#[tokio::test]
async fn extracts_done_marker_variants() {
    let utils = plan_utils();
    assert_eq!(
        utils
            .done("[DONE:1] [DONE: 2] [DONE3] [Done:4] Done: 5")
            .await,
        json!([1, 2, 3, 4, 5])
    );
}

#[tokio::test]
async fn extracts_prose_completion_phrasings() {
    let utils = plan_utils();
    assert_eq!(
        utils
            .done("Step 6 done, Step 7 is complete, Step 8 finished")
            .await,
        json!([6, 7, 8])
    );
}

#[tokio::test]
async fn does_not_match_negated_or_unfinished_phrasings() {
    let utils = plan_utils();
    assert_eq!(
        utils.done("Step 9 is not done, Step 10 incomplete").await,
        json!([])
    );
}

#[tokio::test]
async fn collapses_duplicate_markers() {
    let utils = plan_utils();
    assert_eq!(utils.done("[DONE:1] [DONE: 1]").await, json!([1]));
}

#[tokio::test]
async fn ignores_malformed_markers() {
    let utils = plan_utils();
    assert_eq!(utils.done("[DONE:abc] [DONE:] [DONE:1]").await, json!([1]));
}

#[tokio::test]
async fn marks_matching_items_as_completed() {
    let utils = plan_utils();
    let items = json!([
        todo(1, "First", false),
        todo(2, "Second", false),
        todo(3, "Third", false)
    ]);

    let details = utils
        .details("markCompletedSteps", json!(["[DONE:1] [DONE:3]", items]))
        .await;

    assert_eq!(details["result"], 2);
    let marked = &details["args"][1];
    assert_eq!(marked[0]["completed"], true);
    assert_eq!(marked[1]["completed"], false);
    assert_eq!(marked[2]["completed"], true);
}

#[tokio::test]
async fn returns_count_of_completed_items() {
    let utils = plan_utils();
    let items = json!([todo(1, "First", false)]);

    let first = utils
        .details("markCompletedSteps", json!(["[DONE:1]", items]))
        .await;
    assert_eq!(first["result"], 1);
    let second = utils
        .details(
            "markCompletedSteps",
            json!(["no markers", first["args"][1]]),
        )
        .await;
    assert_eq!(second["result"], 0);
}

#[tokio::test]
async fn ignores_markers_for_non_existent_steps() {
    let utils = plan_utils();
    let items = json!([todo(1, "First", false)]);

    let details = utils
        .details("markCompletedSteps", json!(["[DONE:99]", items]))
        .await;

    assert_eq!(details["result"], 0);
    assert_eq!(details["args"][1][0]["completed"], false);
}

#[tokio::test]
async fn marks_all_remaining_steps_for_whole_plan_completion_phrasings() {
    let utils = plan_utils();
    for (message, expected) in [
        ("All steps complete, wrapping up", true),
        ("Every step is finished", true),
        ("The plan is done", true),
        ("Step 1 complete, moving on", false),
    ] {
        assert_eq!(
            utils.call("allStepsComplete", json!([message])).await,
            json!(expected),
            "{message}"
        );
    }
}

#[tokio::test]
async fn doesnt_double_complete_already_completed_items() {
    let utils = plan_utils();
    let items = json!([todo(1, "First", true)]);

    let details = utils
        .details("markCompletedSteps", json!(["[DONE:1]", items]))
        .await;

    assert_eq!(details["args"][1][0]["completed"], true);
}
