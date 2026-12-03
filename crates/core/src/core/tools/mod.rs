use indexmap::IndexMap;
use std::sync::Arc;

use pixy_ai::types::{ConstrainedSampling, ConstrainedSamplingConfig, StrictSampling, Tool};
use serde_json::Value;

use crate::core::extensions::types::ToolDefinition;

pub(crate) fn declared_tool(
    name: impl Into<String>,
    description: impl Into<String>,
    parameters: Value,
) -> ToolDefinition {
    let name = name.into();
    let message = format!("The {name} tool has no executor");
    ToolDefinition::new(
        Tool {
            name: name.clone(),
            description: description.into(),
            parameters,
            constrained_sampling: None,
        },
        name,
        Arc::new(move |_| {
            let message = message.clone();
            Box::pin(async move { Err(message) })
        }),
    )
}

pub(crate) fn set_constrained_sampling(
    definition: &mut ToolDefinition,
    sampling: ConstrainedSampling,
) {
    Arc::make_mut(&mut definition.declaration).constrained_sampling = Some(sampling);
}

pub mod bash;
pub mod edit;
pub mod edit_diff;
pub mod file_mutation_queue;
pub mod find;
pub mod grep;
pub mod ls;
pub mod output_accumulator;
pub mod path_utils;
pub mod powershell;
pub mod read;
mod shared;
pub mod tool_definition_wrapper;
pub mod truncate;
pub mod write;

pub use bash::{
    BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION, BashToolOptions, create_bash_tool_definition,
};
pub use edit::{
    EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION, EditToolOptions, create_edit_tool_definition,
};
pub use find::{
    FIND_TOOL_SYSTEM_PROMPT_CONTRIBUTION, FindToolOptions, create_find_tool_definition,
};
pub use grep::{
    GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION, GrepToolOptions, create_grep_tool_definition,
};
pub use ls::{LS_TOOL_SYSTEM_PROMPT_CONTRIBUTION, LsToolOptions, create_ls_tool_definition};
pub use powershell::{
    POWERSHELL_TOOL_SYSTEM_PROMPT_CONTRIBUTION, PowerShellToolOptions,
    create_power_shell_tool_definition,
};
pub use read::{
    READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION, ReadToolOptions, create_read_tool_definition,
};
pub use tool_definition_wrapper::{
    ToolContextFactory, wrap_tool_definition, wrap_tool_definition_with_context,
    wrap_tool_definitions, wrap_tool_definitions_with_context,
};
pub use write::{
    WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION, WriteToolOptions, create_write_tool_definition,
};

#[derive(Clone, Copy, Debug)]
pub struct SystemPromptContribution {
    pub snippet: &'static str,
    pub guidelines: &'static [&'static str],
}

impl SystemPromptContribution {
    pub fn guidelines_vec(&self) -> Vec<String> {
        self.guidelines
            .iter()
            .map(|guideline| (*guideline).to_owned())
            .collect()
    }
}

pub(crate) fn strict_sampling() -> ConstrainedSamplingConfig {
    ConstrainedSamplingConfig::JsonSchema {
        strict: StrictSampling::Prefer,
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ToolName {
    Read,
    Bash,
    Powershell,
    Edit,
    Write,
    Grep,
    Find,
    Ls,
}

pub const ALL_TOOL_NAMES: [ToolName; 8] = [
    ToolName::Read,
    ToolName::Bash,
    ToolName::Powershell,
    ToolName::Edit,
    ToolName::Write,
    ToolName::Grep,
    ToolName::Find,
    ToolName::Ls,
];

impl ToolName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Bash => "bash",
            Self::Powershell => "powershell",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Grep => "grep",
            Self::Find => "find",
            Self::Ls => "ls",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        ALL_TOOL_NAMES
            .into_iter()
            .find(|tool| tool.as_str() == name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ToolsOptions {
    pub read: Option<ReadToolOptions>,
    pub bash: Option<BashToolOptions>,
    pub powershell: Option<PowerShellToolOptions>,
    pub write: Option<WriteToolOptions>,
    pub edit: Option<EditToolOptions>,
    pub grep: Option<GrepToolOptions>,
    pub find: Option<FindToolOptions>,
    pub ls: Option<LsToolOptions>,
    pub file_mutation_queue: file_mutation_queue::FileMutationQueue,
}

pub fn create_tool_definition(name: ToolName, options: &ToolsOptions) -> ToolDefinition {
    match name {
        ToolName::Read => create_read_tool_definition(options.read.as_ref()),
        ToolName::Bash => create_bash_tool_definition(options.bash.as_ref()),
        ToolName::Powershell => create_power_shell_tool_definition(options.powershell.as_ref()),
        ToolName::Edit => {
            let mut edit = options.edit.clone().unwrap_or_default();
            edit.file_mutation_queue
                .get_or_insert_with(|| options.file_mutation_queue.clone());
            create_edit_tool_definition(Some(&edit))
        }
        ToolName::Write => {
            let mut write = options.write.clone().unwrap_or_default();
            write
                .file_mutation_queue
                .get_or_insert_with(|| options.file_mutation_queue.clone());
            create_write_tool_definition(Some(&write))
        }
        ToolName::Grep => create_grep_tool_definition(options.grep.as_ref()),
        ToolName::Find => create_find_tool_definition(options.find.as_ref()),
        ToolName::Ls => create_ls_tool_definition(options.ls.as_ref()),
    }
}

pub fn create_coding_tool_definitions(options: &ToolsOptions) -> Vec<ToolDefinition> {
    [
        ToolName::Read,
        ToolName::Bash,
        ToolName::Edit,
        ToolName::Write,
    ]
    .into_iter()
    .map(|name| create_tool_definition(name, options))
    .collect()
}

pub fn create_read_only_tool_definitions(options: &ToolsOptions) -> Vec<ToolDefinition> {
    [ToolName::Read, ToolName::Grep, ToolName::Find, ToolName::Ls]
        .into_iter()
        .map(|name| create_tool_definition(name, options))
        .collect()
}

pub fn create_all_tool_definitions(options: &ToolsOptions) -> IndexMap<ToolName, ToolDefinition> {
    ALL_TOOL_NAMES
        .into_iter()
        .map(|name| (name, create_tool_definition(name, options)))
        .collect()
}
