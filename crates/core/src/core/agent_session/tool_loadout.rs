use std::{collections::HashSet, sync::Arc};

use indexmap::IndexMap;
use pixy_agent::types::AgentTool;
use pixy_ai::{
    types::{Message, Tool},
    utils::transcript::get_current_tools,
};
use serde_json::Value;
use thiserror::Error;

use crate::{
    core::{
        extensions::{CallableTool, ToolDefinition, ToolExposure, ToolLoadout},
        mcp_servers::{McpExposure, ToolNameMatcher, create_tool_name_matcher},
        settings_manager::{SettingsManager, ToolMode, effective_bash_settings},
        tools::{
            ALL_TOOL_NAMES, DEFAULT_ACTIVE_TOOL_NAMES, DEFAULT_DIRECT_TOOL_NAMES, ToolName,
            bash::bash_commands_enabled, is_command_shell_tool,
        },
    },
    extensions::{
        codemode::tool::{CODEMODE_TOOL_NAME, JS_REPL_TOOL_NAME},
        tool_search::tool::TOOL_SEARCH_TOOL_NAME,
    },
    utils::shell::{ShellContext, get_shell_config},
};

use super::AgentSessionConfig;

pub const DEFAULT_TOOL_NAMES: &[&str] = &{
    let [read, bash, edit, write, grep, find, webfetch] = DEFAULT_ACTIVE_TOOL_NAMES;
    [
        read,
        bash,
        edit,
        write,
        grep,
        find,
        webfetch,
        CODEMODE_TOOL_NAME,
    ]
};

pub fn is_tool_modifier(entry: &str) -> bool {
    entry.starts_with(['+', '-'])
}

pub fn get_tool_list_error(entries: &[String]) -> Option<String> {
    let modifiers: Vec<_> = entries
        .iter()
        .filter(|entry| is_tool_modifier(entry))
        .collect();
    if modifiers.is_empty() {
        return None;
    }
    if modifiers.len() != entries.len() {
        return Some("tool names cannot be mixed with +name or -name entries".to_owned());
    }
    modifiers
        .iter()
        .find(|entry| entry.contains('*'))
        .map(|pattern| {
            format!("+name and -name entries take exact tool names, not patterns: {pattern}")
        })
}

pub fn apply_tool_modifiers(base: &[String], entries: &[String]) -> Vec<String> {
    let mut tools = base.to_vec();
    for entry in entries.iter().filter(|entry| is_tool_modifier(entry)) {
        let (sign, name) = entry.split_at(1);
        let index = tools.iter().position(|tool| tool == name);
        match (sign, index) {
            ("+", None) if !name.is_empty() => tools.push(name.to_owned()),
            ("-", Some(index)) => {
                tools.remove(index);
            }
            _ => {}
        }
    }
    tools
}

fn resolve_default_tools(base: &[&str], entries: &[String]) -> Vec<String> {
    let mut tools: Vec<_> = entries
        .iter()
        .filter(|entry| !is_tool_modifier(entry))
        .cloned()
        .collect();
    if tools.is_empty() && !entries.is_empty() {
        tools = base.iter().map(|name| (*name).to_owned()).collect();
    }
    apply_tool_modifiers(&tools, entries)
}

pub(crate) fn merge_default_tool_entries(
    base: Option<&Value>,
    overrides: Option<&Value>,
) -> Option<Value> {
    let base = base?.as_array()?;
    let overrides = overrides?.as_array()?;
    overrides
        .iter()
        .all(|entry| entry.as_str().is_some_and(is_tool_modifier))
        .then(|| Value::Array(base.iter().chain(overrides).cloned().collect()))
}

pub fn shell_mode_tool(context: &ShellContext<'_>, shell_path: Option<&str>) -> ToolName {
    if context.platform.is_windows() && get_shell_config(context, shell_path).is_err() {
        ToolName::Powershell
    } else {
        ToolName::Bash
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoTools {
    All,
    Builtin,
}

#[derive(Clone, Debug, Default)]
pub struct ToolSelectionOptions {
    pub no_tools: Option<NoTools>,
    pub tools: Option<Vec<String>>,
    pub exclude_tools: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolSelection {
    pub initial_active_tool_names: Vec<String>,
    pub uses_default_tools: bool,
    pub default_tool_modifiers: Vec<String>,
    pub allowed_tool_names: Option<Vec<String>>,
    pub excluded_tool_names: Option<Vec<String>>,
}

#[derive(Debug, Error, Eq, PartialEq)]
#[error("Invalid tools option: {0}")]
pub struct InvalidToolsOption(pub String);

pub fn resolve_tool_selection(
    settings: &SettingsManager,
    options: &ToolSelectionOptions,
) -> Result<ToolSelection, InvalidToolsOption> {
    if let Some(error) = options.tools.as_deref().and_then(get_tool_list_error) {
        return Err(InvalidToolsOption(error));
    }
    let default_tool_names: Vec<String> = if options.no_tools.is_some() {
        Vec::new()
    } else {
        settings.tool_defaults().selected()
    };
    let tool_modifiers = options
        .tools
        .as_ref()
        .filter(|tools| tools.iter().any(|entry| is_tool_modifier(entry)));
    let selected_tool_names = match tool_modifiers {
        Some(modifiers) => Some(apply_tool_modifiers(&default_tool_names, modifiers)),
        None => options.tools.clone(),
    };
    let allowed_tool_names = if tool_modifiers.is_some() {
        if options.no_tools == Some(NoTools::All) {
            selected_tool_names.clone()
        } else {
            None
        }
    } else {
        options
            .tools
            .clone()
            .or_else(|| (options.no_tools == Some(NoTools::All)).then(Vec::new))
    };
    let excluded = options
        .exclude_tools
        .as_deref()
        .map(create_tool_name_matcher);
    let initial_active_tool_names = selected_tool_names
        .unwrap_or(default_tool_names)
        .into_iter()
        .filter(|name| !excluded.as_ref().is_some_and(|matcher| matcher(name)))
        .collect();
    Ok(ToolSelection {
        initial_active_tool_names,
        uses_default_tools: (options.tools.is_none() || tool_modifiers.is_some())
            && options.no_tools.is_none(),
        default_tool_modifiers: tool_modifiers.cloned().unwrap_or_default(),
        allowed_tool_names,
        excluded_tool_names: options.exclude_tools.clone(),
    })
}

fn is_model_tool_in_mode(mode: ToolMode, name: &str, is_mcp: bool) -> bool {
    match mode {
        ToolMode::Codemode | ToolMode::Direct => true,
        ToolMode::Shell => name != CODEMODE_TOOL_NAME && !is_mcp,
    }
}

pub(crate) struct ToolDefaults {
    mode: ToolMode,
    shell: ToolName,
    entries: Option<Vec<String>>,
}

impl ToolDefaults {
    pub(crate) fn new(mode: ToolMode, shell: ToolName, entries: Option<Vec<String>>) -> Self {
        Self {
            mode,
            shell,
            entries,
        }
    }

    fn mode_names(&self) -> &'static [&'static str] {
        const BASH: &[&str] = &[ToolName::Bash.as_str()];
        const POWERSHELL: &[&str] = &[ToolName::Powershell.as_str()];

        match self.mode {
            ToolMode::Codemode => DEFAULT_TOOL_NAMES,
            ToolMode::Direct => &DEFAULT_DIRECT_TOOL_NAMES,
            ToolMode::Shell if self.shell == ToolName::Powershell => POWERSHELL,
            ToolMode::Shell => BASH,
        }
    }

    pub(crate) fn configured(&self) -> Option<Vec<String>> {
        self.resolve(self.mode_names())
    }

    fn selected(&self) -> Vec<String> {
        self.configured().unwrap_or_else(|| {
            self.mode_names()
                .iter()
                .map(|name| (*name).to_owned())
                .collect()
        })
    }

    fn explicit(&self, modifiers: &[String]) -> Vec<String> {
        apply_tool_modifiers(&self.resolve(&[]).unwrap_or_default(), modifiers)
    }

    fn resolve(&self, base: &[&str]) -> Option<Vec<String>> {
        self.entries
            .as_deref()
            .map(|entries| resolve_default_tools(base, entries))
    }
}

pub(super) struct ToolSelectionPolicy {
    allowed: Option<ToolNameMatcher>,
    excluded: Option<ToolNameMatcher>,
    allowlist_filters_mcp: bool,
    default_modifiers: Option<Vec<String>>,
}

#[derive(Default)]
pub(super) struct ToolOrigins {
    mode_defaults: HashSet<String>,
    restored: HashSet<String>,
}

#[derive(Clone, Copy)]
pub(super) enum SelectionContext {
    Session(ToolMode),
    Preview,
}

pub(super) struct RegistrationSelection<'a> {
    pub requested: Option<&'a [String]>,
    pub extensions: Option<&'a [String]>,
    pub previous_auto_active: &'a HashSet<String>,
    pub pending: &'a [String],
}

pub enum ExtensionToolLoadoutRequest {
    View,
    SearchMatches(Vec<String>),
    DiscoverMcp {
        exposures: HashSet<McpExposure>,
        auto_enable_codemode: bool,
    },
    McpExposureChanged(HashSet<String>),
    McpResourceExposureChanged {
        previous: Option<McpExposure>,
        tools: Vec<String>,
    },
}

#[derive(Default)]
pub struct ExtensionToolLoadout {
    pub(crate) search_candidates: Vec<Arc<ToolDefinition>>,
    pub(crate) mcp_shell: Option<String>,
    pub(crate) discovery_warning: Option<McpDiscoveryWarning>,
}

pub(crate) enum McpDiscoveryWarning {
    Unreachable,
    CodemodeAutoEnableDisabled,
}

pub(super) enum ToolLoadoutChange<'a> {
    Registration(RegistrationSelection<'a>),
    Explicit(Option<&'a [String]>),
    Extension(ExtensionToolLoadoutRequest),
}

pub(crate) fn mcp_tool_exposure(exposure: McpExposure) -> ToolExposure {
    match exposure {
        McpExposure::Codemode | McpExposure::Deferred => ToolExposure::Deferred,
        McpExposure::Direct => ToolExposure::Direct,
        McpExposure::Hidden => ToolExposure::Hidden,
    }
}

pub(crate) fn mcp_resource_exposure(exposures: &HashSet<McpExposure>) -> McpExposure {
    [
        McpExposure::Direct,
        McpExposure::Codemode,
        McpExposure::Deferred,
    ]
    .into_iter()
    .find(|candidate| exposures.contains(candidate))
    .unwrap_or(McpExposure::Hidden)
}

pub(super) struct HistorySelection<'a> {
    pub messages: &'a [Message],
    pub modifiers: &'a [String],
    pub base_definitions: &'a IndexMap<String, Arc<ToolDefinition>>,
    pub origins: &'a mut ToolOrigins,
    pub pending: &'a mut Vec<String>,
}

pub(super) struct ActiveToolSelection {
    pub active: Vec<String>,
    pub declared: Vec<String>,
}

impl ActiveToolSelection {
    pub(super) fn hide_declarations(&mut self, hidden: &HashSet<String>) {
        self.declared.retain(|name| !hidden.contains(name));
    }
}

pub(super) struct LoadoutSettings {
    mode: ToolMode,
    direct: HashSet<String>,
    persistent: bool,
    shell_commands: bool,
}

impl LoadoutSettings {
    fn new(mode: ToolMode, experimental: Option<&Value>, persistent: bool) -> Self {
        let direct = experimental
            .filter(|_| mode == ToolMode::Codemode)
            .and_then(|settings| settings.pointer("/codemode/direct"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        Self {
            mode,
            direct,
            persistent,
            shell_commands: false,
        }
    }

    pub(super) fn read(settings: &SettingsManager) -> Self {
        let configured = settings.get_settings();
        let mut loadout = Self::new(
            settings.get_tool_mode(),
            configured.get("experimental"),
            settings.codemode_persistent(),
        );
        loadout.shell_commands = bash_commands_enabled(&effective_bash_settings(&configured));
        loadout
    }

    pub(super) fn mode(&self) -> ToolMode {
        self.mode
    }

    pub(super) fn show_mcp_shell(&self) -> bool {
        self.mode == ToolMode::Shell && self.shell_commands
    }

    fn is_script_callable(&self, name: &str, declared: &HashSet<&str>) -> bool {
        name != CODEMODE_TOOL_NAME
            && !(declared.contains(name)
                && (self.mode == ToolMode::Direct || self.direct.contains(name)))
    }

    fn codemode_loadout(
        &self,
        declared: &HashSet<&str>,
        callable: Vec<Arc<ToolDefinition>>,
    ) -> CodemodeLoadout {
        let in_direct_mode = self.mode == ToolMode::Direct;
        CodemodeLoadout {
            callable,
            in_direct_mode,
            direct_call_notice: in_direct_mode
                || self
                    .direct
                    .iter()
                    .any(|name| declared.contains(name.as_str())),
            hide_direct: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct CodemodeLoadout {
    callable: Vec<Arc<ToolDefinition>>,
    in_direct_mode: bool,
    direct_call_notice: bool,
    hide_direct: Option<Vec<String>>,
}

impl CodemodeLoadout {
    pub(crate) fn callable(&self) -> &[Arc<ToolDefinition>] {
        &self.callable
    }

    pub(crate) fn in_direct_mode(&self) -> bool {
        self.in_direct_mode
    }

    pub(crate) fn direct_call_notice(&self) -> bool {
        self.direct_call_notice
    }

    pub(crate) fn hidden_direct_tools(&self) -> Option<&[String]> {
        self.hide_direct.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn for_description_test(
        settings: &serde_json::Map<String, Value>,
        loadout: &ToolLoadout,
    ) -> Self {
        let settings = LoadoutSettings::new(
            ToolMode::from_settings(settings),
            settings.get("experimental"),
            false,
        );
        let declared = loadout.declared.iter().map(|tool| tool.name()).collect();
        let callable = loadout
            .callable
            .iter()
            .filter(|tool| settings.is_script_callable(tool.name(), &declared))
            .cloned()
            .collect();
        settings.codemode_loadout(&declared, callable)
    }
}

pub(super) struct ComputedToolLoadout {
    active: Vec<String>,
    base_prompt_tools: Vec<String>,
    agent_tools: Vec<Arc<AgentTool>>,
    model_declarations: IndexMap<String, Option<Arc<Tool>>>,
    callable: Vec<CallableTool>,
    codemode: Vec<CallableTool>,
    shell: Vec<CallableTool>,
    search_candidates: Vec<Arc<ToolDefinition>>,
    reaching_shell: Option<String>,
    aliased: bool,
}

impl ComputedToolLoadout {
    pub(super) fn active(&self) -> &[String] {
        &self.active
    }

    pub(super) fn base_prompt_tools(&self) -> &[String] {
        &self.base_prompt_tools
    }

    pub(super) fn agent_tools(&self) -> &[Arc<AgentTool>] {
        &self.agent_tools
    }

    #[cfg(test)]
    fn model_declarations(&self) -> Vec<&Arc<Tool>> {
        self.model_declarations
            .values()
            .filter_map(Option::as_ref)
            .collect()
    }

    pub(super) fn hides_declaration(&self, name: &str) -> bool {
        self.model_declarations
            .get(name)
            .is_some_and(Option::is_none)
    }

    pub(super) fn has_hidden_declarations(&self) -> bool {
        self.model_declarations.values().any(Option::is_none)
    }

    pub(super) fn hidden_declarations(&self) -> Vec<String> {
        let mut hidden: Vec<_> = self
            .model_declarations
            .iter()
            .filter_map(|(name, declaration)| declaration.is_none().then_some(name.clone()))
            .collect();
        hidden.sort();
        hidden
    }

    pub(super) fn callable_tools(&self) -> &[CallableTool] {
        &self.callable
    }

    pub(super) fn codemode_tools(&self) -> &[CallableTool] {
        &self.codemode
    }

    pub(super) fn shell_tools(&self) -> &[CallableTool] {
        &self.shell
    }

    pub(super) fn extension_view(&self, show_mcp_shell: bool) -> ExtensionToolLoadout {
        ExtensionToolLoadout {
            search_candidates: self.search_candidates.clone(),
            mcp_shell: self.reaching_shell.clone().filter(|_| show_mcp_shell),
            discovery_warning: None,
        }
    }

    pub(super) fn codemode_aliased(&self) -> bool {
        self.aliased
    }

    pub(super) fn registered_name<'a>(&self, name: &'a str) -> &'a str {
        registered_name(self.aliased, name)
    }
}

fn registered_name(aliased: bool, name: &str) -> &str {
    if aliased && name == JS_REPL_TOOL_NAME {
        CODEMODE_TOOL_NAME
    } else {
        name
    }
}

fn reaches_tools<T: AsRef<ToolDefinition>>(definitions: &IndexMap<String, T>, name: &str) -> bool {
    definitions
        .values()
        .map(AsRef::as_ref)
        .any(|tool| tool.name() == name && tool.options.reaches_tools.is_some())
}

fn reaching_shell<'a, T: AsRef<ToolDefinition>>(
    definitions: &IndexMap<String, T>,
    active: &'a [String],
) -> Option<&'a String> {
    active
        .iter()
        .find(|name| is_command_shell_tool(name) && reaches_tools(definitions, name))
}

fn with_declaration(tool: &AgentTool, description: String, alias: Option<&str>) -> AgentTool {
    let mut declaration = (**tool.declaration()).clone();
    declaration.description = description;
    if let Some(name) = alias {
        declaration.name = name.to_owned();
    }
    let mut next = AgentTool::new(declaration, tool.label.clone(), tool.execute.clone());
    next.output_schema = tool.output_schema.clone();
    next.replay = tool.replay;
    next.execution_mode = tool.execution_mode;
    next.prepare_arguments = tool.prepare_arguments.clone();
    next
}

impl ToolSelectionPolicy {
    pub(super) fn complete(
        &self,
        mut selection: ActiveToolSelection,
        definitions: &IndexMap<String, Arc<ToolDefinition>>,
        registry: &IndexMap<String, Arc<AgentTool>>,
        settings: &LoadoutSettings,
        shell_enabled: bool,
    ) -> ComputedToolLoadout {
        let mut agent_tools: Vec<_> = selection
            .active
            .iter()
            .filter_map(|name| registry.get(name).cloned())
            .collect();
        let hooks: Vec<_> = agent_tools
            .iter()
            .filter_map(|tool| definitions.get(&tool.declaration().name))
            .filter(|definition| {
                definition.options.prepare_loadout.is_some()
                    || definition.options.describe_loadout.is_some()
            })
            .collect();
        let mut hook_loadout = ToolLoadout {
            declared: selection
                .active
                .iter()
                .filter_map(|name| definitions.get(name).cloned())
                .collect(),
            ..Default::default()
        };
        let mut callable = Vec::new();
        let mut shell = Vec::new();
        for (name, tool) in registry {
            let definition = &definitions[name];
            hook_loadout.registered.push(definition.clone());
            if shell_enabled
                && self.matches_allowlist(name)
                && !is_command_shell_tool(name)
                && name != CODEMODE_TOOL_NAME
                && matches!(
                    definition.options.exposure,
                    ToolExposure::Direct | ToolExposure::Deferred | ToolExposure::Codemode
                )
            {
                shell.push(CallableTool {
                    tool: tool.clone(),
                    mcp_identity: definition.mcp_identity().cloned(),
                });
            }

            let name = &tool.declaration().name;
            let definition = definitions.get(name);
            let exposure = definition.map_or(ToolExposure::Direct, |definition| {
                definition.options.exposure
            });
            let mcp_identity = definition.and_then(|definition| definition.mcp_identity());
            if is_model_tool_in_mode(settings.mode, name, mcp_identity.is_some())
                && match exposure {
                    ToolExposure::Codemode | ToolExposure::Deferred => true,
                    ToolExposure::Direct => selection.declared.contains(name),
                    _ => false,
                }
            {
                hook_loadout.callable.extend(definition.cloned());
                callable.push(CallableTool {
                    tool: tool.clone(),
                    mcp_identity: mcp_identity.cloned(),
                });
            }
        }
        if settings.mode == ToolMode::Codemode {
            hook_loadout.codemode.hide_direct = Some(
                hook_loadout
                    .declared
                    .iter()
                    .filter(|tool| {
                        tool.options.exposure == ToolExposure::Direct
                            && !settings.direct.contains(tool.name())
                    })
                    .map(|tool| tool.name().to_owned())
                    .collect(),
            );
        }
        let mut descriptions = IndexMap::new();
        let mut hidden = HashSet::new();
        for definition in &hooks {
            if let Some(prepare) = &definition.options.prepare_loadout
                && let Some(changes) = prepare(&hook_loadout)
            {
                descriptions.extend(changes.descriptions);
                hidden.extend(changes.hidden_declarations);
            }
        }
        selection.hide_declarations(&hidden);
        hook_loadout
            .declared
            .retain(|tool| !hidden.contains(tool.name()));
        let declared: HashSet<&str> = selection.declared.iter().map(String::as_str).collect();
        let mut codemode: Vec<_> = callable
            .iter()
            .filter(|entry| settings.is_script_callable(&entry.tool.declaration().name, &declared))
            .cloned()
            .collect();
        hook_loadout.codemode = settings.codemode_loadout(
            &declared,
            codemode
                .iter()
                .filter_map(|entry| definitions.get(&entry.tool.declaration().name).cloned())
                .collect(),
        );
        for definition in &hooks {
            if let Some(describe) = &definition.options.describe_loadout {
                descriptions
                    .entry(definition.name().to_owned())
                    .or_insert_with(|| describe(&hook_loadout));
            }
        }

        let mut aliased = false;
        let can_alias = settings.persistent && !declared.contains(JS_REPL_TOOL_NAME);
        for tool in &mut agent_tools {
            let name = tool.declaration().name.as_str();
            if let Some(description) = descriptions.shift_remove(name) {
                let alias = (can_alias && name == CODEMODE_TOOL_NAME).then_some(JS_REPL_TOOL_NAME);
                aliased |= alias.is_some();
                *tool = Arc::new(with_declaration(tool, description, alias));
            }
        }
        let mut model_declarations: IndexMap<_, _> = agent_tools
            .iter()
            .map(|tool| {
                let declaration = tool.declaration();
                (declaration.name.clone(), Some(declaration.clone()))
            })
            .collect();
        model_declarations.extend(hidden.into_iter().map(|name| (name, None)));

        if aliased
            && definitions
                .get(JS_REPL_TOOL_NAME)
                .is_none_or(|definition| definition.options.exposure == ToolExposure::Direct)
        {
            callable.retain(|entry| entry.tool.declaration().name != JS_REPL_TOOL_NAME);
            codemode.retain(|entry| entry.tool.declaration().name != JS_REPL_TOOL_NAME);
        }
        let active: Vec<_> = agent_tools
            .iter()
            .map(|tool| registered_name(aliased, &tool.declaration().name).to_owned())
            .collect();
        let base_prompt_tools = active
            .iter()
            .filter(|name| registry.contains_key(*name))
            .cloned()
            .collect();
        let search_candidates = definitions
            .values()
            .filter(|tool| {
                matches!(
                    tool.options.exposure,
                    ToolExposure::Codemode | ToolExposure::Deferred
                ) && !active.iter().any(|name| name == tool.name())
            })
            .cloned()
            .collect();
        let reaching_shell = reaching_shell(definitions, &active).cloned();
        ComputedToolLoadout {
            active,
            base_prompt_tools,
            agent_tools,
            model_declarations,
            callable,
            codemode,
            shell,
            search_candidates,
            reaching_shell,
            aliased,
        }
    }

    pub(super) fn new(
        allowed: Option<&[String]>,
        excluded: Option<&[String]>,
        default_modifiers: Option<Vec<String>>,
    ) -> Self {
        Self {
            allowed: allowed.map(create_tool_name_matcher),
            excluded: excluded.map(create_tool_name_matcher),
            allowlist_filters_mcp: allowed.is_some_and(|names| {
                names.is_empty() || names.iter().any(|entry| entry.starts_with("mcp__"))
            }),
            default_modifiers,
        }
    }

    pub(super) fn for_session(config: &AgentSessionConfig) -> Self {
        let uses_defaults = config.uses_default_tools
            || (config.initial_active_tool_names.is_none() && config.base_tools_override.is_none());
        Self::new(
            config.allowed_tool_names.as_deref(),
            config.excluded_tool_names.as_deref(),
            uses_defaults.then(|| config.default_tool_modifiers.clone()),
        )
    }

    pub(super) fn default_modifiers(&self) -> Option<&[String]> {
        self.default_modifiers.as_deref()
    }

    pub(super) fn start(
        &self,
        defaults: &ToolDefaults,
        requested: Option<Vec<String>>,
        base_override: Option<&IndexMap<String, ToolDefinition>>,
    ) -> (Vec<String>, ToolOrigins) {
        let explicit_request = requested.is_some();
        let selected = requested.unwrap_or_else(|| defaults.selected());
        let mut origins = ToolOrigins::default();
        if let Some(modifiers) = self.default_modifiers() {
            let explicit = defaults.explicit(modifiers);
            origins.mode_defaults.extend(
                selected
                    .iter()
                    .filter(|name| {
                        defaults.mode_names().contains(&name.as_str()) && !explicit.contains(name)
                    })
                    .cloned(),
            );
        }
        let requested = match base_override.filter(|_| !explicit_request) {
            Some(tools) => tools.keys().cloned().collect(),
            None => selected,
        };
        (requested, origins)
    }

    fn allows(&self, name: &str, allow_mcp_exemption: bool) -> bool {
        !self
            .excluded
            .as_ref()
            .is_some_and(|excluded| excluded(name))
            && (self.matches_allowlist(name)
                || (!self.allowlist_filters_mcp && allow_mcp_exemption))
    }

    pub(super) fn allows_registration(&self, definition: &ToolDefinition) -> bool {
        self.allows_named_registration(definition.name(), definition)
    }

    pub(super) fn allows_named_registration(
        &self,
        name: &str,
        definition: &ToolDefinition,
    ) -> bool {
        self.allows(name, definition.mcp_identity().is_some())
    }

    pub(super) fn matches_allowlist(&self, name: &str) -> bool {
        self.allowed.as_ref().is_none_or(|allowed| allowed(name))
    }

    pub(super) fn command_shell(&self, preferred: ToolName) -> Option<ToolName> {
        std::iter::once(preferred)
            .chain(ALL_TOOL_NAMES)
            .find(|name| is_command_shell_tool(name.as_str()) && self.allows(name.as_str(), false))
    }

    pub(super) fn transition<T: AsRef<ToolDefinition>>(
        &self,
        settings: &LoadoutSettings,
        registered: &IndexMap<String, T>,
        current: &[String],
        change: ToolLoadoutChange<'_>,
    ) -> (Option<ActiveToolSelection>, Option<McpDiscoveryWarning>) {
        let context = SelectionContext::Session(settings.mode);
        let requested = match change {
            ToolLoadoutChange::Registration(source) => {
                return (
                    Some(self.refresh(context, registered, current, source)),
                    None,
                );
            }
            ToolLoadoutChange::Explicit(names) => {
                return (
                    Some(self.select(context, registered, current, names.unwrap_or(current))),
                    None,
                );
            }
            ToolLoadoutChange::Extension(request) => match request {
                ExtensionToolLoadoutRequest::View => return (None, None),
                ExtensionToolLoadoutRequest::SearchMatches(mut matches) => {
                    matches.splice(..0, current.iter().cloned());
                    matches
                }
                ExtensionToolLoadoutRequest::McpExposureChanged(tools) => current
                    .iter()
                    .filter(|name| {
                        !tools.contains(*name)
                            || registered.get(*name).is_none_or(|tool| {
                                tool.as_ref().options.exposure == ToolExposure::Direct
                            })
                    })
                    .cloned()
                    .collect(),
                ExtensionToolLoadoutRequest::McpResourceExposureChanged {
                    previous: Some(McpExposure::Direct),
                    tools,
                } => current
                    .iter()
                    .filter(|name| !tools.contains(name))
                    .cloned()
                    .collect(),
                ExtensionToolLoadoutRequest::McpResourceExposureChanged { .. } => {
                    return (None, None);
                }
                ExtensionToolLoadoutRequest::DiscoverMcp {
                    exposures,
                    auto_enable_codemode,
                } => {
                    let (requested, warning) = mcp_discovery(
                        registered,
                        current,
                        settings,
                        &exposures,
                        auto_enable_codemode,
                    );
                    return (
                        requested.map(|names| self.select(context, registered, current, &names)),
                        warning,
                    );
                }
            },
        };
        (
            Some(self.select(context, registered, current, &requested)),
            None,
        )
    }

    pub(super) fn select<T: AsRef<ToolDefinition>>(
        &self,
        context: SelectionContext,
        registered: &IndexMap<String, T>,
        current: &[String],
        requested: &[String],
    ) -> ActiveToolSelection {
        let mut active = Vec::new();
        let mut declared = Vec::new();
        for name in current
            .iter()
            .filter(|name| requested.contains(name))
            .chain(requested)
        {
            let Some(definition) = registered.get(name).map(AsRef::as_ref) else {
                continue;
            };
            let eligible = match context {
                SelectionContext::Preview => true,
                SelectionContext::Session(mode) => {
                    let is_mcp = definition.mcp_identity().is_some();
                    let exposure = definition.options.exposure;
                    is_model_tool_in_mode(mode, name, is_mcp)
                        && exposure != ToolExposure::Hidden
                        && (self.matches_allowlist(name)
                            || !is_mcp
                            || (exposure != ToolExposure::Direct
                                && registered.contains_key(TOOL_SEARCH_TOOL_NAME)))
                }
            };
            if eligible && !active.contains(name) {
                active.push(name.clone());
                declared.push(definition.name().to_owned());
            }
        }
        ActiveToolSelection { active, declared }
    }

    pub(super) fn refresh<T: AsRef<ToolDefinition>>(
        &self,
        context: SelectionContext,
        registered: &IndexMap<String, T>,
        current: &[String],
        source: RegistrationSelection<'_>,
    ) -> ActiveToolSelection {
        let mut requested: Vec<String> = source
            .requested
            .unwrap_or(current)
            .iter()
            .filter(|name| {
                self.allows(
                    name,
                    registered
                        .get(*name)
                        .is_some_and(|tool| tool.as_ref().mcp_identity().is_some()),
                )
            })
            .cloned()
            .collect();
        if let Some(allowed) = &self.allowed {
            requested.extend(
                registered
                    .iter()
                    .filter(|(name, tool)| {
                        allowed(name)
                            && (matches!(context, SelectionContext::Preview)
                                || is_declarable(tool.as_ref().options.exposure))
                    })
                    .map(|(name, _)| name.clone()),
            );
        } else if let Some(extensions) = source.extensions {
            requested.extend(
                extensions
                    .iter()
                    .filter(|name| {
                        registered.get(*name).is_some_and(|tool| {
                            matches!(context, SelectionContext::Preview)
                                || is_activated_on_registration(tool.as_ref())
                        })
                    })
                    .cloned(),
            );
        } else if source.requested.is_none() {
            requested.extend(
                registered
                    .iter()
                    .filter(|(name, tool)| {
                        !source.previous_auto_active.contains(*name)
                            && is_activated_on_registration(tool.as_ref())
                    })
                    .map(|(name, _)| name.clone()),
            );
        }
        requested.extend_from_slice(source.pending);
        self.select(context, registered, current, &requested)
    }

    pub(super) fn restore<T: AsRef<ToolDefinition>>(
        &self,
        mode: ToolMode,
        registered: &IndexMap<String, T>,
        current: &[String],
        source: HistorySelection<'_>,
    ) -> Option<ActiveToolSelection> {
        source.pending.clear();
        source.origins.restored.clear();
        if source.messages.is_empty() {
            return None;
        }
        let mentioned: HashSet<&str> = source
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::System(system) => Some(system),
                _ => None,
            })
            .flat_map(|system| {
                system
                    .tools_added
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .chain(system.tools_removed.iter().map(|tool| tool.name.as_str()))
            })
            .collect();
        let codemode_registered = registered.contains_key(CODEMODE_TOOL_NAME)
            && !registered.contains_key(JS_REPL_TOOL_NAME);
        let recorded: Vec<String> = get_current_tools(source.messages.iter())
            .iter()
            .map(|tool| {
                if codemode_registered && tool.name == JS_REPL_TOOL_NAME {
                    CODEMODE_TOOL_NAME.to_owned()
                } else {
                    tool.name.clone()
                }
            })
            .collect();
        let new_tools = registered
            .iter()
            .filter(|(name, tool)| {
                !mentioned.contains(name.as_str())
                    && !source.base_definitions.contains_key(*name)
                    && is_activated_on_registration(tool.as_ref())
            })
            .map(|(name, _)| name.clone());
        let candidates: Vec<_> = recorded.iter().cloned().chain(new_tools).collect();
        let requested = apply_tool_modifiers(&candidates, source.modifiers);
        source.pending.extend(
            requested
                .iter()
                .filter(|name| {
                    let possibly_mcp = registered
                        .get(*name)
                        .is_none_or(|tool| tool.as_ref().mcp_identity().is_some());
                    self.allows(name, possibly_mcp)
                })
                .cloned(),
        );
        source.origins.restored = apply_tool_modifiers(&recorded, source.modifiers)
            .into_iter()
            .collect();
        source.origins.mode_defaults.clear();

        Some(self.select(
            SelectionContext::Session(mode),
            registered,
            current,
            &requested,
        ))
    }

    pub(super) fn reload(
        &self,
        previous: &ToolDefaults,
        next: &ToolDefaults,
        origins: &mut ToolOrigins,
        pending: &mut Vec<String>,
        current: &[String],
    ) -> Vec<String> {
        let modifiers = self.default_modifiers().unwrap_or_default();
        let mut added = Vec::new();
        if self.default_modifiers().is_some() {
            let previous: HashSet<_> = apply_tool_modifiers(&previous.selected(), modifiers)
                .into_iter()
                .collect();
            added.extend(
                apply_tool_modifiers(&next.selected(), modifiers)
                    .into_iter()
                    .filter(|name| !previous.contains(name)),
            );
        }
        let explicit = next.explicit(modifiers);
        let mut active = current.to_vec();
        origins
            .mode_defaults
            .retain(|name| !explicit.contains(name));
        if previous.mode != next.mode {
            let dropped: HashSet<_> = origins
                .mode_defaults
                .extract_if(|name| !next.mode_names().contains(&name.as_str()))
                .collect();
            active.retain(|name| !dropped.contains(name));
            pending.retain(|name| !dropped.contains(name));
        }
        for name in &added {
            if !active.contains(name) && !pending.contains(name) && !explicit.contains(name) {
                origins.mode_defaults.insert(name.clone());
            }
        }
        for name in &active {
            if !pending.contains(name) {
                pending.push(name.clone());
            }
        }
        origins.restored = active.iter().cloned().collect();
        active.extend(added);
        active
    }
}

impl ToolOrigins {
    pub(super) fn update_explicit_selection(
        &mut self,
        previous: &[String],
        active: &[String],
        pending: &mut Vec<String>,
    ) {
        self.mode_defaults
            .retain(|name| active.contains(name) && previous.contains(name));
        if previous
            .iter()
            .any(|name| !active.contains(name) && self.restored.contains(name))
        {
            pending.clear();
        }
    }
}

fn is_declarable(exposure: ToolExposure) -> bool {
    matches!(exposure, ToolExposure::Direct | ToolExposure::ModelOnly)
}

fn is_activated_on_registration(tool: &ToolDefinition) -> bool {
    is_declarable(tool.options.exposure) && tool.options.default_active != Some(false)
}

pub(super) fn registration_defaults<T: AsRef<ToolDefinition>>(
    definitions: &IndexMap<String, T>,
) -> HashSet<String> {
    definitions
        .iter()
        .filter(|(_, tool)| is_activated_on_registration(tool.as_ref()))
        .map(|(name, _)| name.clone())
        .collect()
}

fn mcp_discovery<T: AsRef<ToolDefinition>>(
    registered: &IndexMap<String, T>,
    current: &[String],
    settings: &LoadoutSettings,
    exposures: &HashSet<McpExposure>,
    auto_enable_codemode: bool,
) -> (Option<Vec<String>>, Option<McpDiscoveryWarning>) {
    let needs_codemode = exposures.contains(&McpExposure::Codemode);
    let needs_tool_search = exposures.contains(&McpExposure::Deferred);
    if settings.mode == ToolMode::Shell
        || (!needs_codemode && !needs_tool_search)
        || (settings.shell_commands && reaching_shell(registered, current).is_some())
    {
        return (None, None);
    }
    let has_codemode = reaches_tools(registered, CODEMODE_TOOL_NAME);
    let has_tool_search = reaches_tools(registered, TOOL_SEARCH_TOOL_NAME);
    let is_active = |name| current.iter().any(|active| active == name);
    let can_activate_codemode = needs_codemode && has_codemode && auto_enable_codemode;
    let can_activate_tool_search = needs_tool_search && has_tool_search;
    let additions = [
        (CODEMODE_TOOL_NAME, can_activate_codemode),
        (TOOL_SEARCH_TOOL_NAME, can_activate_tool_search),
    ]
    .into_iter()
    .filter(|(name, activate)| *activate && !is_active(*name))
    .map(|(name, _)| name.to_owned())
    .collect::<Vec<_>>();
    let warning = if (has_codemode && (is_active(CODEMODE_TOOL_NAME) || can_activate_codemode))
        || (has_tool_search && (is_active(TOOL_SEARCH_TOOL_NAME) || can_activate_tool_search))
    {
        None
    } else if needs_codemode && has_codemode && !auto_enable_codemode {
        Some(McpDiscoveryWarning::CodemodeAutoEnableDisabled)
    } else {
        Some(McpDiscoveryWarning::Unreachable)
    };
    let requested =
        (!additions.is_empty()).then(|| current.iter().cloned().chain(additions).collect());
    (requested, warning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::tools::{ToolsOptions, create_all_tool_definitions},
        extensions::mcp::tools::mcp_test_tool_definition,
    };

    fn registrations() -> IndexMap<String, Arc<ToolDefinition>> {
        create_all_tool_definitions(&ToolsOptions::default())
            .into_iter()
            .map(|(name, definition)| (name.as_str().to_owned(), Arc::new(definition)))
            .collect()
    }

    #[test]
    fn ask_is_model_only_in_shell_and_codemode_loadouts() {
        use crate::core::extensions::{ExtensionRunner, RegisteredTool};
        use crate::core::session_environment::SessionEnvironment;

        let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
        for extension in crate::extensions::built_in_extensions_with(Default::default(), None) {
            runner
                .register_extension(extension.name, |api| (extension.factory)(api))
                .unwrap();
        }
        let mut definitions = registrations();
        definitions.extend(
            runner
                .get_all_registered_tools()
                .into_iter()
                .map(|tool| (tool.definition.name().to_owned(), tool.definition)),
        );
        let registry = definitions
            .iter()
            .map(|(name, definition)| {
                let tool = runner.wrap_registered_tool(&RegisteredTool {
                    definition: definition.clone(),
                    extension_path: Default::default(),
                });
                (name.clone(), Arc::new(tool))
            })
            .collect();
        let policy = ToolSelectionPolicy::new(None, None, None);
        for (mode, requested) in [
            (ToolMode::Shell, ["bash", "read", "ask"]),
            (ToolMode::Codemode, ["codemode", "read", "ask"]),
        ] {
            let selection = policy.select(
                SelectionContext::Session(mode),
                &definitions,
                &[],
                &requested.map(str::to_owned),
            );
            let loadout = policy.complete(
                selection,
                &definitions,
                &registry,
                &LoadoutSettings::new(mode, None, false),
                true,
            );

            assert!(
                loadout
                    .model_declarations()
                    .iter()
                    .any(|tool| tool.name == "ask")
            );
            for tools in [loadout.shell_tools(), loadout.codemode_tools()] {
                assert!(
                    tools
                        .iter()
                        .any(|entry| entry.tool.declaration().name == "read")
                );
                assert!(
                    !tools
                        .iter()
                        .any(|entry| entry.tool.declaration().name == "ask")
                );
            }
        }
    }

    #[test]
    fn transition_releases_indirect_mcp_tools_and_appends_ranked_matches() {
        let policy = ToolSelectionPolicy::new(None, None, None);
        let mode = ToolMode::Direct;
        let settings = LoadoutSettings::new(mode, None, false);
        let mut definitions = registrations();
        let names = ["mcp__docs__search", "mcp__docs__fail", "mcp__docs__shot"];
        for (name, exposure) in names.into_iter().zip([
            McpExposure::Deferred,
            McpExposure::Direct,
            McpExposure::Hidden,
        ]) {
            let mut declaration = (*definitions["read"].declaration).clone();
            declaration.name = name.to_owned();
            let definition = mcp_test_tool_definition("docs", name, exposure, declaration);
            definitions.insert(name.to_owned(), Arc::new(definition));
        }
        let current = ["read", "mcp__docs__search", "mcp__docs__fail"].map(str::to_owned);
        let (released, _) = policy.transition(
            &settings,
            &definitions,
            &current,
            ToolLoadoutChange::Extension(ExtensionToolLoadoutRequest::McpExposureChanged(
                names.map(str::to_owned).into(),
            )),
        );
        let released = released.unwrap();
        assert_eq!(released.declared, ["read", "mcp__docs__fail"]);
        let (loaded, _) = policy.transition(
            &settings,
            &definitions,
            &released.active,
            ToolLoadoutChange::Extension(ExtensionToolLoadoutRequest::SearchMatches(vec![
                "mcp__docs__search".to_owned(),
            ])),
        );
        let loaded = loaded.unwrap();
        assert_eq!(
            loaded.declared,
            ["read", "mcp__docs__fail", "mcp__docs__search"]
        );
        definitions.retain(|name, _| name == "read" || names.contains(&name.as_str()));
        let runner = crate::core::extensions::ExtensionRunner::new(
            crate::core::session_environment::SessionEnvironment::new("/work", "/home", |_| None),
        );
        let registry = definitions
            .iter()
            .map(|(name, definition)| {
                let wrapped =
                    runner.wrap_registered_tool(&crate::core::extensions::RegisteredTool {
                        definition: definition.clone(),
                        extension_path: Default::default(),
                    });
                (name.clone(), Arc::new(wrapped))
            })
            .collect();
        let loadout = policy.complete(loaded, &definitions, &registry, &settings, true);
        let callable_names = |tools: &[CallableTool]| {
            tools
                .iter()
                .map(|entry| entry.tool.declaration().name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            callable_names(loadout.callable_tools()),
            ["read", "mcp__docs__search", "mcp__docs__fail"]
        );
        assert!(loadout.codemode_tools().is_empty());
        assert_eq!(
            callable_names(loadout.shell_tools()),
            ["read", "mcp__docs__search", "mcp__docs__fail"]
        );
    }

    #[test]
    fn computes_model_and_call_surfaces_after_prepare_hooks() {
        use crate::core::extensions::{ExtensionRunner, RegisteredTool, ToolLoadoutChanges};
        use crate::core::session_environment::SessionEnvironment;

        let excluded = ["find".to_owned()];
        let policy = ToolSelectionPolicy::new(None, Some(&excluded), None);
        let mut definitions = registrations();
        Arc::make_mut(definitions.get_mut("grep").unwrap())
            .options
            .prepare_loadout = Some(Arc::new(|loadout| {
            assert_eq!(
                loadout
                    .declared
                    .iter()
                    .map(|tool| tool.name())
                    .collect::<Vec<_>>(),
                ["grep", "read", "bash"]
            );
            Some(ToolLoadoutChanges {
                hidden_declarations: vec!["grep".to_owned()],
                ..Default::default()
            })
        }));
        definitions.retain(|name, definition| policy.allows_named_registration(name, definition));
        let runner = ExtensionRunner::new(SessionEnvironment::new("/work", "/home", |_| None));
        let registry = definitions
            .iter()
            .map(|(name, definition)| {
                let wrapped = runner.wrap_registered_tool(&RegisteredTool {
                    definition: definition.clone(),
                    extension_path: Default::default(),
                });
                (name.clone(), Arc::new(wrapped))
            })
            .collect();
        let mode = ToolMode::Direct;
        let requested = ["bash", "read", "grep", "find"].map(str::to_owned);
        let current = ["grep", "read"].map(str::to_owned);
        let selection = policy.select(
            SelectionContext::Session(mode),
            &definitions,
            &current,
            &requested,
        );
        let loadout = policy.complete(
            selection,
            &definitions,
            &registry,
            &LoadoutSettings::new(mode, None, false),
            true,
        );

        assert_eq!(
            loadout
                .model_declarations()
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["read", "bash"]
        );
        assert_eq!(
            loadout
                .agent_tools()
                .iter()
                .map(|tool| tool.declaration().name.as_str())
                .collect::<Vec<_>>(),
            ["grep", "read", "bash"]
        );
        assert_eq!(
            loadout
                .codemode_tools()
                .iter()
                .map(|entry| entry.tool.declaration().name.as_str())
                .collect::<Vec<_>>(),
            ["grep"]
        );
        let shell = loadout
            .shell_tools()
            .iter()
            .map(|entry| entry.tool.declaration().name.as_str())
            .collect::<Vec<_>>();
        assert!(shell.contains(&"grep"));
        assert!(shell.contains(&"read"));
        assert!(!shell.contains(&"find"));
        assert!(!shell.contains(&"bash"));
    }

    #[test]
    fn shell_defaults_select_and_declare_the_resolved_shell() {
        let policy = ToolSelectionPolicy::new(None, None, Some(Vec::new()));
        let registered = registrations();
        for shell in [ToolName::Bash, ToolName::Powershell] {
            let defaults = ToolDefaults::new(ToolMode::Shell, shell, None);
            let (requested, _) = policy.start(&defaults, None, None);
            let selected = policy.select(
                SelectionContext::Session(ToolMode::Shell),
                &registered,
                &[],
                &requested,
            );
            assert_eq!(selected.active, [shell.as_str()]);
            assert_eq!(selected.declared, [shell.as_str()]);
        }
    }

    #[test]
    fn explicit_allowlist_uses_mcp_identity_and_respects_declaration_hooks() {
        let mut registered = registrations();
        let mut declaration = (*registered["read"].declaration).clone();
        declaration.name = "remote_read".to_owned();
        let mcp = mcp_test_tool_definition("server", "read", McpExposure::Direct, declaration);
        let mut ordinary = registered["read"].as_ref().clone();
        Arc::make_mut(&mut ordinary.declaration).name = "mcp__server__read".to_owned();
        let allowed = ["read".to_owned(), "remote_read".to_owned()];
        let policy = ToolSelectionPolicy::new(Some(&allowed), None, None);
        assert!(policy.allows_registration(&mcp));
        assert!(!policy.allows_registration(&ordinary));
        registered.insert(mcp.name().to_owned(), Arc::new(mcp));

        let mut selected = policy.select(
            SelectionContext::Session(ToolMode::Direct),
            &registered,
            &[],
            &allowed,
        );
        assert_eq!(selected.active, ["read", "remote_read"]);
        selected.hide_declarations(&HashSet::from(["remote_read".to_owned()]));
        assert_eq!(selected.active, ["read", "remote_read"]);
        assert_eq!(selected.declared, ["read"]);

        let selected = policy.select(
            SelectionContext::Session(ToolMode::Shell),
            &registered,
            &[],
            &allowed,
        );
        assert_eq!(selected.active, ["read"]);
        assert_eq!(selected.declared, ["read"]);

        let builtin_allowlist = ["read".to_owned()];
        let policy = ToolSelectionPolicy::new(Some(&builtin_allowlist), None, None);
        assert!(policy.allows_registration(&registered["remote_read"]));
        assert!(!policy.allows_registration(&ordinary));
    }

    #[test]
    fn reload_drops_mode_defaults_and_preserves_surviving_declaration_order() {
        let policy = ToolSelectionPolicy::new(None, None, Some(Vec::new()));
        let codemode = ToolDefaults::new(ToolMode::Codemode, ToolName::Bash, None);
        let direct = ToolDefaults::new(ToolMode::Direct, ToolName::Bash, None);
        let registered = registrations();
        let (requested, mut origins) = policy.start(&codemode, None, None);
        let current = policy.select(
            SelectionContext::Session(ToolMode::Codemode),
            &registered,
            &[],
            &requested,
        );
        assert_eq!(
            current.declared,
            ["read", "bash", "edit", "write", "grep", "find", "webfetch"]
        );

        let mut pending = vec!["grep".to_owned()];
        let requested = policy.reload(
            &codemode,
            &direct,
            &mut origins,
            &mut pending,
            &current.active,
        );
        let reloaded = policy.select(
            SelectionContext::Session(ToolMode::Direct),
            &registered,
            &current.active,
            &requested,
        );
        assert_eq!(reloaded.active, ["read", "bash", "edit", "write"]);
        assert_eq!(reloaded.declared, ["read", "bash", "edit", "write"]);
        assert_eq!(pending, ["read", "bash", "edit", "write"]);
    }
}
