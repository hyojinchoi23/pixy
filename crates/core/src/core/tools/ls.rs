use std::{fmt, path::Path, sync::Arc};

use futures::future::BoxFuture;
use pixy_agent::types::{AgentToolResult, ToolExecution};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::SystemPromptContribution;
use super::declared_tool;
use super::path_utils::{FileError, FileFuture, path_exists, resolve_to_cwd};
use super::shared::{
    abortable, floored_limit, js_number, number_arg, optional_string_arg, text_result,
    throw_if_aborted, truncation_value, unbounded_lines,
};
use super::truncate::{DEFAULT_MAX_BYTES, format_size, truncate_head};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};

pub const LS_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution = SystemPromptContribution {
    snippet: "List directory contents",
    guidelines: &[],
};

const DEFAULT_LIMIT: usize = 500;

/// Pluggable operations for the ls tool. Override these to delegate directory listing to remote systems.
pub trait LsOperations: Send + Sync {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, bool>;
    fn is_directory<'a>(&'a self, path: &'a Path) -> FileFuture<'a, bool>;
    fn readdir<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<String>>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalLsOperations;

impl LsOperations for LocalLsOperations {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, bool> {
        Box::pin(path_exists(path))
    }

    fn is_directory<'a>(&'a self, path: &'a Path) -> FileFuture<'a, bool> {
        Box::pin(async move {
            tokio::fs::metadata(path)
                .await
                .map(|metadata| metadata.is_dir())
                .map_err(|error| FileError::from_io(&error, "stat", path))
        })
    }

    fn readdir<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<String>> {
        Box::pin(async move {
            let mut reader = tokio::fs::read_dir(path)
                .await
                .map_err(|error| FileError::from_io(&error, "scandir", path))?;
            let mut names = Vec::new();
            while let Some(entry) = reader
                .next_entry()
                .await
                .map_err(|error| FileError::from_io(&error, "scandir", path))?
            {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
            Ok(names)
        })
    }
}

#[derive(Clone, Default)]
pub struct LsToolOptions {
    pub operations: Option<Arc<dyn LsOperations>>,
}

impl fmt::Debug for LsToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LsToolOptions")
            .field("operations", &self.operations.is_some())
            .finish()
    }
}

fn posix_locale(value: &str) -> Option<icu_locale_core::Locale> {
    let tag = value.split(['.', '@']).next().unwrap_or_default();
    if tag.is_empty() || tag == "C" || tag == "POSIX" {
        return None;
    }
    icu_locale_core::Locale::try_from_str(&tag.replace('_', "-")).ok()
}

fn sort_alphabetically(entries: &mut [String], locale: Option<&str>) -> Result<(), String> {
    let preferences = locale
        .and_then(posix_locale)
        .map(|locale| icu_collator::CollatorPreferences::from(&locale))
        .unwrap_or_default();
    let collator = icu_collator::Collator::try_new(preferences, Default::default())
        .map_err(|error| error.to_string())?;
    entries.sort_by(|left, right| collator.compare(&left.to_lowercase(), &right.to_lowercase()));
    Ok(())
}

pub async fn execute_ls(
    operations: &dyn LsOperations,
    input: &Value,
    cwd: &Path,
    home_dir: &Path,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    execute_ls_in_locale(operations, input, cwd, home_dir, None, signal).await
}

pub async fn execute_ls_in_locale(
    operations: &dyn LsOperations,
    input: &Value,
    cwd: &Path,
    home_dir: &Path,
    locale: Option<&str>,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    let path = optional_string_arg(input, "Ls", "path")?;
    let limit = number_arg(input, "Ls", "limit")?;
    abortable(signal, async {
        throw_if_aborted(signal)?;
        let path = path.filter(|path| !path.is_empty()).unwrap_or(".");
        let dir_path = resolve_to_cwd(path, cwd, home_dir).map_err(|error| error.to_string())?;
        let effective_limit = floored_limit(limit, DEFAULT_LIMIT);

        if !operations.exists(&dir_path).await {
            return Err(format!("Path not found: {}", dir_path.display()));
        }
        let is_directory = operations
            .is_directory(&dir_path)
            .await
            .map_err(|error| error.message)?;
        if !is_directory {
            return Err(format!("Not a directory: {}", dir_path.display()));
        }
        let mut entries = operations
            .readdir(&dir_path)
            .await
            .map_err(|error| format!("Cannot read directory: {}", error.message))?;
        sort_alphabetically(&mut entries, locale)?;

        let mut results: Vec<String> = Vec::new();
        let mut entry_limit_reached = false;
        for entry in entries {
            if results.len() >= effective_limit {
                entry_limit_reached = true;
                break;
            }
            let full_path = dir_path.join(&entry);
            match operations.is_directory(&full_path).await {
                Ok(true) => results.push(format!("{entry}/")),
                Ok(false) => results.push(entry),
                Err(_) => continue,
            }
        }

        if results.is_empty() {
            return Ok(text_result("(empty directory)".to_owned(), Map::new()));
        }

        let truncation = truncate_head(&results.join("\n"), unbounded_lines());
        let mut output = truncation.content.clone();
        let mut details = Map::new();
        let mut notices: Vec<String> = Vec::new();
        if entry_limit_reached {
            notices.push(format!(
                "{effective_limit} entries limit reached. Use limit={} for more",
                js_number(effective_limit as f64 * 2.0)
            ));
            details.insert("entryLimitReached".to_owned(), json!(effective_limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".to_owned(), truncation_value(&truncation)?);
        }
        if !notices.is_empty() {
            output.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        Ok(text_result(output, details))
    })
    .await
}

pub fn create_ls_tool_definition(options: Option<&LsToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn LsOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalLsOperations));
    let mut definition = declared_tool(
        "ls",
        format!(
            "List directory contents. Returns entries sorted alphabetically, with '/' suffix for directories. Includes dotfiles. Output is truncated to {DEFAULT_LIMIT} entries or {}KB (whichever is hit first).",
            DEFAULT_MAX_BYTES / 1024
        ),
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory to list (default: current directory)"},
                "limit": {"type": "number", "description": "Maximum number of entries to return (default: 500)"}
            }
        }),
    );
    definition.options.prompt_snippet = Some(LS_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let operations = operations.clone();
            Box::pin(async move {
                let cwd = context.session.cwd()?;
                let home_dir = context.session.home_dir()?;
                let mut locale = None;
                for name in ["LC_ALL", "LC_COLLATE", "LANG"] {
                    if let Some(value) =
                        context.session.env(name)?.filter(|value| !value.is_empty())
                    {
                        locale = Some(value);
                        break;
                    }
                }
                execute_ls_in_locale(
                    operations.as_ref(),
                    &execution.args,
                    &cwd,
                    &home_dir,
                    locale.as_deref(),
                    execution.signal.as_ref(),
                )
                .await
            })
        },
    );
    definition
}
