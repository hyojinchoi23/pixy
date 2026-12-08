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
mod scan_issues;
mod shared;
pub mod tool_definition_wrapper;
pub mod truncate;
mod webfetch;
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
pub(crate) use shared::{abortable, throw_if_aborted};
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

#[derive(Clone, Copy)]
pub(crate) enum FileOperation {
    Read,
    Write,
    Edit,
}

struct ToolRegistration {
    name: &'static str,
    default_active_order: Option<usize>,
    read_only_order: Option<usize>,
    default_prompt_order: Option<usize>,
    file_operation: Option<FileOperation>,
}

macro_rules! register_tools {
    ($($variant:ident => $entry:tt),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum ToolName {
            $($variant),+
        }

        const TOOL_REGISTRATIONS: &[ToolRegistration] = &[$(ToolRegistration $entry),+];
        pub const ALL_TOOL_NAMES: [ToolName; TOOL_REGISTRATIONS.len()] = [$(ToolName::$variant),+];
    };
}

register_tools! {
    Read => {
        name: "read",
        default_active_order: Some(0),
        read_only_order: Some(0),
        default_prompt_order: Some(0),
        file_operation: Some(FileOperation::Read),
    },
    Bash => {
        name: "bash",
        default_active_order: Some(1),
        read_only_order: None,
        default_prompt_order: Some(1),
        file_operation: None,
    },
    Powershell => {
        name: "powershell",
        default_active_order: None,
        read_only_order: None,
        default_prompt_order: None,
        file_operation: None,
    },
    Edit => {
        name: "edit",
        default_active_order: Some(2),
        read_only_order: None,
        default_prompt_order: Some(2),
        file_operation: Some(FileOperation::Edit),
    },
    Write => {
        name: "write",
        default_active_order: Some(3),
        read_only_order: None,
        default_prompt_order: Some(3),
        file_operation: Some(FileOperation::Write),
    },
    Grep => {
        name: "grep",
        default_active_order: Some(4),
        read_only_order: Some(1),
        default_prompt_order: None,
        file_operation: None,
    },
    Find => {
        name: "find",
        default_active_order: Some(5),
        read_only_order: Some(2),
        default_prompt_order: None,
        file_operation: None,
    },
    Ls => {
        name: "ls",
        default_active_order: None,
        read_only_order: Some(3),
        default_prompt_order: None,
        file_operation: None,
    },
    Webfetch => {
        name: "webfetch",
        default_active_order: Some(6),
        read_only_order: None,
        default_prompt_order: None,
        file_operation: None,
    },
}

enum ToolList {
    DefaultActive,
    ReadOnly,
    DefaultPrompt,
}

const fn ordered_tools<const N: usize>(list: ToolList) -> [ToolName; N] {
    let mut tools = [ALL_TOOL_NAMES[0]; N];
    let mut assigned = [false; N];
    let mut count = 0;
    let mut index = 0;
    while index < ALL_TOOL_NAMES.len() {
        let tool = ALL_TOOL_NAMES[index];
        let registration = tool.registration();
        let position = match list {
            ToolList::DefaultActive => registration.default_active_order,
            ToolList::ReadOnly => registration.read_only_order,
            ToolList::DefaultPrompt => registration.default_prompt_order,
        };
        if let Some(position) = position {
            assert!(!assigned[position]);
            assigned[position] = true;
            tools[position] = tool;
            count += 1;
        }
        index += 1;
    }
    assert!(count == N);
    tools
}

const fn tool_name_strings<const N: usize>(tools: [ToolName; N]) -> [&'static str; N] {
    let mut names = [""; N];
    let mut index = 0;
    while index < N {
        names[index] = tools[index].as_str();
        index += 1;
    }
    names
}

const DEFAULT_ACTIVE_TOOLS: [ToolName; 7] = ordered_tools(ToolList::DefaultActive);
const READ_ONLY_TOOLS: [ToolName; 4] = ordered_tools(ToolList::ReadOnly);
pub(crate) const DEFAULT_ACTIVE_TOOL_NAMES: [&str; 7] = tool_name_strings(DEFAULT_ACTIVE_TOOLS);
pub(crate) const DEFAULT_DIRECT_TOOL_NAMES: [&str; 4] = tool_name_strings([
    ToolName::Read,
    ToolName::Bash,
    ToolName::Edit,
    ToolName::Write,
]);
pub(crate) const DEFAULT_PROMPT_TOOL_NAMES: [&str; 4] =
    tool_name_strings(ordered_tools(ToolList::DefaultPrompt));

impl ToolName {
    const fn registration(self) -> &'static ToolRegistration {
        &TOOL_REGISTRATIONS[self as usize]
    }

    pub const fn as_str(self) -> &'static str {
        self.registration().name
    }

    pub const fn is_read_only(self) -> bool {
        self.registration().read_only_order.is_some()
    }

    pub(crate) const fn file_operation(self) -> Option<FileOperation> {
        self.registration().file_operation
    }

    pub fn parse(name: &str) -> Option<Self> {
        ALL_TOOL_NAMES
            .into_iter()
            .find(|tool| tool.as_str() == name)
    }
}

pub(crate) fn is_command_shell_tool(name: &str) -> bool {
    name == ToolName::Bash.as_str() || name == ToolName::Powershell.as_str()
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
        ToolName::Webfetch => webfetch::create_webfetch_tool_definition(),
    }
}

pub fn create_coding_tool_definitions(options: &ToolsOptions) -> Vec<ToolDefinition> {
    DEFAULT_ACTIVE_TOOLS
        .into_iter()
        .map(|name| create_tool_definition(name, options))
        .collect()
}

pub fn create_read_only_tool_definitions(options: &ToolsOptions) -> Vec<ToolDefinition> {
    READ_ONLY_TOOLS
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
