use std::{fs, path::PathBuf, sync::Arc};

use futures::FutureExt;
use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_core::core::{
    extensions::{
        ExecRequest, ExecResult, ExtensionActions, ExtensionFuture, ExtensionRunner,
        ExtensionUIContext, LoadedExtensionPaths, NotificationLevel, UiRequest, UiResponse,
        UiUpdate, load_extensions,
    },
    session_environment::SessionEnvironment,
};
use serde_json::Value;
use tempfile::TempDir;

pub struct Plugins {
    root: TempDir,
}

impl Plugins {
    pub fn new() -> Self {
        let root = TempDir::new().unwrap();
        fs::create_dir_all(root.path().join("project")).unwrap();
        fs::create_dir_all(root.path().join("plugins")).unwrap();
        Self { root }
    }

    pub fn cwd(&self) -> PathBuf {
        self.root.path().canonicalize().unwrap().join("project")
    }

    pub fn environment(&self) -> SessionEnvironment {
        crate::host_support::host_session_environment(self.cwd(), self.root.path())
    }

    pub fn dir(&self) -> PathBuf {
        self.root.path().join("plugins")
    }

    pub fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.dir().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, source).unwrap();
        path
    }

    pub fn try_load(&self, sources: &[&str]) -> LoadedExtensionPaths {
        let paths: Vec<PathBuf> = sources
            .iter()
            .enumerate()
            .map(|(index, source)| self.write(&format!("e{index}.ts"), source))
            .collect();
        self.try_load_paths(&paths)
    }

    pub fn try_load_paths(&self, paths: &[PathBuf]) -> LoadedExtensionPaths {
        load_extensions(paths, &self.cwd(), &self.environment())
    }

    pub fn load(&self, sources: &[&str]) -> Arc<ExtensionRunner> {
        let result = self.try_load(sources);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        result.runner
    }

    pub fn load_paths(&self, paths: &[PathBuf]) -> Arc<ExtensionRunner> {
        let result = self.try_load_paths(paths);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        result.runner
    }
}

pub fn exec_result(stdout: &str, stderr: &str, code: i32) -> ExecResult {
    ExecResult {
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        code,
        killed: false,
        truncated: false,
    }
}

pub type ExecLog = Arc<Mutex<Vec<(String, Vec<String>)>>>;

pub fn scripted_exec(
    respond: impl Fn(&str, &[String]) -> ExecResult + Send + Sync + 'static,
) -> (ExtensionActions, ExecLog) {
    let log: ExecLog = Arc::default();
    let record = log.clone();
    let actions = ExtensionActions {
        exec: Some(Arc::new(move |request: ExecRequest| {
            record
                .lock()
                .push((request.command.clone(), request.args.clone()));
            let result = respond(&request.command, &request.args);
            async move { Ok(result) }.boxed()
        })),
        ..Default::default()
    };
    (actions, log)
}

#[derive(Default)]
pub struct RecordingUi {
    pub notes: Mutex<Vec<(String, Option<NotificationLevel>)>>,
    pub statuses: Mutex<Vec<(String, Option<String>)>>,
    pub widgets: Mutex<Vec<String>>,
    pub prompts: Mutex<Vec<String>>,
    pub answers: Mutex<Vec<UiResponse>>,
}

impl RecordingUi {
    pub fn answering(answers: Vec<UiResponse>) -> Arc<Self> {
        let ui = Self::default();
        *ui.answers.lock() = answers.into_iter().rev().collect();
        Arc::new(ui)
    }
}

impl ExtensionUIContext for RecordingUi {
    fn notify(&self, message: &str, level: Option<NotificationLevel>) {
        self.notes.lock().push((message.to_owned(), level));
    }

    fn update(&self, update: UiUpdate) {
        match update {
            UiUpdate::Status { key, text } => self.statuses.lock().push((key, text)),
            UiUpdate::Widget { key, .. } => self.widgets.lock().push(key),
            _ => {}
        }
    }

    fn prompt(&self, request: UiRequest) -> ExtensionFuture<'_, UiResponse> {
        let title = match &request {
            UiRequest::Select { title, .. }
            | UiRequest::Confirm { title, .. }
            | UiRequest::Input { title, .. }
            | UiRequest::Editor { title, .. } => title.clone(),
            _ => String::new(),
        };
        self.prompts.lock().push(title);
        let answer = self.answers.lock().pop().unwrap_or(UiResponse::None);
        async move { Ok(answer) }.boxed()
    }
}

pub async fn run_tool(runner: &ExtensionRunner, name: &str, args: Value) -> Result<Value, String> {
    let tool = runner
        .get_tool_definition(name)
        .unwrap_or_else(|| panic!("tool {name} is not registered"));
    let execution = ToolExecution {
        tool_call_id: "call-1".into(),
        args,
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let ctx = runner.create_tool_context("call-1", None);
    let outcome = (tool.execute)((execution, ctx)).await?;
    Ok(serde_json::to_value(&outcome).unwrap())
}

pub async fn tool_details(runner: &ExtensionRunner, name: &str, args: Value) -> Value {
    let outcome = run_tool(runner, name, args).await.unwrap();
    outcome["details"].clone()
}
