use pixy_core::core::{
    extensions::types::ToolDefinition,
    tools::{
        BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION, BashToolOptions,
        EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION, FIND_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
        GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION, LS_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
        POWERSHELL_TOOL_SYSTEM_PROMPT_CONTRIBUTION, READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
        SystemPromptContribution, ToolName, ToolsOptions, WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
        create_tool_definition,
    },
};

fn assert_aligned(name: ToolName, contribution: SystemPromptContribution) {
    let definition = create_tool_definition(name, &ToolsOptions::default());

    assert_eq!(
        definition.options.prompt_snippet.as_deref(),
        Some(contribution.snippet)
    );
    assert_eq!(
        definition.options.prompt_guidelines,
        contribution.guidelines_vec()
    );
}

fn without_session_environment(name: ToolName) -> ToolDefinition {
    let expose_off = Some(BashToolOptions {
        expose_session_environment: false,
        ..BashToolOptions::default()
    });
    create_tool_definition(
        name,
        &ToolsOptions {
            bash: expose_off.clone(),
            powershell: expose_off,
            ..ToolsOptions::default()
        },
    )
}

#[test]
fn keeps_the_read_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Read, READ_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_bash_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Bash, BASH_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_powershell_tool_definition_aligned_with_its_contribution() {
    assert_aligned(
        ToolName::Powershell,
        POWERSHELL_TOOL_SYSTEM_PROMPT_CONTRIBUTION,
    );
}

#[test]
fn keeps_the_edit_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Edit, EDIT_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_write_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Write, WRITE_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_grep_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Grep, GREP_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_find_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Find, FIND_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_the_ls_tool_definition_aligned_with_its_contribution() {
    assert_aligned(ToolName::Ls, LS_TOOL_SYSTEM_PROMPT_CONTRIBUTION);
}

#[test]
fn keeps_bash_session_environment_guidance_conditional() {
    assert!(
        without_session_environment(ToolName::Bash)
            .options
            .prompt_guidelines
            .is_empty()
    );
}

#[test]
fn keeps_powershell_session_environment_guidance_conditional() {
    assert!(
        without_session_environment(ToolName::Powershell)
            .options
            .prompt_guidelines
            .is_empty()
    );
}
