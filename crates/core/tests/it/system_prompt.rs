use indexmap::IndexMap;
use pixy_core::core::{
    extensions::SystemPromptOptions,
    skills::Skill,
    source_info::{SyntheticSourceOptions, create_synthetic_source_info},
    system_prompt::{
        BuildSystemPromptOptions, ContextFile, InvalidSystemPromptSectionName, PromptDocsPaths,
        SystemPromptSections, build_system_prompt as render_prompt,
        build_system_prompt_sections as render_prompt_sections, diff_system_prompt_sections,
    },
};
use pixy_identity::{PROMPT_DOCUMENTATION_READING, PROMPT_DOCUMENTATION_TITLE, PROMPT_HARNESS};

const CWD: &str = "/work/project";

fn test_skill() -> Skill {
    Skill {
        name: "test-skill".to_owned(),
        description: "A test skill.".to_owned(),
        file_path: "/skills/test-skill/SKILL.md".into(),
        base_dir: "/skills/test-skill".into(),
        source_info: create_synthetic_source_info(
            std::path::Path::new("/skills/test-skill/SKILL.md"),
            SyntheticSourceOptions {
                source: "test".to_owned(),
                ..Default::default()
            },
        ),
        disable_model_invocation: false,
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn pairs(values: &[(&str, &str)]) -> IndexMap<String, String> {
    values
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect()
}

fn base(cwd: &str) -> BuildSystemPromptOptions {
    BuildSystemPromptOptions {
        cwd: cwd.to_owned(),
        docs: PromptDocsPaths {
            readme: "/pkg/README.md".to_owned(),
            docs: "/pkg/docs".to_owned(),
            examples: "/pkg/examples".to_owned(),
        },
        ..BuildSystemPromptOptions::default()
    }
}

fn with_tools(selected: &[&str]) -> BuildSystemPromptOptions {
    BuildSystemPromptOptions {
        selected_tools: Some(strings(selected)),
        ..base(CWD)
    }
}

fn build_system_prompt(
    options: BuildSystemPromptOptions,
) -> Result<String, InvalidSystemPromptSectionName> {
    render_prompt(options, chrono::DateTime::UNIX_EPOCH.fixed_offset())
}

fn build_system_prompt_sections(
    options: BuildSystemPromptOptions,
) -> Result<SystemPromptSections, InvalidSystemPromptSectionName> {
    render_prompt_sections(options, chrono::DateTime::UNIX_EPOCH.fixed_offset())
}

#[test]
fn shows_none_for_empty_tools_list() {
    let prompt = build_system_prompt(with_tools(&[])).unwrap();

    assert!(prompt.contains("<tools>\n(none)\n"));
}

#[test]
fn shows_file_paths_guideline_even_with_no_tools() {
    let prompt = build_system_prompt(with_tools(&[])).unwrap();

    assert!(prompt.contains("Show file paths clearly"));
}

#[test]
fn keeps_the_default_and_custom_prompt_prefixes_exact() {
    let default_prompt = build_system_prompt(BuildSystemPromptOptions {
        selected_tools: Some(Vec::new()),
        ..base("/tmp")
    })
    .unwrap();
    let custom_prompt = build_system_prompt(BuildSystemPromptOptions {
        custom_prompt: Some("You are Exact.".to_owned()),
        selected_tools: Some(Vec::new()),
        ..base("/tmp")
    })
    .unwrap();

    assert!(default_prompt.starts_with(&format!(
        "You are a coding assistant running {PROMPT_HARNESS}, a coding agent harness."
    )));
    assert!(custom_prompt.starts_with("You are Exact.\n\n<cwd>"));
}

#[test]
fn preserves_an_exact_forced_prompt_without_sections() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        force_system_prompt: Some("exact".to_owned()),
        ..base("/tmp")
    })
    .unwrap();

    assert_eq!(prompt, "exact");
}

#[test]
fn preserves_user_preamble_and_addendum_verbatim() {
    let preamble = format!("You are a coding assistant running {PROMPT_HARNESS}.\nUser preamble.");
    let addendum = format!("{PROMPT_DOCUMENTATION_TITLE}\nUser addendum.");
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        custom_prompt: Some(preamble.clone()),
        append_system_prompt: Some(addendum.clone()),
        ..base(CWD)
    })
    .unwrap();

    assert_eq!(
        prompt.split_once("\n\n<environment>\n").unwrap().0,
        format!("{preamble}\n\n<addendum>\n{addendum}\n</addendum>\n\n<cwd>\n{CWD}\n</cwd>")
    );
}

#[test]
fn maps_appended_instructions_and_project_context_to_stable_sections() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        custom_prompt: Some("You are Exact.".to_owned()),
        append_system_prompt: Some("Additional instructions.".to_owned()),
        context_files: vec![ContextFile {
            path: "/tmp/AGENTS.md".to_owned(),
            content: "Project instructions.".to_owned(),
        }],
        selected_tools: Some(Vec::new()),
        ..base("/tmp")
    })
    .unwrap();

    assert!(prompt.contains("<addendum>\nAdditional instructions.\n</addendum>"));
    assert!(prompt.contains(
        "<project_context>\nProject-specific instructions and guidelines:\n\n<project_instructions path=\"/tmp/AGENTS.md\">"
    ));
    assert!(prompt.contains("<cwd>\n/tmp\n</cwd>"));
}

#[test]
fn includes_all_default_tools_when_snippets_are_provided() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        tool_snippets: pairs(&[
            ("read", "Read file contents"),
            ("bash", "Execute bash commands"),
            ("edit", "Make surgical edits"),
            ("write", "Create or overwrite files"),
        ]),
        ..base(CWD)
    })
    .unwrap();

    for name in ["read", "bash", "edit", "write"] {
        assert!(prompt.contains(&format!("- {name}:")), "{name}");
    }
}

#[test]
fn keeps_default_tool_lines_in_order() {
    for selected_tools in [None, Some(SystemPromptOptions::for_cwd(CWD).selected_tools)] {
        let sections = build_system_prompt_sections(BuildSystemPromptOptions {
            selected_tools,
            tool_snippets: pairs(&[
                ("ls", "List directory contents"),
                ("write", "Create or overwrite files"),
                ("find", "Find files"),
                ("edit", "Make surgical edits"),
                ("grep", "Search file contents"),
                ("bash", "Execute bash commands"),
                ("powershell", "Execute PowerShell commands"),
                ("read", "Read file contents"),
            ]),
            ..base(CWD)
        })
        .unwrap();

        assert_eq!(
            sections["tools"],
            "<tools>\n- read: Read file contents\n- bash: Execute bash commands\n- edit: Make surgical edits\n- write: Create or overwrite files\n\nAdditional tools may be available.\n</tools>"
        );
    }
}

#[test]
fn uses_shell_specific_guidance_for_powershell() {
    let prompt = build_system_prompt(with_tools(&["powershell"])).unwrap();

    assert!(prompt.contains("Use PowerShell for file operations"));
}

#[test]
fn uses_shell_specific_guidance_for_bash_and_powershell() {
    let prompt = build_system_prompt(with_tools(&["bash", "powershell"])).unwrap();

    assert!(prompt.contains("Use bash or PowerShell for file operations"));
}

#[test]
fn instructs_models_to_resolve_pi_docs_and_examples_under_absolute_base_paths() {
    let prompt = build_system_prompt(base(CWD)).unwrap();

    assert!(prompt.contains(&format!("<docs>\n{PROMPT_DOCUMENTATION_TITLE} (")));
    assert!(prompt.contains(&format!(
        "- When {PROMPT_DOCUMENTATION_READING} or examples, resolve docs/... under Additional docs and examples/... under Examples, not the current working directory"
    )));
    assert!(prompt.contains(
        "environment variables (docs/environment-variables.md), MCP servers (docs/mcp.md)"
    ));
    assert!(prompt.contains(
        "Before implementing harness changes, read the relevant docs and examples in full, following related cross-references."
    ));
    assert!(prompt.contains("- Main documentation: /pkg/README.md\n- Additional docs: /pkg/docs\n- Examples: /pkg/examples (extensions, custom tools, SDK)\n"));
}

#[test]
fn includes_custom_tools_in_available_tools_section_when_prompt_snippet_is_provided() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        tool_snippets: pairs(&[("dynamic_tool", "Run dynamic test behavior")]),
        ..with_tools(&["read", "dynamic_tool"])
    })
    .unwrap();

    assert!(prompt.contains("- dynamic_tool: Run dynamic test behavior"));
}

#[test]
fn omits_custom_tools_from_available_tools_section_when_prompt_snippet_is_not_provided() {
    let prompt = build_system_prompt(with_tools(&["read", "dynamic_tool"])).unwrap();

    assert!(!prompt.contains("dynamic_tool"));
}

#[test]
fn appends_prompt_guidelines_to_default_guidelines() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        prompt_guidelines: strings(&["Use dynamic_tool for project summaries."]),
        ..with_tools(&["read", "dynamic_tool"])
    })
    .unwrap();

    assert!(prompt.contains("- Use dynamic_tool for project summaries."));
}

#[test]
fn deduplicates_and_trims_prompt_guidelines() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        prompt_guidelines: strings(&[
            "Use dynamic_tool for summaries.",
            "  Use dynamic_tool for summaries.  ",
            "   ",
        ]),
        ..with_tools(&["read", "dynamic_tool"])
    })
    .unwrap();

    assert_eq!(
        prompt.matches("- Use dynamic_tool for summaries.").count(),
        1
    );
}

fn skill_prompt(custom_prompt: Option<&str>) -> String {
    build_system_prompt(BuildSystemPromptOptions {
        custom_prompt: custom_prompt.map(str::to_owned),
        skills: vec![test_skill()],
        ..with_tools(&["bash"])
    })
    .unwrap()
}

fn assert_bash_skills(prompt: &str) {
    assert!(prompt.contains("<skills>"));
    assert!(prompt.contains("<available_skills>"));
    assert!(prompt.contains("<name>test-skill</name>"));
    assert!(prompt.contains("Use bash to load a skill's file"));
    assert!(prompt.contains(
        "Resolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool calls."
    ));
}

#[test]
fn includes_skills_with_only_bash_in_the_default_prompt() {
    assert_bash_skills(&skill_prompt(None));
}

#[test]
fn includes_skills_with_only_bash_in_the_custom_prompt() {
    assert_bash_skills(&skill_prompt(Some("Custom system prompt")));
}

#[test]
fn omits_skills_without_read_or_bash() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        skills: vec![test_skill()],
        ..with_tools(&["write"])
    })
    .unwrap();

    assert!(!prompt.contains("<available_skills>"));
}

fn hidden_prompt(hidden: &[&str]) -> String {
    build_system_prompt(BuildSystemPromptOptions {
        hidden_tools: strings(hidden),
        tool_snippets: pairs(&[
            ("read", "Read files"),
            ("bash", "Run commands"),
            ("run", "Run a task"),
        ]),
        tool_guidelines: IndexMap::from([
            ("read".to_owned(), strings(&["Use read for files."])),
            ("run".to_owned(), strings(&["Prefer run."])),
        ]),
        skills: vec![test_skill()],
        ..with_tools(&["read", "bash", "run"])
    })
    .unwrap()
}

#[test]
fn leaves_hidden_tools_out_of_the_tool_list_and_rules() {
    let prompt = hidden_prompt(&["read", "bash"]);

    assert!(prompt.contains("<tools>\n- run: Run a task\n"));
    assert!(!prompt.contains("- read: "));
    assert!(!prompt.contains("Use read for files."));
    assert!(!prompt.contains("Use bash for file operations"));
    assert!(prompt.contains("- Prefer run."));
}

#[test]
fn keeps_skills_without_naming_a_hidden_reader() {
    assert!(
        hidden_prompt(&["read", "bash"])
            .contains("\nLoad a skill's file when the task matches its description.")
    );
    assert!(hidden_prompt(&["read"]).contains("Use bash to load a skill's file"));
    assert!(hidden_prompt(&[]).contains("Use the read tool to load a skill's file"));
}

#[test]
fn rejects_invalid_and_reserved_custom_section_names() {
    for name in ["preamble", "Upper", "1abc", "a b", ""] {
        let error = build_system_prompt(BuildSystemPromptOptions {
            sections: pairs(&[(name, "text")]),
            ..with_tools(&[])
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("Invalid system prompt section name: {name}")
        );
    }
}

#[test]
fn appends_custom_sections_after_environment_and_skips_empty_ones() {
    let prompt = build_system_prompt(BuildSystemPromptOptions {
        sections: pairs(&[("mcp-servers", "servers"), ("empty", "")]),
        ..with_tools(&[])
    })
    .unwrap();

    assert!(prompt.ends_with("</environment>\n\n<mcp-servers>\nservers\n</mcp-servers>"));
    assert!(!prompt.contains("<empty>"));
}

#[test]
fn diffs_sections_into_a_patch_with_removals() {
    let previous: IndexMap<String, Option<String>> = IndexMap::from([
        ("keep".to_owned(), Some("same".to_owned())),
        ("change".to_owned(), Some("old".to_owned())),
        ("gone".to_owned(), Some("x".to_owned())),
        ("cleared".to_owned(), None),
    ]);
    let current = pairs(&[
        ("keep", "same"),
        ("change", "new"),
        ("added", "a"),
        ("cleared", "back"),
    ]);

    let patch = diff_system_prompt_sections(&previous, &current).unwrap();

    assert_eq!(
        patch.into_iter().collect::<Vec<_>>(),
        vec![
            ("change".to_owned(), Some("new".to_owned())),
            ("added".to_owned(), Some("a".to_owned())),
            ("cleared".to_owned(), Some("back".to_owned())),
            ("gone".to_owned(), None),
        ]
    );
    assert!(diff_system_prompt_sections(&IndexMap::new(), &IndexMap::new()).is_none());
}
