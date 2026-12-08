mod bash;
pub(crate) mod bash_commands;
mod bind;
mod compaction;
mod convert;
mod events;
mod hooks;
mod meter;
mod model;
mod nested;
mod reload;
mod retry;
mod run;
mod session;
pub(crate) mod shell_tasks;
pub mod tool_loadout;
mod tools;
mod tree;
mod types;

pub use bash::ExecuteBashOptions;
pub use model::{CycleDirection, ModelCycleResult, ModelMutationOptions};
pub use reload::ReloadOptions;
pub use run::SessionResult;
pub use session::AgentSession;
pub use tree::{
    NavigateTreeOptions, NavigateTreeResult, TreeNavigationTarget, resolve_tree_navigation_target,
};
pub use types::{
    AgentLoopDriver, AgentSessionConfig, AgentSessionEvent, AgentSessionEventListener,
    CompactionEventReason, DefaultAgentLoop, ExtensionBindings, LoopRequest, ParsedSkillBlock,
    PromptDisposition, PromptOptions, QueuedInputDisposition, SessionStats, SessionTokens,
    SummarizationSource, parse_skill_block, parse_thinking_level, thinking_level_name,
};

pub use tools::{ToolPreview, ToolPreviewConfig};

use serde_json::Value;

use super::{
    extensions::types::ToolExposure, skills::Skill, source_info::SourceInfo,
    system_prompt::ContextFile,
};

#[derive(Clone, Debug, Default)]
pub struct PromptResources {
    pub system_prompt: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub skills: Vec<Skill>,
    pub context_files: Vec<ContextFile>,
}

#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub prompt_guidelines: Option<Vec<String>>,
    pub exposure: ToolExposure,
    pub source_info: Option<SourceInfo>,
}
