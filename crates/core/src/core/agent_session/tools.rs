use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, FixedOffset};
use indexmap::IndexMap;
use pixy_agent::types::{AgentMessage, AgentTool};
use pixy_ai::{
    types::{Content, Message, SystemMessage},
    utils::event_stream::now_ms,
};
use serde_json::Value;

use crate::core::{
    extensions::{RegisteredTool, ToolDefinition},
    host_context::{
        ENVIRONMENT_GROUP, HARNESS_GROUP, environment_host_sections, host_context_update,
    },
    messages::AgentMessage as CoreMessage,
    settings_manager::{bash_background_tasks_enabled, effective_bash_settings},
    source_info::{
        BUILTIN_PATH_PREFIX, SourceInfo, SyntheticSourceOptions, create_synthetic_source_info,
        get_synthetic_path_source,
    },
    system_prompt::{
        BuildSystemPromptOptions, ContextFile, ENVIRONMENT_SECTION, InvalidSystemPromptSectionName,
        NormalizedBuildSystemPromptOptions, PromptDocsPaths, build_normalized_system_prompt,
        build_prompt_sections, diff_system_prompt_sections, environment_date,
        normalize_build_system_prompt_options, render_environment_section,
    },
    tools::{
        BashToolOptions, ReadToolOptions, ToolContextFactory, ToolsOptions,
        bash::{bash_description_notes, bash_truncation_description},
        create_all_tool_definitions, is_command_shell_tool, wrap_tool_definition_with_context,
    },
};
use crate::extensions::codemode::tool::{CODEMODE_TOOL_NAME, JS_REPL_TOOL_NAME};
use crate::utils::{
    platform::HostPlatform,
    shell::{ShellContext, SystemShellProbe, get_power_shell_config, get_shell_config},
};

use super::bash_commands::BashCommands;
use super::{
    PromptResources, ToolInfo,
    convert::{current_sections, from_core},
    session::{Inner, State, ToolEntry},
    tool_loadout::{
        ActiveToolSelection, ComputedToolLoadout, ExtensionToolLoadout,
        ExtensionToolLoadoutRequest, HistorySelection, LoadoutSettings, RegistrationSelection,
        SelectionContext, ToolLoadoutChange, ToolSelection, ToolSelectionPolicy,
        registration_defaults,
    },
};
use crate::core::tools::ToolName;

fn system_prompt_patch(sections: IndexMap<String, Option<String>>) -> AgentMessage {
    AgentMessage::Llm(Message::System(Arc::new(SystemMessage {
        content: Content::Text(String::new()),
        sections,
        tools_added: Vec::new(),
        tools_removed: Vec::new(),
        timestamp: now_ms(),
    })))
}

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

pub(super) struct RefreshOptions {
    pub active_tool_names: Option<Vec<String>>,
    pub include_all_extension_tools: bool,
}

impl Inner {
    pub(super) fn tool_loadout(&self) -> Option<Arc<ComputedToolLoadout>> {
        self.state.lock().tool_loadout.clone()
    }

    pub(super) fn registered_tool_name<'a>(&self, name: &'a str) -> &'a str {
        self.tool_loadout()
            .map_or(name, |loadout| loadout.registered_name(name))
    }

    pub(super) fn active_tool_names(&self) -> Vec<String> {
        self.tool_loadout()
            .map_or_else(Vec::new, |loadout| loadout.active().to_vec())
    }

    fn apply_tool_loadout(
        &self,
        tool_names: Option<&[String]>,
    ) -> Option<Arc<ComputedToolLoadout>> {
        self.apply_selection(tool_names.is_some(), |state, settings| {
            let current = state
                .tool_loadout
                .as_deref()
                .map_or(&[][..], ComputedToolLoadout::active);
            self.tool_selection
                .transition(
                    settings,
                    &state.tool_definitions,
                    current,
                    ToolLoadoutChange::Explicit(tool_names),
                )
                .0
        })
    }

    fn apply_selection(
        &self,
        change_selected_tools: bool,
        select: impl FnOnce(&mut State, &LoadoutSettings) -> Option<ActiveToolSelection>,
    ) -> Option<Arc<ComputedToolLoadout>> {
        let settings = LoadoutSettings::read(&self.settings.lock());
        let (generation, previous_loadout, selection, definitions, registry, shell_enabled) = {
            let mut state = self.state.lock();
            state.agent_tool_owner.as_ref()?;
            let selection = select(&mut state, &settings)?;
            if change_selected_tools {
                state.tool_loadout_generation += 1;
            }
            let definitions = state
                .tool_definitions
                .iter()
                .map(|(name, entry)| (name.clone(), entry.definition.clone()))
                .collect();
            (
                state.tool_loadout_generation,
                state.tool_loadout.clone(),
                selection,
                definitions,
                state.tool_registry.clone(),
                state.bash_commands_enabled,
            )
        };
        let loadout = Arc::new(self.tool_selection.complete(
            selection,
            &definitions,
            &registry,
            &settings,
            shell_enabled,
        ));
        let mut state = self.state.lock();
        if state.tool_loadout_generation != generation
            || (!change_selected_tools
                && state.tool_loadout.as_ref().map(Arc::as_ptr)
                    != previous_loadout.as_ref().map(Arc::as_ptr))
        {
            return None;
        }
        state
            .agent_tool_owner
            .as_ref()?
            .set_tools(loadout.agent_tools().to_vec());
        state.tool_loadout = Some(loadout.clone());
        Some(loadout)
    }

    pub(super) fn set_active_tools(&self, tool_names: &[String]) {
        let previous = self.active_tool_names();
        if self.apply_tool_loadout(Some(tool_names)).is_some() {
            self.finish_explicit_selection(&previous);
        }
    }

    pub(super) fn transition_extension_loadout(
        &self,
        request: ExtensionToolLoadoutRequest,
    ) -> ExtensionToolLoadout {
        let mut previous = Vec::new();
        let mut show_mcp_shell = false;
        let mut discovery_warning = None;
        let updated = self.apply_selection(true, |state, settings| {
            show_mcp_shell = settings.show_mcp_shell();
            let current = state
                .tool_loadout
                .as_deref()
                .map_or(&[][..], ComputedToolLoadout::active);
            let (selection, warning) = self.tool_selection.transition(
                settings,
                &state.tool_definitions,
                current,
                ToolLoadoutChange::Extension(request),
            );
            discovery_warning = warning;
            if selection.is_some() {
                previous = current.to_vec();
            }
            selection
        });
        if updated.is_some() {
            self.finish_explicit_selection(&previous);
        }
        let mut view = updated
            .or_else(|| self.tool_loadout())
            .as_deref()
            .map_or_else(ExtensionToolLoadout::default, |loadout| {
                loadout.extension_view(show_mcp_shell)
            });
        view.discovery_warning = discovery_warning;
        view
    }

    fn finish_explicit_selection(&self, previous: &[String]) {
        self.finish_active_selection();
        let active = self.active_tool_names();
        let mut state = self.state.lock();
        let State {
            tool_origins,
            pending_tool_names,
            ..
        } = &mut *state;
        tool_origins.update_explicit_selection(previous, &active, pending_tool_names);
    }

    fn finish_active_selection(&self) {
        let names = self.active_tool_names();
        self.state
            .lock()
            .pending_tool_names
            .retain(|pending| !names.contains(pending));
        self.rebuild_system_prompt();
    }

    pub(super) fn rebuild_system_prompt(&self) {
        let (tool_names, tool_snippets, tool_guidelines, hidden) = {
            let state = self.state.lock();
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
            let (selected, hidden) =
                state
                    .tool_loadout
                    .as_deref()
                    .map_or_else(Default::default, |loadout| {
                        (
                            loadout.base_prompt_tools().to_vec(),
                            loadout.hidden_declarations(),
                        )
                    });
            (
                selected,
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
            host_context: self.settings.lock().host_context_enabled(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            skills,
            context_files,
            custom_prompt,
            append_system_prompt: Some(append.join("\n\n")),
            selected_tools: Some(tool_names),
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
        change_selected_tools: bool,
        messages: Option<&[AgentMessage]>,
        date: Option<DateTime<FixedOffset>>,
    ) -> Result<Option<AgentMessage>, String> {
        let requested = change_selected_tools.then_some(options.selected_tools.as_slice());
        let loadout = self
            .apply_tool_loadout(requested)
            .or_else(|| self.tool_loadout());
        options.selected_tools = loadout
            .as_deref()
            .into_iter()
            .flat_map(ComputedToolLoadout::agent_tools)
            .map(|tool| tool.declaration().name.clone())
            .collect();
        if loadout
            .as_ref()
            .is_some_and(|loadout| loadout.codemode_aliased())
        {
            if let Some(snippet) = options.tool_snippets.get(CODEMODE_TOOL_NAME) {
                options
                    .tool_snippets
                    .insert(JS_REPL_TOOL_NAME.to_owned(), snippet.clone());
            }
            if let Some(guidelines) = options.tool_guidelines.get(CODEMODE_TOOL_NAME) {
                options.tool_guidelines.insert(
                    JS_REPL_TOOL_NAME.to_owned(),
                    guidelines
                        .iter()
                        .map(|line| line.replacen("Use codemode", "Use js_repl", 1))
                        .collect(),
                );
            }
        }
        options.hidden_tools = loadout
            .as_deref()
            .map_or_else(Vec::new, ComputedToolLoadout::hidden_declarations);
        let mut previous = match messages {
            Some(messages) => current_sections(messages),
            None => current_sections(&self.agent.state().messages),
        };
        if date.is_none() && !options.host_context {
            previous.shift_remove(ENVIRONMENT_SECTION);
        }
        let (sections, _) =
            build_prompt_sections(options, date).map_err(|error| error.to_string())?;
        Ok(diff_system_prompt_sections(&previous, &sections).map(system_prompt_patch))
    }

    pub(super) fn environment_section_update(
        messages: &[CoreMessage],
        date: DateTime<FixedOffset>,
    ) -> Option<AgentMessage> {
        let previous = messages
            .iter()
            .rev()
            .filter(|message| message["role"] == "system")
            .find_map(|message| message["sections"].get(ENVIRONMENT_SECTION));
        let section = render_environment_section(date);
        (previous.and_then(serde_json::Value::as_str) != Some(section.as_str())).then(|| {
            system_prompt_patch(IndexMap::from([(
                ENVIRONMENT_SECTION.to_owned(),
                Some(section),
            )]))
        })
    }

    pub(super) fn host_context_updates(
        &self,
        options: &NormalizedBuildSystemPromptOptions,
        messages: &[CoreMessage],
        date: DateTime<FixedOffset>,
    ) -> Result<Vec<AgentMessage>, String> {
        if !options.host_context {
            return Ok(Vec::new());
        }
        let mut shells = options
            .selected_tools
            .iter()
            .filter(|name| is_command_shell_tool(name));
        let shell = match (shells.next(), shells.next()) {
            (Some(shell), None) => shell.as_str(),
            _ => {
                let preferred = self.settings.lock().command_shell_tool();
                self.tool_selection
                    .command_shell(preferred)
                    .unwrap_or(preferred)
                    .as_str()
            }
        };
        let context = ShellContext {
            platform: HostPlatform::current(),
            environment: &self.environment,
            probe: &SystemShellProbe::for_session(&self.environment),
        };
        let config = if shell == ToolName::Powershell.as_str() {
            get_power_shell_config(&context)
        } else {
            let shell_path = self.settings.lock().get_shell_path().ok().flatten();
            get_shell_config(
                &context,
                shell_path.as_deref().map(Path::to_string_lossy).as_deref(),
            )
        };
        let shell = config
            .ok()
            .and_then(|config| {
                Path::new(&config.shell)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.replace(['\r', '\n'], " "))
            })
            .unwrap_or_else(|| "unavailable".to_owned());
        let environment = environment_host_sections(options, &shell, &environment_date(date));
        let (_, harness) =
            build_prompt_sections(options, None).map_err(|error| error.to_string())?;
        let timestamp = now_ms();
        Ok([(ENVIRONMENT_GROUP, environment), (HARNESS_GROUP, harness)]
            .into_iter()
            .filter_map(|(group, sections)| {
                host_context_update(
                    messages.iter().map(|message| &**message),
                    group,
                    &sections,
                    timestamp,
                )
                .and_then(|message| from_core(&message))
            })
            .collect())
    }

    pub(super) fn refresh_tool_registry(&self, options: RefreshOptions) {
        let (generation, has_ui) = {
            let mut state = self.state.lock();
            state.tool_registration_generation += 1;
            (state.tool_registration_generation, state.has_answering_ui())
        };
        let available = |definition: &ToolDefinition| has_ui || !definition.options.requires_ui;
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
            if available(&registered.definition)
                && self
                    .tool_selection
                    .allows_registration(&registered.definition)
            {
                let info = source_for(&registered.extension_path);
                custom.push((registered.definition, info, registered.extension_path));
            }
        }
        for definition in &self.custom_tools {
            if available(definition) && self.tool_selection.allows_registration(definition) {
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
                .filter(|(name, definition)| {
                    available(definition)
                        && self
                            .tool_selection
                            .allows_named_registration(name, definition)
                })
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

        let updated = self.apply_selection(true, |state, settings| {
            if state.tool_registration_generation != generation {
                return None;
            }
            let previous_active = match &state.tool_loadout {
                Some(loadout) => loadout.active().to_vec(),
                None => state.agent_tool_owner.as_ref()?.tool_names(),
            };
            let previous_activated_on_registration = registration_defaults(&state.tool_definitions);
            state.tool_definitions = definitions;
            state.tool_prompt_snippets = snippets;
            state.tool_prompt_guidelines = guidelines;
            state.tool_registry = registry;

            self.tool_selection
                .transition(
                    settings,
                    &state.tool_definitions,
                    &previous_active,
                    ToolLoadoutChange::Registration(RegistrationSelection {
                        requested: options.active_tool_names.as_deref(),
                        extensions: options
                            .include_all_extension_tools
                            .then_some(&wrapped_extension_names),
                        previous_auto_active: &previous_activated_on_registration,
                        pending: &state.pending_tool_names,
                    }),
                )
                .0
        });
        if updated.is_some() {
            self.finish_active_selection();
        }
    }

    pub(super) async fn build_runtime(self: &Arc<Self>, active_tool_names: Vec<String>) {
        let (command_prefix, shell_path, auto_resize_images, bash_settings, shell_mode_tool) = {
            let settings = self.settings.lock();
            (
                settings.get_shell_command_prefix().map(str::to_owned),
                settings
                    .get_shell_path()
                    .ok()
                    .flatten()
                    .map(|path| path.to_string_lossy().into_owned()),
                settings.get_image_auto_resize(),
                effective_bash_settings(&settings.get_settings()).into_owned(),
                settings.command_shell_tool(),
            )
        };
        let command_shell = self.tool_selection.command_shell(shell_mode_tool);
        let commands_enabled = self.base_tools_override.is_none()
            && command_shell.is_some()
            && crate::core::tools::bash::bash_commands_enabled(&bash_settings);
        let definitions: IndexMap<String, Arc<ToolDefinition>> = match &self.base_tools_override {
            Some(override_tools) => override_tools
                .iter()
                .map(|(name, definition)| (name.clone(), Arc::new(definition.clone())))
                .collect(),
            None => {
                let mut no_commands = bash_settings.clone();
                if let Some(settings) = no_commands.as_object_mut() {
                    settings.remove("commands");
                }
                let shell_options = |shell| BashToolOptions {
                    command_prefix: command_prefix.clone(),
                    background_tasks: bash_background_tasks_enabled(&bash_settings),
                    default_timeout_seconds: bash_settings
                        .get("defaultTimeoutSeconds")
                        .and_then(Value::as_f64),
                    description_notes: bash_description_notes(
                        if commands_enabled && command_shell == Some(shell) {
                            &bash_settings
                        } else {
                            &no_commands
                        },
                        &self.environment,
                        shell_path.as_deref(),
                        shell,
                    ),
                    truncation_description: bash_truncation_description(&bash_settings),
                    shell_path: shell_path.clone(),
                    detached_children: self.detached_children.clone(),
                    ..BashToolOptions::default()
                };
                let bash = shell_options(ToolName::Bash);
                let powershell = shell_options(ToolName::Powershell);
                let options = ToolsOptions {
                    read: Some(ReadToolOptions {
                        auto_resize_images: Some(auto_resize_images),
                        ..ReadToolOptions::default()
                    }),
                    bash: Some(bash),
                    powershell: Some(powershell),
                    file_mutation_queue: self.environment.file_mutation_queue(),
                    ..ToolsOptions::default()
                };
                let mut definitions = create_all_tool_definitions(&options);
                let commands = commands_enabled.then(|| {
                    self.bash_commands
                        .get_or_init(|| Arc::new(BashCommands::new(self)))
                        .clone()
                });
                let tasks = Arc::downgrade(&self.shell_tasks);
                definitions.insert(
                    ToolName::Bash,
                    crate::core::tools::bash::bash_tool_definition(
                        options.bash.as_ref(),
                        commands
                            .clone()
                            .filter(|_| command_shell == Some(ToolName::Bash)),
                        tasks.clone(),
                    ),
                );
                definitions.insert(
                    ToolName::Powershell,
                    crate::core::tools::powershell::power_shell_tool_definition(
                        options.powershell.as_ref(),
                        commands.filter(|_| command_shell == Some(ToolName::Powershell)),
                        tasks,
                    ),
                );
                definitions
                    .into_iter()
                    .map(|(name, definition)| (name.as_str().to_owned(), Arc::new(definition)))
                    .collect()
            }
        };
        {
            let mut state = self.state.lock();
            state.base_tool_definitions = definitions;
            state.bash_commands_enabled = commands_enabled;
        }
        self.bind_extension_core().await;
        self.apply_extension_bindings();
        self.refresh_tool_registry(RefreshOptions {
            active_tool_names: Some(active_tool_names),
            include_all_extension_tools: true,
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
        let current = self.active_tool_names();
        let selection = self.apply_selection(true, |state, settings| {
            self.tool_selection.restore(
                settings.mode(),
                &state.tool_definitions,
                &current,
                HistorySelection {
                    messages: &system_messages,
                    modifiers,
                    base_definitions: &state.base_tool_definitions,
                    origins: &mut state.tool_origins,
                    pending: &mut state.pending_tool_names,
                },
            )
        });
        if selection.is_some() {
            self.finish_active_selection();
        }
    }
}

impl super::session::AgentSession {
    pub fn get_active_tool_names(&self) -> Vec<String> {
        self.inner.active_tool_names()
    }

    pub fn get_callable_tool_names(&self) -> Vec<String> {
        self.inner
            .tool_loadout()
            .as_deref()
            .into_iter()
            .flat_map(ComputedToolLoadout::callable_tools)
            .map(|entry| entry.tool.declaration().name.clone())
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
        self.inner.set_active_tools(tool_names);
    }
}

pub struct ToolPreviewConfig {
    pub cwd: String,
    pub docs: PromptDocsPaths,
    pub resources: PromptResources,
    pub selection: ToolSelection,
    pub tools_options: ToolsOptions,
    pub custom_tools: Vec<ToolDefinition>,
    pub context_factory: ToolContextFactory,
}

pub struct ToolPreview {
    policy: ToolSelectionPolicy,
    definitions: IndexMap<String, Arc<ToolDefinition>>,
    registry: IndexMap<String, Arc<AgentTool>>,
    selection: ActiveToolSelection,
    cwd: String,
    docs: PromptDocsPaths,
    resources: PromptResources,
    active: Vec<Arc<AgentTool>>,
}

impl ToolPreview {
    pub fn new(config: ToolPreviewConfig) -> Self {
        let policy = ToolSelectionPolicy::new(
            config.selection.allowed_tool_names.as_deref(),
            config.selection.excluded_tool_names.as_deref(),
            None,
        );
        let definitions: IndexMap<_, _> = create_all_tool_definitions(&config.tools_options)
            .into_values()
            .chain(
                config
                    .custom_tools
                    .into_iter()
                    .map(ToolDefinition::into_ordinary_tool),
            )
            .filter(|definition| policy.allows_registration(definition))
            .map(|definition| (definition.name().to_owned(), Arc::new(definition)))
            .collect();
        let registry: IndexMap<_, _> = definitions
            .iter()
            .map(|(name, definition)| {
                let tool =
                    wrap_tool_definition_with_context(definition, config.context_factory.clone());
                (name.clone(), Arc::new(tool))
            })
            .collect();
        let extensions: Vec<_> = definitions
            .keys()
            .filter(|name| ToolName::parse(name).is_none())
            .cloned()
            .collect();
        let selection = policy.refresh(
            SelectionContext::Preview,
            &definitions,
            &[],
            RegistrationSelection {
                requested: Some(&config.selection.initial_active_tool_names),
                extensions: Some(&extensions),
                previous_auto_active: &HashSet::new(),
                pending: &[],
            },
        );
        let active = selection
            .active
            .iter()
            .map(|name| registry[name].clone())
            .collect();
        Self {
            policy,
            definitions,
            registry,
            selection,
            cwd: config.cwd,
            docs: config.docs,
            resources: config.resources,
            active,
        }
    }

    pub fn set_active_tools_by_name(&mut self, names: &[String]) {
        self.selection = self.policy.select(
            SelectionContext::Preview,
            &self.definitions,
            &self.selection.active,
            names,
        );
        self.active = self
            .selection
            .active
            .iter()
            .map(|name| self.registry[name].clone())
            .collect();
    }

    pub fn get_active_tool_names(&self) -> Vec<String> {
        self.selection.active.clone()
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
        self.definitions.get(name).map(AsRef::as_ref)
    }

    pub fn system_prompt(
        &self,
        date: DateTime<FixedOffset>,
    ) -> Result<String, InvalidSystemPromptSectionName> {
        let tool_snippets = self
            .definitions
            .values()
            .filter_map(|definition| {
                normalize_prompt_snippet(definition.options.prompt_snippet.as_deref())
                    .map(|snippet| (definition.name().to_owned(), snippet))
            })
            .collect();
        let tool_guidelines = self
            .definitions
            .values()
            .filter_map(|definition| {
                let guidelines = normalize_prompt_guidelines(&definition.options.prompt_guidelines);
                (!guidelines.is_empty()).then(|| (definition.name().to_owned(), guidelines))
            })
            .collect();
        let append = &self.resources.append_system_prompt;
        let options = normalize_build_system_prompt_options(BuildSystemPromptOptions {
            cwd: self.cwd.clone(),
            skills: self.resources.skills.clone(),
            context_files: self.resources.context_files.clone(),
            custom_prompt: self.resources.system_prompt.clone(),
            append_system_prompt: (!append.is_empty()).then(|| append.join("\n\n")),
            selected_tools: Some(self.selection.declared.clone()),
            tool_snippets,
            tool_guidelines,
            docs: self.docs.clone(),
            ..BuildSystemPromptOptions::default()
        });
        build_normalized_system_prompt(&options, date)
    }
}
