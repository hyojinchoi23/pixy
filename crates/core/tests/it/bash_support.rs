use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures::future::BoxFuture;
use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::InputContent;
use pixy_core::{
    core::{
        extensions::{runner::ExtensionRunner, types::ToolDefinition},
        session_environment::SessionEnvironment,
        tools::bash::{BashExecError, BashOperations, ExecOptions, ExecOutcome},
    },
    utils::{
        output_files::{OutputFileSystem, OutputFileWriter},
        paths::canonicalize_path,
    },
};
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub fn environment(cwd: &Path, temp: &Path) -> SessionEnvironment {
    let temp = temp.to_string_lossy().into_owned();
    let home = temp.clone();
    let mut vars = crate::host_support::host_env_vars();
    vars.retain(|(name, _)| !name.starts_with("CARGO"));
    let vars = crate::host_support::override_vars(
        vars,
        &[("TMPDIR", &temp), ("TEMP", &temp), ("TMP", &temp)],
    );
    crate::host_support::environment_from(cwd, home, vars)
}

pub struct Sandbox {
    pub temp: TempDir,
    pub cwd: PathBuf,
}

impl Sandbox {
    pub fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let cwd = canonicalize_path(temp.path()).join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        Self { temp, cwd }
    }

    pub fn environment(&self) -> SessionEnvironment {
        environment(&self.cwd, self.temp.path())
    }

    pub fn runner(&self) -> ExtensionRunner {
        ExtensionRunner::new(self.environment())
    }
}

pub struct Run {
    pub result: Result<AgentToolResult, String>,
    pub updates: Vec<AgentToolResult>,
}

impl Run {
    pub fn ok(&self) -> &AgentToolResult {
        match &self.result {
            Ok(result) => result,
            Err(error) => panic!("tool failed: {error}"),
        }
    }

    pub fn error(&self) -> &str {
        match &self.result {
            Ok(_) => panic!("tool succeeded"),
            Err(error) => error,
        }
    }
}

pub fn text_of(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn run_tool(
    definition: &ToolDefinition,
    runner: &ExtensionRunner,
    args: Value,
    signal: Option<CancellationToken>,
) -> Run {
    let updates = Arc::new(Mutex::new(Vec::new()));
    let sink = updates.clone();
    let ctx = runner.create_tool_context("test-call", signal.clone());
    let execution = ToolExecution {
        tool_call_id: "test-call".into(),
        args,
        signal,
        on_update: Arc::new(move |update| sink.lock().unwrap().push(update)),
    };
    let result = (definition.execute)((execution, ctx)).await;
    let updates = updates.lock().unwrap().clone();
    Run { result, updates }
}

pub type Script = Box<dyn Fn(ExecOptions) -> Result<ExecOutcome, BashExecError> + Send + Sync>;

pub fn scripted(script: Script) -> Arc<dyn BashOperations> {
    Arc::new(
        move |_command: String,
              _cwd: PathBuf,
              options: ExecOptions|
              -> BoxFuture<'static, Result<ExecOutcome, BashExecError>> {
            let result = script(options);
            Box::pin(async move { result })
        },
    )
}

pub fn printing(text: String, exit_code: i32) -> Arc<dyn BashOperations> {
    scripted(Box::new(move |options| {
        for chunk in text.as_bytes().chunks(65536) {
            (options.on_data)(chunk);
        }
        Ok(ExecOutcome {
            exit_code: Some(exit_code),
        })
    }))
}

pub fn numbers(count: usize) -> String {
    (1..=count).map(|n| format!("{n}\n")).collect()
}

pub struct FaultyFileSystem {
    pub created: Mutex<Vec<PathBuf>>,
}

struct WriteFails;

impl OutputFileWriter for WriteFails {
    fn write(&mut self, _data: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "ENOSPC: no space left on device, write",
        ))
    }

    fn close(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl FaultyFileSystem {
    pub fn new() -> Self {
        Self {
            created: Mutex::new(Vec::new()),
        }
    }
}

impl OutputFileSystem for FaultyFileSystem {
    fn create_new(&self, path: &Path) -> std::io::Result<Box<dyn OutputFileWriter>> {
        std::fs::write(path, "partial").unwrap();
        self.created.lock().unwrap().push(path.to_owned());
        Ok(Box::new(WriteFails))
    }

    fn remove(&self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}
