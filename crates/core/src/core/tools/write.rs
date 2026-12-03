use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::{ConstrainedSampling, InputContent};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::file_mutation_queue::FileMutationQueue;
use super::path_utils::{FileError, FileFuture, resolve_to_cwd};
use super::{SystemPromptContribution, strict_sampling};
use super::{declared_tool, set_constrained_sampling};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};

pub const WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Create or overwrite files",
        guidelines: &["Use write only for new files or complete rewrites."],
    };

pub trait WriteOperations: Send + Sync {
    fn write_file<'a>(&'a self, path: &'a Path, content: &'a str) -> FileFuture<'a, ()>;
    fn mkdir<'a>(&'a self, dir: &'a Path) -> FileFuture<'a, ()>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalWriteOperations;

impl WriteOperations for LocalWriteOperations {
    fn write_file<'a>(&'a self, path: &'a Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            tokio::fs::write(path, content)
                .await
                .map_err(|error| FileError::from_io(&error, "open", path))
        })
    }

    fn mkdir<'a>(&'a self, dir: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async move {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|error| FileError::from_io(&error, "mkdir", dir))
        })
    }
}

#[derive(Clone, Default)]
pub struct WriteToolOptions {
    pub operations: Option<Arc<dyn WriteOperations>>,
    pub file_mutation_queue: Option<FileMutationQueue>,
}

impl fmt::Debug for WriteToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WriteToolOptions")
            .field("operations", &self.operations.is_some())
            .field("file_mutation_queue", &self.file_mutation_queue)
            .finish()
    }
}

fn is_aborted(signal: Option<&CancellationToken>) -> bool {
    signal.is_some_and(CancellationToken::is_cancelled)
}

fn throw_if_aborted(signal: Option<&CancellationToken>) -> Result<(), String> {
    if is_aborted(signal) {
        Err("Operation aborted".to_owned())
    } else {
        Ok(())
    }
}

pub async fn execute_write(
    operations: &dyn WriteOperations,
    queue: &FileMutationQueue,
    input: &Value,
    cwd: &Path,
    home_dir: &Path,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or("Write tool input is invalid. path must be a string.")?;
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .ok_or("Write tool input is invalid. content must be a string.")?;
    let absolute_path = resolve_to_cwd(path, cwd, home_dir).map_err(|error| error.to_string())?;
    let dir: PathBuf = absolute_path
        .parent()
        .map_or_else(|| absolute_path.clone(), Path::to_path_buf);
    queue
        .run(&absolute_path, async {
            throw_if_aborted(signal)?;
            operations
                .mkdir(&dir)
                .await
                .map_err(|error| error.message)?;
            throw_if_aborted(signal)?;
            operations
                .write_file(&absolute_path, content)
                .await
                .map_err(|error| error.message)?;
            throw_if_aborted(signal)?;
            Ok::<_, String>(AgentToolResult {
                content: Some(vec![InputContent::Text(
                    format!("Successfully wrote to {path}").as_str().into(),
                )]),
                ..AgentToolResult::default()
            })
        })
        .await
        .map_err(|error| FileError::from_io(&error, "realpath", &absolute_path).message)?
}

pub fn create_write_tool_definition(options: Option<&WriteToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn WriteOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalWriteOperations));
    let queue = options
        .and_then(|options| options.file_mutation_queue.clone())
        .unwrap_or_default();
    let mut definition = declared_tool(
        "write",
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. Automatically creates parent directories.",
        json!({
            "type": "object",
            "required": ["path", "content"],
            "properties": {
                "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
                "content": {"type": "string", "description": "Content to write to the file"}
            }
        }),
    );
    definition.options.prompt_snippet =
        Some(WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
    definition.options.prompt_guidelines = WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION.guidelines_vec();
    set_constrained_sampling(
        &mut definition,
        ConstrainedSampling::Config(strict_sampling()),
    );
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let operations = operations.clone();
            let queue = queue.clone();
            Box::pin(async move {
                let cwd = context.session.cwd()?;
                let home_dir = context.session.home_dir()?;
                execute_write(
                    operations.as_ref(),
                    &queue,
                    &execution.args,
                    &cwd,
                    &home_dir,
                    execution.signal.as_ref(),
                )
                .await
            })
        },
    );
    definition
}
