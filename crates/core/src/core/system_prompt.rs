use chrono::{DateTime, FixedOffset};
use indexmap::IndexMap;
use pixy_ai::{
    types::{Content, SystemMessage},
    utils::get_system_message_text,
};
use pixy_identity::{PROMPT_DOCUMENTATION_READING, PROMPT_DOCUMENTATION_TITLE, PROMPT_HARNESS};
use thiserror::Error;

use super::{
    skills::{FileReadTool, Skill, format_skills_for_prompt},
    tools::{DEFAULT_PROMPT_TOOL_NAMES, ToolName},
};

pub const DEFAULT_SELECTED_TOOLS: [&str; 4] = DEFAULT_PROMPT_TOOL_NAMES;
pub(crate) const ENVIRONMENT_SECTION: &str = "environment";

pub(crate) fn environment_date(now: DateTime<FixedOffset>) -> String {
    format!("Date: {}", now.format("%Y-%m-%d (UTC%:z)"))
}

fn render_section(name: &str, content: &str) -> String {
    format!("<{name}>\n{content}\n</{name}>")
}

pub(crate) fn render_environment_section(date: DateTime<FixedOffset>) -> String {
    render_section(ENVIRONMENT_SECTION, &environment_date(date))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextFile {
    pub path: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PromptDocsPaths {
    pub readme: String,
    pub docs: String,
    pub examples: String,
}

#[derive(Clone, Debug, Default)]
pub struct BuildSystemPromptOptions {
    pub host_context: bool,
    pub custom_prompt: Option<String>,
    pub force_system_prompt: Option<String>,
    pub selected_tools: Option<Vec<String>>,
    pub hidden_tools: Vec<String>,
    pub tool_snippets: IndexMap<String, String>,
    pub tool_guidelines: IndexMap<String, Vec<String>>,
    pub prompt_guidelines: Vec<String>,
    pub append_system_prompt: Option<String>,
    pub sections: IndexMap<String, String>,
    pub cwd: String,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Skill>,
    pub docs: PromptDocsPaths,
}

#[derive(Clone, Debug)]
pub struct NormalizedBuildSystemPromptOptions {
    pub host_context: bool,
    pub custom_prompt: Option<String>,
    pub force_system_prompt: Option<String>,
    pub selected_tools: Vec<String>,
    pub hidden_tools: Vec<String>,
    pub tool_snippets: IndexMap<String, String>,
    pub tool_guidelines: IndexMap<String, Vec<String>>,
    pub prompt_guidelines: Vec<String>,
    pub append_system_prompt: String,
    pub sections: IndexMap<String, String>,
    pub cwd: String,
    pub context_files: Vec<ContextFile>,
    pub skills: Vec<Skill>,
    pub docs: PromptDocsPaths,
}

impl From<BuildSystemPromptOptions> for NormalizedBuildSystemPromptOptions {
    fn from(input: BuildSystemPromptOptions) -> Self {
        Self {
            host_context: input.host_context,
            custom_prompt: input.custom_prompt,
            force_system_prompt: input.force_system_prompt,
            selected_tools: input.selected_tools.unwrap_or_else(|| {
                DEFAULT_SELECTED_TOOLS
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect()
            }),
            hidden_tools: input.hidden_tools,
            tool_snippets: input.tool_snippets,
            tool_guidelines: input.tool_guidelines,
            prompt_guidelines: input.prompt_guidelines,
            append_system_prompt: input.append_system_prompt.unwrap_or_default(),
            sections: input.sections,
            cwd: input.cwd,
            context_files: input.context_files,
            skills: input.skills,
            docs: input.docs,
        }
    }
}

pub fn normalize_build_system_prompt_options(
    input: BuildSystemPromptOptions,
) -> NormalizedBuildSystemPromptOptions {
    input.into()
}

pub type SystemPromptSections = IndexMap<String, String>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemPromptState {
    pub content: String,
    pub sections: Option<SystemPromptSections>,
}

#[derive(Debug, Error, Eq, PartialEq)]
#[error("Invalid system prompt section name: {0}")]
pub struct InvalidSystemPromptSectionName(pub String);

fn is_valid_section_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|char| {
            char.is_ascii_lowercase() || char.is_ascii_digit() || char == '_' || char == '-'
        })
}

pub(crate) fn render_context_file(file: &ContextFile) -> String {
    format!(
        "<project_instructions path=\"{}\">\n{}\n</project_instructions>",
        file.path, file.content
    )
}

fn render_project_context(context_files: &[ContextFile]) -> String {
    std::iter::once("Project-specific instructions and guidelines:".to_owned())
        .chain(context_files.iter().map(render_context_file))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn is_posix_shell_tool(name: &str) -> bool {
    name == ToolName::Bash.as_str()
}

fn build_rules(
    selected_tools: &[String],
    tool_guidelines: &IndexMap<String, Vec<String>>,
    prompt_guidelines: &[String],
    include_general_rules: bool,
) -> String {
    let mut rules: Vec<String> = Vec::new();
    let mut add_rule = |rule: &str| {
        let normalized = rule.trim();
        if normalized.is_empty() || rules.iter().any(|existing| existing == normalized) {
            return;
        }
        rules.push(normalized.to_owned());
    };

    let has = |name: &str| selected_tools.iter().any(|tool| tool == name);
    let posix_shell = selected_tools.iter().find(|name| is_posix_shell_tool(name));
    let has_power_shell = has("powershell");
    if !has("grep") && !has("find") && !has("ls") {
        match (posix_shell, has_power_shell) {
            (Some(name), true) => add_rule(&format!(
                "Use {name} or PowerShell for file operations like listing, searching, and finding files"
            )),
            (Some(name), false) => {
                add_rule(&format!("Use {name} for file operations like ls, rg, find"));
            }
            (None, true) => add_rule(
                "Use PowerShell for file operations like listing, searching, and finding files",
            ),
            (None, false) => {}
        }
    }

    for name in selected_tools {
        for rule in tool_guidelines.get(name).into_iter().flatten() {
            add_rule(rule);
        }
    }
    for rule in prompt_guidelines {
        add_rule(rule);
    }
    if include_general_rules {
        add_rule("Be concise in your responses");
        add_rule("Show file paths clearly when working with files");
    }
    rules
        .iter()
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn build_system_prompt_sections(
    input: BuildSystemPromptOptions,
    date: DateTime<FixedOffset>,
) -> Result<SystemPromptSections, InvalidSystemPromptSectionName> {
    build_normalized_system_prompt_sections(&normalize_build_system_prompt_options(input), date)
}

pub fn build_normalized_system_prompt_sections(
    options: &NormalizedBuildSystemPromptOptions,
    date: DateTime<FixedOffset>,
) -> Result<SystemPromptSections, InvalidSystemPromptSectionName> {
    build_prompt_sections(options, Some(date)).map(|(system, _)| system)
}

pub(crate) fn build_prompt_sections(
    options: &NormalizedBuildSystemPromptOptions,
    date: Option<DateTime<FixedOffset>>,
) -> Result<(SystemPromptSections, SystemPromptSections), InvalidSystemPromptSectionName> {
    for name in options.sections.keys() {
        if !is_valid_section_name(name) || matches!(name.as_str(), "preamble" | ENVIRONMENT_SECTION)
        {
            return Err(InvalidSystemPromptSectionName(name.clone()));
        }
    }

    let declared_tools: Vec<String> = options
        .selected_tools
        .iter()
        .filter(|name| !options.hidden_tools.contains(name))
        .cloned()
        .collect();
    let mut prompt_sections: IndexMap<String, String> = IndexMap::new();
    let mut host_sections = SystemPromptSections::new();
    match options
        .custom_prompt
        .as_deref()
        .filter(|prompt| !prompt.is_empty())
    {
        Some(custom_prompt) => {
            prompt_sections.insert("preamble".to_owned(), custom_prompt.to_owned());
        }
        None => {
            prompt_sections.insert(
                "preamble".to_owned(),
                format!("You are a coding assistant running {PROMPT_HARNESS}, a coding agent harness. Help users inspect files, run commands, and modify code."),
            );
            let visible_tools: Vec<&String> = declared_tools
                .iter()
                .filter(|name| {
                    options
                        .tool_snippets
                        .get(*name)
                        .is_some_and(|snippet| !snippet.is_empty())
                })
                .collect();
            let tools = if visible_tools.is_empty() {
                "(none)".to_owned()
            } else {
                visible_tools
                    .iter()
                    .map(|name| format!("- {name}: {}", options.tool_snippets[*name]))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            prompt_sections.insert(
                "tools".to_owned(),
                format!("{tools}\n\nAdditional tools may be available."),
            );
            prompt_sections.insert(
                "rules".to_owned(),
                build_rules(
                    &declared_tools,
                    &options.tool_guidelines,
                    &options.prompt_guidelines,
                    !options.host_context,
                ),
            );
            prompt_sections.insert(
                "docs".to_owned(),
                format!(
                    "{PROMPT_DOCUMENTATION_TITLE} (read only when the user asks about the harness itself, its SDK, extensions, themes, skills, or TUI):\n- Main documentation: {}\n- Additional docs: {}\n- Examples: {} (extensions, custom tools, SDK)\n- When {PROMPT_DOCUMENTATION_READING} or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory\n- When asked about: extensions (docs/extensions.md, examples/extensions/), themes (docs/themes.md), skills (docs/skills.md), prompt templates (docs/prompt-templates.md), TUI components (docs/tui.md), keybindings (docs/keybindings.md), SDK integrations (docs/sdk.md), custom providers (docs/custom-provider.md), adding models (docs/models.md), packages (docs/packages.md), environment variables (docs/environment-variables.md), MCP servers (docs/mcp.md), codemode scripts and non-LLM models such as classifiers and image models (docs/codemode.md)\n- Before implementing harness changes, read the relevant docs and examples in full, following related cross-references.",
                    options.docs.readme, options.docs.docs, options.docs.examples
                ),
            );
        }
    }

    if options.host_context {
        for name in ["tools", "rules", "docs"] {
            if let Some(content) = prompt_sections.shift_remove(name)
                && !content.is_empty()
            {
                host_sections.insert(name.to_owned(), content);
            }
        }
        if options.custom_prompt.as_deref().is_none_or(str::is_empty) {
            prompt_sections.insert(
                "rules".to_owned(),
                build_rules(&[], &IndexMap::new(), &[], true),
            );
        }
    }

    if !options.append_system_prompt.is_empty() {
        prompt_sections.insert("addendum".to_owned(), options.append_system_prompt.clone());
    }
    if !options.host_context && !options.context_files.is_empty() {
        prompt_sections.insert(
            "project_context".to_owned(),
            render_project_context(&options.context_files),
        );
    }
    let declares = |name: &str| declared_tools.iter().any(|tool| tool == name);
    let skill_file_read_tool = if declares("read") {
        Some(FileReadTool::Read)
    } else if let Some(name) = declared_tools.iter().find(|name| is_posix_shell_tool(name)) {
        Some(FileReadTool::PosixShell(name))
    } else if options
        .selected_tools
        .iter()
        .any(|name| name == "read" || is_posix_shell_tool(name))
    {
        Some(FileReadTool::Indirect)
    } else {
        None
    };
    if let Some(tool) = skill_file_read_tool
        && !options.skills.is_empty()
    {
        let skills_prompt = format_skills_for_prompt(&options.skills, tool);
        let skills_prompt = skills_prompt.trim();
        if !skills_prompt.is_empty() {
            let sections = if options.host_context {
                &mut host_sections
            } else {
                &mut prompt_sections
            };
            sections.insert("skills".to_owned(), skills_prompt.to_owned());
        }
    }
    let extension_target = if options.host_context {
        &mut host_sections
    } else {
        prompt_sections.insert("cwd".to_owned(), options.cwd.replace('\\', "/"));
        if let Some(date) = date {
            prompt_sections.insert(ENVIRONMENT_SECTION.to_owned(), environment_date(date));
        }
        &mut prompt_sections
    };
    for (name, content) in &options.sections {
        if !content.is_empty() {
            extension_target.insert(name.clone(), content.clone());
        }
    }

    let render = |sections: SystemPromptSections| {
        sections
            .into_iter()
            .map(|(name, content)| {
                let text = if name == "preamble" {
                    content
                } else {
                    render_section(&name, &content)
                };
                (name, text)
            })
            .collect()
    };
    Ok((render(prompt_sections), render(host_sections)))
}

pub fn build_system_prompt_state(
    input: BuildSystemPromptOptions,
    date: DateTime<FixedOffset>,
) -> Result<SystemPromptState, InvalidSystemPromptSectionName> {
    if let Some(forced) = input.force_system_prompt {
        return Ok(SystemPromptState {
            content: forced,
            sections: None,
        });
    }
    Ok(SystemPromptState {
        content: String::new(),
        sections: Some(build_system_prompt_sections(input, date)?),
    })
}

fn state_text(state: SystemPromptState) -> String {
    get_system_message_text(&SystemMessage {
        content: Content::Text(state.content),
        sections: state
            .sections
            .unwrap_or_default()
            .into_iter()
            .map(|(name, text)| (name, Some(text)))
            .collect(),
        tools_added: Vec::new(),
        tools_removed: Vec::new(),
        timestamp: 0,
    })
}

pub fn build_system_prompt(
    input: BuildSystemPromptOptions,
    date: DateTime<FixedOffset>,
) -> Result<String, InvalidSystemPromptSectionName> {
    build_system_prompt_state(input, date).map(state_text)
}

pub fn build_normalized_system_prompt(
    options: &NormalizedBuildSystemPromptOptions,
    date: DateTime<FixedOffset>,
) -> Result<String, InvalidSystemPromptSectionName> {
    if let Some(forced) = &options.force_system_prompt {
        return Ok(state_text(SystemPromptState {
            content: forced.clone(),
            sections: None,
        }));
    }
    Ok(state_text(SystemPromptState {
        content: String::new(),
        sections: Some(build_normalized_system_prompt_sections(options, date)?),
    }))
}

pub fn diff_system_prompt_sections(
    previous: &IndexMap<String, Option<String>>,
    current: &SystemPromptSections,
) -> Option<IndexMap<String, Option<String>>> {
    let mut patch = IndexMap::new();
    for (name, text) in current {
        if previous.get(name).and_then(Option::as_ref) != Some(text) {
            patch.insert(name.clone(), Some(text.clone()));
        }
    }
    for name in previous.keys() {
        if !current.contains_key(name) {
            patch.insert(name.clone(), None);
        }
    }
    (!patch.is_empty()).then_some(patch)
}
