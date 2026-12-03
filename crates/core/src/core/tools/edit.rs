use std::{fmt, path::Path, sync::Arc};

use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::{ConstrainedSampling, InputContent};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::edit_diff::{
    DEFAULT_CONTEXT_LINES, Edit, apply_edits_to_normalized_content, apply_replacements_to_original,
    generate_edit_diff, normalize_to_lf,
};
use super::file_mutation_queue::FileMutationQueue;
use super::path_utils::{FileError, FileFuture, resolve_to_cwd};
use super::{SystemPromptContribution, strict_sampling};
use super::{declared_tool, set_constrained_sampling};
use crate::core::extensions::types::{ExtensionToolContext, ToolDefinition};
use crate::utils::text::split_bom;

pub const EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION: SystemPromptContribution =
    SystemPromptContribution {
        snippet: "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
        guidelines: &[
            "Use edit for targeted changes. Batch changes to one file in a single call.",
            "Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.",
        ],
    };

pub trait EditOperations: Send + Sync {
    fn read_file<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<u8>>;
    fn write_file<'a>(&'a self, path: &'a Path, content: &'a str) -> FileFuture<'a, ()>;
    fn access<'a>(&'a self, path: &'a Path) -> FileFuture<'a, ()>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalEditOperations;

impl EditOperations for LocalEditOperations {
    fn read_file<'a>(&'a self, path: &'a Path) -> FileFuture<'a, Vec<u8>> {
        Box::pin(async move {
            tokio::fs::read(path)
                .await
                .map_err(|error| FileError::from_io(&error, "open", path))
        })
    }

    fn write_file<'a>(&'a self, path: &'a Path, content: &'a str) -> FileFuture<'a, ()> {
        Box::pin(async move {
            tokio::fs::write(path, content)
                .await
                .map_err(|error| FileError::from_io(&error, "open", path))
        })
    }

    fn access<'a>(&'a self, path: &'a Path) -> FileFuture<'a, ()> {
        Box::pin(async move {
            tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .await
                .map(drop)
                .map_err(|error| FileError::from_io(&error, "access", path))
        })
    }
}

#[derive(Clone, Default)]
pub struct EditToolOptions {
    pub operations: Option<Arc<dyn EditOperations>>,
    pub file_mutation_queue: Option<FileMutationQueue>,
}

impl fmt::Debug for EditToolOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EditToolOptions")
            .field("operations", &self.operations.is_some())
            .field("file_mutation_queue", &self.file_mutation_queue)
            .finish()
    }
}

fn is_single_edit_input(value: &Value) -> bool {
    value.as_object().is_some_and(|edit| {
        edit.get("oldText").is_some_and(Value::is_string)
            && edit.get("newText").is_some_and(Value::is_string)
    })
}

pub fn prepare_edit_arguments(input: Value) -> Value {
    let Value::Object(mut args) = input else {
        return input;
    };

    match args.get("edits") {
        Some(Value::String(text)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                if parsed.is_array() {
                    args.insert("edits".to_owned(), parsed);
                } else if is_single_edit_input(&parsed) {
                    args.insert("edits".to_owned(), Value::Array(vec![parsed]));
                }
            }
        }
        Some(single) if is_single_edit_input(single) => {
            let single = single.clone();
            args.insert("edits".to_owned(), Value::Array(vec![single]));
        }
        _ => {}
    }

    let (Some(Value::String(old_text)), Some(Value::String(new_text))) =
        (args.get("oldText").cloned(), args.get("newText").cloned())
    else {
        return Value::Object(args);
    };

    let mut edits = match args.get("edits") {
        Some(Value::Array(edits)) => edits.clone(),
        _ => Vec::new(),
    };
    let mut legacy = Map::new();
    legacy.insert("oldText".to_owned(), Value::String(old_text));
    legacy.insert("newText".to_owned(), Value::String(new_text));
    edits.push(Value::Object(legacy));
    args.shift_remove("oldText");
    args.shift_remove("newText");
    args.insert("edits".to_owned(), Value::Array(edits));
    Value::Object(args)
}

const INVALID_EDITS: &str =
    "Edit tool input is invalid. edits must contain at least one replacement.";

fn validate_edit_input(input: &Value) -> Result<(String, Vec<Edit>), String> {
    let edits = input
        .get("edits")
        .and_then(Value::as_array)
        .filter(|edits| !edits.is_empty())
        .ok_or(INVALID_EDITS)?;
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or("Edit tool input is invalid. path must be a string.")?;
    let edits = edits
        .iter()
        .map(|edit| {
            let text = |key: &str| edit.get(key).and_then(Value::as_str).map(str::to_owned);
            match (text("oldText"), text("newText")) {
                (Some(old_text), Some(new_text)) => Ok(Edit { old_text, new_text }),
                _ => Err(
                    "Edit tool input is invalid. edits[] items need string oldText and newText."
                        .to_owned(),
                ),
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((path.to_owned(), edits))
}

fn throw_if_aborted(signal: Option<&CancellationToken>) -> Result<(), String> {
    if signal.is_some_and(CancellationToken::is_cancelled) {
        Err("Operation aborted".to_owned())
    } else {
        Ok(())
    }
}

pub async fn execute_edit(
    operations: &dyn EditOperations,
    queue: &FileMutationQueue,
    input: &Value,
    cwd: &Path,
    home_dir: &Path,
    signal: Option<&CancellationToken>,
) -> Result<AgentToolResult, String> {
    let (path, edits) = validate_edit_input(input)?;
    let absolute_path = resolve_to_cwd(&path, cwd, home_dir).map_err(|error| error.to_string())?;

    queue
        .run(&absolute_path, async {
            throw_if_aborted(signal)?;

            if let Err(error) = operations.access(&absolute_path).await {
                throw_if_aborted(signal)?;
                return Err(format!(
                    "Could not edit file: {path}. {}.",
                    error.describe()
                ));
            }
            throw_if_aborted(signal)?;

            let buffer = operations
                .read_file(&absolute_path)
                .await
                .map_err(|error| error.message)?;
            let raw_content = String::from_utf8_lossy(&buffer);
            throw_if_aborted(signal)?;

            let (bom, content) = split_bom(&raw_content);
            let normalized_content = normalize_to_lf(content);
            let applied = apply_edits_to_normalized_content(&normalized_content, &edits, &path)?;
            let edit_diff = generate_edit_diff(
                &path,
                &normalized_content,
                &applied.new_content,
                &applied.replacements,
                DEFAULT_CONTEXT_LINES,
            );
            throw_if_aborted(signal)?;

            let body = if content == normalized_content {
                applied.new_content
            } else {
                apply_replacements_to_original(content, &applied.replacements)
            };
            let final_content = format!("{bom}{body}");
            operations
                .write_file(&absolute_path, &final_content)
                .await
                .map_err(|error| error.message)?;
            throw_if_aborted(signal)?;

            let mut details = Map::new();
            details.insert("diff".to_owned(), Value::String(edit_diff.diff));
            details.insert("patch".to_owned(), Value::String(edit_diff.patch));
            if let Some(line) = edit_diff.first_changed_line {
                details.insert("firstChangedLine".to_owned(), json!(line));
            }
            Ok::<_, String>(AgentToolResult {
                content: Some(vec![InputContent::Text(
                    format!("Successfully replaced {} block(s) in {path}.", edits.len())
                        .as_str()
                        .into(),
                )]),
                details: Some(Value::Object(details)),
                ..AgentToolResult::default()
            })
        })
        .await
        .map_err(|error| FileError::from_io(&error, "realpath", &absolute_path).message)?
}

pub fn create_edit_tool_definition(options: Option<&EditToolOptions>) -> ToolDefinition {
    let operations: Arc<dyn EditOperations> = options
        .and_then(|options| options.operations.clone())
        .unwrap_or_else(|| Arc::new(LocalEditOperations));
    let queue = options
        .and_then(|options| options.file_mutation_queue.clone())
        .unwrap_or_default();
    let mut definition = declared_tool(
        "edit",
        "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.",
        json!({
            "type": "object",
            "required": ["path", "edits"],
            "properties": {
                "path": {"type": "string", "description": "Path to the file to edit (relative or absolute)"},
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["oldText", "newText"],
                        "properties": {
                            "oldText": {"type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call."},
                            "newText": {"type": "string", "description": "Replacement text for this targeted edit."}
                        }
                    },
                    "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead."
                }
            }
        }),
    );
    definition.options.prompt_snippet =
        Some(EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION.snippet.to_owned());
    definition.options.prompt_guidelines = EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION.guidelines_vec();
    set_constrained_sampling(
        &mut definition,
        ConstrainedSampling::Config(strict_sampling()),
    );
    definition.options.prepare_arguments = Some(Arc::new(|args| Ok(prepare_edit_arguments(args))));
    definition.execute = Arc::new(
        move |(execution, context): (ToolExecution, ExtensionToolContext)| {
            let operations = operations.clone();
            let queue = queue.clone();
            Box::pin(async move {
                let cwd = context.session.cwd()?;
                let home_dir = context.session.home_dir()?;
                execute_edit(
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
