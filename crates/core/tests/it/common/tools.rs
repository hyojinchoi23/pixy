use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_agent::types::{AgentTool, AgentToolResult, ToolExecution};
use pixy_ai::types::{InputContent, Model, StreamError};
use pixy_core::core::{
    extensions::{
        ExtensionRunner, RegisteredTool,
        types::{CoreBindings, ExtensionContextActions, ToolDefinition},
    },
    session_environment::SessionEnvironment,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub struct ToolHarness {
    runner: ExtensionRunner,
}

impl ToolHarness {
    pub fn new(cwd: &Path) -> Self {
        Self {
            runner: ExtensionRunner::new(SessionEnvironment::new(cwd, "/home/user", |_| None)),
        }
    }

    pub fn with_environment(environment: SessionEnvironment) -> Self {
        Self {
            runner: ExtensionRunner::new(environment),
        }
    }

    pub async fn bind_model(&self, model: Arc<Model>) {
        self.runner
            .bind_core(CoreBindings {
                context: ExtensionContextActions {
                    get_model: Some(Arc::new(move || Some(model.clone()))),
                    ..ExtensionContextActions::default()
                },
                ..CoreBindings::default()
            })
            .await
            .unwrap();
    }

    pub fn tool(&self, definition: ToolDefinition) -> AgentTool {
        self.runner.wrap_registered_tool(&RegisteredTool {
            definition: Arc::new(definition),
            extension_path: PathBuf::from("test"),
        })
    }
}

pub async fn run_tool(
    tool: &AgentTool,
    args: Value,
    signal: Option<CancellationToken>,
) -> Result<AgentToolResult, StreamError> {
    (tool.execute)(ToolExecution {
        tool_call_id: "test-call".to_owned(),
        args,
        signal,
        on_update: Arc::new(|_| {}),
    })
    .await
}

pub async fn run_tool_error(tool: &AgentTool, args: Value) -> String {
    match run_tool(tool, args, None).await {
        Ok(result) => panic!("expected an error, got {result:?}"),
        Err(error) => error.to_string(),
    }
}

pub fn text_output(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|content| match content {
            InputContent::Text(text) => Some(text.text.as_str()),
            InputContent::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
