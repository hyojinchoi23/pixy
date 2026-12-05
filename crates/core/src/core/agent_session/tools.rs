use std::{collections::HashSet, path::PathBuf, sync::Arc};

use indexmap::IndexMap;
use pixy_agent::{
    Agent,
    types::{AgentMessage, AgentTool},
};
use pixy_ai::{
    types::{Content, Message, SystemMessage},
    utils::{event_stream::now_ms, transcript::get_current_tools},
};

use crate::core::{
    extensions::{RegisteredTool, ToolDefinition, ToolExposure, ToolLoadout},
    mcp_servers::is_mcp_tool_name,
    settings_manager::apply_tool_modifiers,
    source_info::{
        BUILTIN_PATH_PREFIX, SourceInfo, SyntheticSourceOptions, create_synthetic_source_info,
        get_synthetic_path_source,
    },
    system_prompt::{
        BuildSystemPromptOptions, ContextFile, NormalizedBuildSystemPromptOptions,
        build_normalized_system_prompt_sections, diff_system_prompt_sections,
        normalize_build_system_prompt_options,
    },
    tools::{BashToolOptions, ReadToolOptions, ToolsOptions, create_all_tool_definitions},
};
use crate::extensions::tool_search::tool::TOOL_SEARCH_TOOL_NAME;

use super::{
    convert::current_sections,
    session::{Inner, State, ToolEntry},
};

fn normalize_prompt_snippet(text: Option<&str>) -> Option<String> {
    let one_line = text?
        .split(char::is_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!one_line.is_empty()).then_some(one_line)
}

fn normalize_prompt_guidelines(guidelines: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for guideline in guidelines {
        let normalized = guideline.trim();
        if !normalized.is_empty() && !unique.iter().any(|existing| existing == normalized) {
            unique.push(normalized.to_owned());
        }
    }
    unique
}

fn with_description(tool: &AgentTool, description: String) -> AgentTool {
    let mut declaration = (**tool.declaration()).clone();
    declaration.description = description;
    let mut next = AgentTool::new(declaration, tool.label.clone(), tool.execute.clone());
    next.output_schema = tool.output_schema.clone();
    next.replay = tool.replay;
    next.execution_mode = tool.execution_mode;
    next.prepare_arguments = tool.prepare_arguments.clone();
    next
}

fn exposure_in(state: &State, name: &str) -> ToolExposure {
    state
        .tool_definitions
        .get(name)
        .map_or(ToolExposure::Direct, |entry| {
            entry.definition.options.exposure
        })
}

fn is_declarable(exposure: ToolExposure) -> bool {
    matches!(exposure, ToolExposure::Direct | ToolExposure::ModelOnly)
}

fn is_activated_on_registration(state: &State, name: &str) -> bool {
    is_declarable(exposure_in(state, name))
        && state
            .tool_definitions
            .get(name)
            .is_none_or(|entry| entry.definition.options.default_active != Some(false))
}

pub(super) struct RefreshOptions {
    pub active_tool_names: Option<Vec<String>>,
    pub include_all_extension_tools: bool,
}

impl Inner {
    pub(super) fn is_allowed_tool(&self, name: &str) -> bool {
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

    fn is_activatable_in(&self, state: &State, name: &str) -> bool {
        match &self.allowed_tools {
            Some(allowed) if !allowed(name) && is_mcp_tool_name(name) => {
                exposure_in(state, name) != ToolExposure::Direct
                    && state.tool_registry.contains_key(TOOL_SEARCH_TOOL_NAME)
            }
            _ => true,
        }
    }

    pub(super) fn active_tool_names(&self) -> Vec<String> {
        agent_tool_names(&self.agent)
    }

    pub(super) fn callable_tools(&self, active: Option<&HashSet<String>>) -> Vec<Arc<AgentTool>> {
        let active_set: HashSet<String> = match active {
            Some(active) => active.clone(),
            None => self.active_tool_names().into_iter().collect(),
        };
        let state = self.state.lock();
        state
            .tool_registry
            .values()
            .filter(|tool| {
                let name = &tool.declaration().name;
                match exposure_in(&state, name) {
                    ToolExposure::Codemode | ToolExposure::Deferred => true,
                    ToolExposure::Direct => active_set.contains(name),
                    _ => false,
                }
            })
            .cloned()
            .collect()
    }

    pub(super) fn apply_tool_loadout(&self, tool_names: &[String]) -> Vec<Arc<AgentTool>> {
        let current = self.active_tool_names();
        let mut ordered: Vec<String> = Vec::new();
        for name in current
            .iter()
            .filter(|name| tool_names.contains(name))
            .chain(tool_names.iter())
        {
            if !ordered.contains(name) {
                ordered.push(name.clone());
            }
        }
        let (mut tools, hooks, registered) = {
            let state = self.state.lock();
            let tools: Vec<Arc<AgentTool>> = ordered
                .iter()
                .filter_map(|name| {
                    let tool = state.tool_registry.get(name)?;
                    (exposure_in(&state, name) != ToolExposure::Hidden
                        && self.is_activatable_in(&state, name))
                    .then(|| tool.clone())
                })
                .collect();
            let hooks: Vec<Arc<ToolDefinition>> = tools
                .iter()
                .filter_map(|tool| {
                    let entry = state.tool_definitions.get(&tool.declaration().name)?;
                    let options = &entry.definition.options;
                    (options.prepare_loadout.is_some() || options.describe_loadout.is_some())
                        .then(|| entry.definition.clone())
                })
                .collect();
            let registered: Vec<Arc<ToolDefinition>> = state
                .tool_registry
                .keys()
                .filter_map(|name| {
                    state
                        .tool_definitions
                        .get(name)
                        .map(|entry| entry.definition.clone())
                })
                .collect();
            (tools, hooks, registered)
        };
        let mut hidden: HashSet<String> = HashSet::new();
        let mut declared_names = tools
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect::<HashSet<_>>();
        if !hooks.is_empty() {
            let mut descriptions: IndexMap<String, String> = IndexMap::new();
            let declared_definitions: Vec<Arc<ToolDefinition>> = {
                let state = self.state.lock();
                ordered
                    .iter()
                    .filter_map(|name| {
                        state
                            .tool_definitions
                            .get(name)
                            .map(|entry| entry.definition.clone())
                    })
                    .collect()
            };
            let callable = self.callable_tools(Some(&declared_names));
            let callable_definitions: Vec<Arc<ToolDefinition>> = {
                let state = self.state.lock();
                callable
                    .iter()
                    .filter_map(|tool| {
                        state
                            .tool_definitions
                            .get(&tool.declaration().name)
                            .map(|entry| entry.definition.clone())
                    })
                    .collect()
            };
            let mut loadout = ToolLoadout {
                declared: declared_definitions
                    .into_iter()
                    .filter(|definition| declared_names.contains(definition.name()))
                    .collect(),
                callable: callable_definitions,
                registered,
            };
            for definition in &hooks {
                if let Some(prepare) = &definition.options.prepare_loadout
                    && let Some(changes) = prepare(&loadout)
                {
                    descriptions.extend(changes.descriptions);
                    hidden.extend(changes.hidden_declarations);
                }
            }
            declared_names.retain(|name| !hidden.contains(name));
            loadout
                .declared
                .retain(|tool| declared_names.contains(tool.name()));
            for definition in &hooks {
                if let Some(describe) = &definition.options.describe_loadout {
                    descriptions
                        .entry(definition.name().to_owned())
                        .or_insert_with(|| describe(&loadout));
                }
            }
            for tool in &mut tools {
                if let Some(description) = descriptions.shift_remove(&tool.declaration().name) {
                    *tool = Arc::new(with_description(tool, description));
                }
            }
        }
        let mut state = self.state.lock();
        state.declared_tool_names = declared_names;
        state.hidden_declarations = hidden;
        drop(state);
        self.agent.set_tools(tools.clone());
        tools
    }

    pub(super) fn set_active_tools(&self, tool_names: &[String]) {
        let tools = self.apply_tool_loadout(tool_names);
        let names: Vec<String> = tools
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect();
        self.state
            .lock()
            .pending_tool_names
            .retain(|pending| !names.contains(pending));
        self.rebuild_system_prompt(&names);
    }

    pub(super) fn rebuild_system_prompt(&self, tool_names: &[String]) {
        let (valid_tool_names, tool_snippets, tool_guidelines, hidden) = {
            let state = self.state.lock();
            let valid: Vec<String> = tool_names
                .iter()
                .filter(|name| state.tool_registry.contains_key(*name))
                .cloned()
                .collect();
            let snippets: IndexMap<String, String> = state
                .tool_registry
                .keys()
                .filter_map(|name| {
                    state
                        .tool_prompt_snippets
                        .get(name)
                        .map(|snippet| (name.clone(), snippet.clone()))
                })
                .collect();
            let mut hidden: Vec<String> = state.hidden_declarations.iter().cloned().collect();
            hidden.sort();
            (
                valid,
                snippets,
                state.tool_prompt_guidelines.clone(),
                hidden,
            )
        };
        let (custom_prompt, append, skills, context_files) = {
            let loader = self.resource_loader.lock();
            (
                loader.get_system_prompt().map(str::to_owned),
                loader.get_append_system_prompt().to_vec(),
                loader.get_skills().skills,
                loader
                    .get_agents_files()
                    .iter()
                    .map(|file| ContextFile {
                        path: file.path.to_string_lossy().into_owned(),
                        content: file.content.clone(),
                    })
                    .collect::<Vec<_>>(),
            )
        };
        let options = normalize_build_system_prompt_options(BuildSystemPromptOptions {
            cwd: self.cwd.to_string_lossy().into_owned(),
            skills,
            context_files,
            custom_prompt,
            append_system_prompt: Some(append.join("\n\n")),
            selected_tools: Some(valid_tool_names),
            hidden_tools: hidden,
            tool_snippets,
            tool_guidelines,
            docs: self.docs.clone(),
            ..BuildSystemPromptOptions::default()
        });
        self.state.lock().base_system_prompt_options = Some(options);
    }

    pub(super) fn prepare_prompt_and_tool_loadout(
        &self,
        options: &mut NormalizedBuildSystemPromptOptions,
        messages: Option<&[AgentMessage]>,
    ) -> Result<Option<AgentMessage>, String> {
        let tools = self.apply_tool_loadout(&options.selected_tools);
        options.selected_tools = tools
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect();
        let mut hidden: Vec<String> = self
            .state
            .lock()
            .hidden_declarations
            .iter()
            .cloned()
            .collect();
        hidden.sort();
        options.hidden_tools = hidden;
        let previous = match messages {
            Some(messages) => current_sections(messages),
            None => current_sections(&self.agent.state().messages),
        };
        let sections =
            build_normalized_system_prompt_sections(options).map_err(|error| error.to_string())?;
        Ok(
            diff_system_prompt_sections(&previous, &sections).map(|patch| {
                AgentMessage::Llm(Message::System(Arc::new(SystemMessage {
                    content: Content::Text(String::new()),
                    sections: patch,
                    tools_added: Vec::new(),
                    tools_removed: Vec::new(),
                    timestamp: now_ms(),
                })))
            }),
        )
    }

    pub(super) fn refresh_tool_registry(&self, options: RefreshOptions) {
        let previous_active = self.active_tool_names();
        let previous_activated_on_registration: HashSet<String> = {
            let state = self.state.lock();
            state
                .tool_registry
                .keys()
                .filter(|name| is_activated_on_registration(&state, name))
                .cloned()
                .collect()
        };

        let loaded_sources: Vec<(PathBuf, Option<SourceInfo>)> = {
            let loader = self.resource_loader.lock();
            loader
                .get_extensions()
                .extensions
                .iter()
                .map(|extension| (extension.path.clone(), extension.source_info.clone()))
                .collect()
        };
        let source_for = |path: &PathBuf| -> SourceInfo {
            loaded_sources
                .iter()
                .find(|(candidate, _)| candidate == path)
                .and_then(|(_, info)| info.clone())
                .unwrap_or_else(|| {
                    create_synthetic_source_info(
                        path,
                        SyntheticSourceOptions {
                            source: get_synthetic_path_source(path)
                                .unwrap_or_else(|| "extension".to_owned()),
                            ..SyntheticSourceOptions::default()
                        },
                    )
                })
        };

        let mut custom: Vec<(Arc<ToolDefinition>, SourceInfo, PathBuf)> = Vec::new();
        for registered in self.runner().get_all_registered_tools() {
            if self.is_allowed_tool(registered.definition.name()) {
                let info = source_for(&registered.extension_path);
                custom.push((registered.definition, info, registered.extension_path));
            }
        }
        for definition in &self.custom_tools {
            if self.is_allowed_tool(definition.name()) {
                let path = PathBuf::from(format!("<sdk:{}>", definition.name()));
                let info = create_synthetic_source_info(
                    &path,
                    SyntheticSourceOptions {
                        source: "sdk".to_owned(),
                        ..SyntheticSourceOptions::default()
                    },
                );
                custom.push((Arc::new(definition.clone()), info, path));
            }
        }

        let base: Vec<(String, Arc<ToolDefinition>)> = {
            let state = self.state.lock();
            state
                .base_tool_definitions
                .iter()
                .filter(|(name, _)| self.is_allowed_tool(name))
                .map(|(name, definition)| (name.clone(), definition.clone()))
                .collect()
        };

        let mut definitions: IndexMap<String, ToolEntry> = IndexMap::new();
        for (name, definition) in &base {
            let path = PathBuf::from(format!("{BUILTIN_PATH_PREFIX}{name}"));
            definitions.insert(
                name.clone(),
                ToolEntry {
                    definition: definition.clone(),
                    source_info: create_synthetic_source_info(
                        &path,
                        SyntheticSourceOptions {
                            source: "builtin".to_owned(),
                            ..SyntheticSourceOptions::default()
                        },
                    ),
                },
            );
        }
        for (definition, info, _) in &custom {
            definitions.insert(
                definition.name().to_owned(),
                ToolEntry {
                    definition: definition.clone(),
                    source_info: info.clone(),
                },
            );
        }
        let snippets: IndexMap<String, String> = definitions
            .values()
            .filter_map(|entry| {
                normalize_prompt_snippet(entry.definition.options.prompt_snippet.as_deref())
                    .map(|snippet| (entry.definition.name().to_owned(), snippet))
            })
            .collect();
        let guidelines: IndexMap<String, Vec<String>> = definitions
            .values()
            .filter_map(|entry| {
                let normalized =
                    normalize_prompt_guidelines(&entry.definition.options.prompt_guidelines);
                (!normalized.is_empty()).then(|| (entry.definition.name().to_owned(), normalized))
            })
            .collect();

        let mut registry: IndexMap<String, Arc<AgentTool>> = IndexMap::new();
        for (name, definition) in &base {
            let tool = self.runner().wrap_registered_tool(&RegisteredTool {
                definition: definition.clone(),
                extension_path: PathBuf::from(format!("{BUILTIN_PATH_PREFIX}{name}")),
            });
            registry.insert(name.clone(), Arc::new(tool));
        }
        let mut wrapped_extension_names: Vec<String> = Vec::new();
        for (definition, _, path) in &custom {
            let tool = self.runner().wrap_registered_tool(&RegisteredTool {
                definition: definition.clone(),
                extension_path: path.clone(),
            });
            wrapped_extension_names.push(definition.name().to_owned());
            registry.insert(definition.name().to_owned(), Arc::new(tool));
        }

        let (next_active, pending) = {
            let mut state = self.state.lock();
            state.tool_definitions = definitions;
            state.tool_prompt_snippets = snippets;
            state.tool_prompt_guidelines = guidelines;
            state.tool_registry = registry;

            let mut next: Vec<String> = options
                .active_tool_names
                .clone()
                .unwrap_or_else(|| previous_active.clone())
                .into_iter()
                .filter(|name| self.is_allowed_tool(name))
                .collect();
            if let Some(allowed) = &self.allowed_tools {
                for name in state.tool_registry.keys() {
                    if allowed(name) && is_declarable(exposure_in(&state, name)) {
                        next.push(name.clone());
                    }
                }
            } else if options.include_all_extension_tools {
                for name in &wrapped_extension_names {
                    if is_activated_on_registration(&state, name) {
                        next.push(name.clone());
                    }
                }
            } else if options.active_tool_names.is_none() {
                for name in state.tool_registry.keys() {
                    if !previous_activated_on_registration.contains(name)
                        && is_activated_on_registration(&state, name)
                    {
                        next.push(name.clone());
                    }
                }
            }
            (next, state.pending_tool_names.clone())
        };
        let mut all = next_active;
        all.extend(pending);
        let mut unique: Vec<String> = Vec::new();
        for name in all {
            if !unique.contains(&name) {
                unique.push(name);
            }
        }
        self.set_active_tools(&unique);
    }

    pub(super) async fn build_runtime(
        self: &Arc<Self>,
        active_tool_names: Option<Vec<String>>,
        include_all_extension_tools: bool,
    ) {
        let (command_prefix, shell_path, auto_resize_images) = {
            let settings = self.settings.lock();
            (
                settings.get_shell_command_prefix().map(str::to_owned),
                settings
                    .get_shell_path()
                    .ok()
                    .flatten()
                    .map(|path| path.to_string_lossy().into_owned()),
                settings.get_image_auto_resize(),
            )
        };
        let definitions: IndexMap<String, Arc<ToolDefinition>> = match &self.base_tools_override {
            Some(override_tools) => override_tools
                .iter()
                .map(|(name, definition)| (name.clone(), Arc::new(definition.clone())))
                .collect(),
            None => {
                let bash = BashToolOptions {
                    command_prefix,
                    shell_path,
                    detached_children: self.detached_children.clone(),
                    ..BashToolOptions::default()
                };
                let powershell = BashToolOptions {
                    detached_children: self.detached_children.clone(),
                    ..BashToolOptions::default()
                };
                create_all_tool_definitions(&ToolsOptions {
                    read: Some(ReadToolOptions {
                        auto_resize_images: Some(auto_resize_images),
                        ..ReadToolOptions::default()
                    }),
                    bash: Some(bash),
                    powershell: Some(powershell),
                    file_mutation_queue: self.environment.file_mutation_queue(),
                    ..ToolsOptions::default()
                })
                .into_iter()
                .map(|(name, definition)| (name.as_str().to_owned(), Arc::new(definition)))
                .collect()
            }
        };
        let active_tool_names =
            active_tool_names.unwrap_or_else(|| match &self.base_tools_override {
                Some(override_tools) => override_tools.keys().cloned().collect(),
                None => self.settings.lock().get_default_tool_names(),
            });
        self.state.lock().base_tool_definitions = definitions;
        self.bind_extension_core().await;
        self.apply_extension_bindings();
        self.refresh_tool_registry(RefreshOptions {
            active_tool_names: Some(active_tool_names),
            include_all_extension_tools,
        });
    }

    pub(super) fn restore_tools_from_transcript(&self, modifiers: &[String]) {
        let system_messages: Vec<pixy_ai::types::Message> = self
            .session_manager
            .lock()
            .get_branch(None)
            .iter()
            .filter(|entry| entry["type"] == "message" && entry["message"]["role"] == "system")
            .filter_map(|entry| {
                let message = crate::core::messages::AgentMessage::new(entry["message"].clone());
                message.to_ai().ok()
            })
            .collect();
        {
            let mut state = self.state.lock();
            state.pending_tool_names.clear();
            state.restored_tool_names.clear();
        }
        if system_messages.is_empty() {
            return;
        }
        let mut mentioned: HashSet<String> = HashSet::new();
        for message in &system_messages {
            if let Message::System(system) = message {
                for tool in &system.tools_added {
                    mentioned.insert(tool.name.clone());
                }
                for tool in &system.tools_removed {
                    mentioned.insert(tool.name.clone());
                }
            }
        }
        let recorded: Vec<String> = get_current_tools(system_messages.iter())
            .iter()
            .map(|tool| tool.name.clone())
            .collect();
        let new_tools: Vec<String> = {
            let state = self.state.lock();
            state
                .tool_registry
                .keys()
                .filter(|name| {
                    !mentioned.contains(*name)
                        && !state.base_tool_definitions.contains_key(*name)
                        && is_activated_on_registration(&state, name)
                })
                .cloned()
                .collect()
        };
        let names = apply_tool_modifiers(
            &recorded
                .iter()
                .cloned()
                .chain(new_tools)
                .collect::<Vec<_>>(),
            modifiers,
        );
        let restored = apply_tool_modifiers(&recorded, modifiers);
        {
            let mut state = self.state.lock();
            state.pending_tool_names = names
                .iter()
                .filter(|name| self.is_allowed_tool(name))
                .cloned()
                .collect();
            state.restored_tool_names = restored.into_iter().collect();
            state.mode_default_tool_names.clear();
        }
        self.set_active_tools(&names);
    }
}

pub(super) fn agent_tool_names(agent: &Agent) -> Vec<String> {
    agent
        .state()
        .tools
        .iter()
        .map(|tool| tool.declaration().name.clone())
        .collect()
}

impl super::session::AgentSession {
    pub fn get_active_tool_names(&self) -> Vec<String> {
        self.inner.active_tool_names()
    }

    pub fn get_callable_tool_names(&self) -> Vec<String> {
        self.inner
            .callable_tools(None)
            .iter()
            .map(|tool| tool.declaration().name.clone())
            .collect()
    }

    pub fn get_all_tools(&self) -> Vec<super::super::agent_session::ToolInfo> {
        let state = self.inner.state.lock();
        state
            .tool_definitions
            .values()
            .map(|entry| {
                let definition = &entry.definition;
                super::super::agent_session::ToolInfo {
                    name: definition.name().to_owned(),
                    description: definition.declaration.description.clone(),
                    parameters: definition.declaration.parameters.clone(),
                    prompt_guidelines: (!definition.options.prompt_guidelines.is_empty())
                        .then(|| definition.options.prompt_guidelines.clone()),
                    exposure: definition.options.exposure,
                    source_info: Some(entry.source_info.clone()),
                }
            })
            .collect()
    }

    pub fn get_tool_definition(&self, name: &str) -> Option<Arc<ToolDefinition>> {
        self.inner
            .state
            .lock()
            .tool_definitions
            .get(name)
            .map(|entry| entry.definition.clone())
    }

    pub fn set_active_tools_by_name(&self, tool_names: &[String]) {
        let previous = self.inner.active_tool_names();
        self.inner.set_active_tools(tool_names);
        let active: HashSet<String> = self.inner.active_tool_names().into_iter().collect();
        let mut state = self.inner.state.lock();
        state
            .mode_default_tool_names
            .retain(|name| active.contains(name) && previous.contains(name));
        if previous
            .iter()
            .any(|name| !active.contains(name) && state.restored_tool_names.contains(name))
        {
            state.pending_tool_names.clear();
        }
    }
}
