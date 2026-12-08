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

use std::sync::Arc;

use indexmap::IndexMap;
use pixy_agent::types::AgentTool;
use serde_json::Value;

use super::{
    extensions::types::{ToolDefinition, ToolExposure},
    mcp_servers::{ToolNameMatcher, create_tool_name_matcher, is_mcp_tool_name},
    sdk::ToolSelection,
    skills::Skill,
    source_info::SourceInfo,
    system_prompt::{
        BuildSystemPromptOptions, ContextFile, InvalidSystemPromptSectionName,
        NormalizedBuildSystemPromptOptions, PromptDocsPaths, build_normalized_system_prompt,
        normalize_build_system_prompt_options,
    },
    tools::{
        ToolContextFactory, ToolsOptions, create_all_tool_definitions,
        wrap_tool_definition_with_context,
    },
};

#[derive(Clone, Debug, Default)]
pub struct PromptResources {
    pub system_prompt: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub skills: Vec<Skill>,
    pub context_files: Vec<ContextFile>,
}

pub struct SessionToolsConfig {
    pub cwd: String,
    pub docs: PromptDocsPaths,
    pub resources: PromptResources,
    pub selection: ToolSelection,
    pub tools_options: ToolsOptions,
    pub custom_tools: Vec<ToolDefinition>,
    pub context_factory: ToolContextFactory,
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

pub struct SessionTools {
    cwd: String,
    docs: PromptDocsPaths,
    resources: PromptResources,
    allowed_tools: Option<ToolNameMatcher>,
    allowlist_filters_mcp: bool,
    excluded_tools: Option<ToolNameMatcher>,
    definitions: IndexMap<String, ToolDefinition>,
    registry: IndexMap<String, Arc<AgentTool>>,
    tool_prompt_snippets: IndexMap<String, String>,
    tool_prompt_guidelines: IndexMap<String, Vec<String>>,
    active: Vec<Arc<AgentTool>>,
    base_system_prompt_options: NormalizedBuildSystemPromptOptions,
    context_factory: ToolContextFactory,
}

fn normalize_prompt_snippet(text: Option<&str>) -> Option<String> {
    let one_line = text?
        .split(|char: char| char.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!one_line.is_empty()).then_some(one_line)
}

fn normalize_prompt_guidelines(guidelines: Option<&[String]>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for guideline in guidelines.unwrap_or_default() {
        let normalized = guideline.trim();
        if !normalized.is_empty() && !unique.iter().any(|existing| existing == normalized) {
            unique.push(normalized.to_owned());
        }
    }
    unique
}

impl SessionTools {
    pub fn new(config: SessionToolsConfig) -> Self {
        let allowlist_filters_mcp =
            config
                .selection
                .allowed_tool_names
                .as_ref()
                .is_some_and(|names| {
                    names.is_empty() || names.iter().any(|entry| entry.starts_with("mcp__"))
                });
        let mut session = Self {
            cwd: config.cwd,
            docs: config.docs,
            resources: config.resources,
            allowed_tools: config
                .selection
                .allowed_tool_names
                .as_deref()
                .map(create_tool_name_matcher),
            allowlist_filters_mcp,
            excluded_tools: config
                .selection
                .excluded_tool_names
                .as_deref()
                .map(create_tool_name_matcher),
            definitions: IndexMap::new(),
            registry: IndexMap::new(),
            tool_prompt_snippets: IndexMap::new(),
            tool_prompt_guidelines: IndexMap::new(),
            active: Vec::new(),
            base_system_prompt_options: normalize_build_system_prompt_options(
                BuildSystemPromptOptions::default(),
            ),
            context_factory: config.context_factory.clone(),
        };
        session.build_registry(&config.tools_options, config.custom_tools);
        session.refresh_initial_selection(&config.selection.initial_active_tool_names);
        session
    }

    fn is_allowed_tool(&self, name: &str) -> bool {
        if self
            .excluded_tools
            .as_ref()
            .is_some_and(|excluded| excluded(name))
        {
            return false;
        }
        match &self.allowed_tools {
            Some(allowed) if !allowed(name) => {
                !self.allowlist_filters_mcp && is_mcp_tool_name(name)
            }
            _ => true,
        }
    }

    fn build_registry(&mut self, tools_options: &ToolsOptions, custom_tools: Vec<ToolDefinition>) {
        let mut definitions: IndexMap<String, ToolDefinition> =
            create_all_tool_definitions(tools_options)
                .into_iter()
                .map(|(name, definition)| (name.as_str().to_owned(), definition))
                .filter(|(name, _)| self.is_allowed_tool(name))
                .collect();
        for definition in custom_tools {
            if self.is_allowed_tool(definition.name()) {
                definitions.insert(definition.name().to_owned(), definition);
            }
        }
        self.tool_prompt_snippets = definitions
            .values()
            .filter_map(|definition| {
                normalize_prompt_snippet(definition.options.prompt_snippet.as_deref())
                    .map(|snippet| (definition.name().to_owned(), snippet))
            })
            .collect();
        self.tool_prompt_guidelines = definitions
            .values()
            .filter_map(|definition| {
                let guidelines = normalize_prompt_guidelines(Some(
                    definition.options.prompt_guidelines.as_slice(),
                ));
                (!guidelines.is_empty()).then(|| (definition.name().to_owned(), guidelines))
            })
            .collect();
        self.registry = definitions
            .iter()
            .map(|(name, definition)| (name.clone(), Arc::new(self.wrap(definition))))
            .collect();
        self.definitions = definitions;
    }

    fn wrap(&self, definition: &ToolDefinition) -> AgentTool {
        wrap_tool_definition_with_context(definition, self.context_factory.clone())
    }

    fn refresh_initial_selection(&mut self, initial_active_tool_names: &[String]) {
        let mut next_active: Vec<String> = initial_active_tool_names
            .iter()
            .filter(|name| self.is_allowed_tool(name))
            .cloned()
            .collect();
        match &self.allowed_tools {
            Some(allowed) => {
                next_active.extend(self.registry.keys().filter(|name| allowed(name)).cloned());
            }
            None => {
                next_active.extend(
                    self.definitions
                        .keys()
                        .filter(|name| !is_builtin_name(name))
                        .cloned(),
                );
            }
        }
        self.set_active_tools(&next_active);
    }

    fn set_active_tools(&mut self, tool_names: &[String]) {
        let kept: Vec<&String> = self
            .active
            .iter()
            .map(|tool| &tool.declaration().name)
            .filter(|name| tool_names.contains(name))
            .collect();
        let mut seen: Vec<&String> = Vec::new();
        for name in kept.into_iter().chain(tool_names.iter()) {
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
        let tools: Vec<Arc<AgentTool>> = seen
            .into_iter()
            .filter_map(|name| self.registry.get(name).cloned())
            .collect();
        self.active = tools;
        self.rebuild_system_prompt();
    }

    fn rebuild_system_prompt(&mut self) {
        let valid_tool_names: Vec<String> = self
            .active
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect();
        let tool_snippets = self
            .registry
            .keys()
            .filter_map(|name| {
                self.tool_prompt_snippets
                    .get(name)
                    .map(|snippet| (name.clone(), snippet.clone()))
            })
            .collect();
        let append = &self.resources.append_system_prompt;
        self.base_system_prompt_options =
            normalize_build_system_prompt_options(BuildSystemPromptOptions {
                cwd: self.cwd.clone(),
                skills: self.resources.skills.clone(),
                context_files: self.resources.context_files.clone(),
                custom_prompt: self.resources.system_prompt.clone(),
                append_system_prompt: (!append.is_empty()).then(|| append.join("\n\n")),
                selected_tools: Some(valid_tool_names),
                tool_snippets,
                tool_guidelines: self.tool_prompt_guidelines.clone(),
                docs: self.docs.clone(),
                ..BuildSystemPromptOptions::default()
            });
    }

    pub fn set_active_tools_by_name(&mut self, tool_names: &[String]) {
        self.set_active_tools(tool_names);
    }

    pub fn get_active_tool_names(&self) -> Vec<String> {
        self.active
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect()
    }

    pub fn active_tools(&self) -> &[Arc<AgentTool>] {
        &self.active
    }

    pub fn get_all_tools(&self) -> Vec<ToolInfo> {
        self.definitions
            .values()
            .map(|definition| ToolInfo {
                name: definition.name().to_owned(),
                description: definition.declaration.description.clone(),
                parameters: definition.declaration.parameters.clone(),
                prompt_guidelines: (!definition.options.prompt_guidelines.is_empty())
                    .then(|| definition.options.prompt_guidelines.clone()),
                exposure: definition.options.exposure,
                source_info: None,
            })
            .collect()
    }

    pub fn get_tool_definition(&self, name: &str) -> Option<&ToolDefinition> {
        self.definitions.get(name)
    }

    pub fn system_prompt_options(&self) -> &NormalizedBuildSystemPromptOptions {
        &self.base_system_prompt_options
    }

    pub fn system_prompt(&self) -> Result<String, InvalidSystemPromptSectionName> {
        build_normalized_system_prompt(&self.base_system_prompt_options)
    }
}

fn is_builtin_name(name: &str) -> bool {
    super::tools::ToolName::parse(name).is_some()
}
