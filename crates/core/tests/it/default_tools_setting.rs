use pixy_core::{
    core::{
        agent_session::{PromptResources, ToolPreview, ToolPreviewConfig},
        sdk::{NoTools, ToolSelectionOptions, resolve_tool_selection},
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, shell_mode_tool},
        system_prompt::PromptDocsPaths,
        tools::{ToolName, ToolsOptions},
    },
    utils::{platform::HostPlatform, shell::ShellContext},
};

use crate::utils::shell_support::{FakeProbe, environment};
use serde_json::json;
use std::sync::Arc;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn create_session(
    default_tools: &[&str],
    options: ToolSelectionOptions,
) -> Result<ToolPreview, String> {
    let settings = SettingsManager::in_memory(
        &SessionEnvironment::new("/", "/", |_| None),
        json!({"toolMode": "codemode", "defaultTools": default_tools})
            .as_object()
            .unwrap()
            .clone(),
        Default::default(),
    );
    let selection =
        resolve_tool_selection(&settings, &options).map_err(|error| error.to_string())?;
    Ok(ToolPreview::new(ToolPreviewConfig {
        cwd: "/work/project".to_owned(),
        docs: PromptDocsPaths::default(),
        resources: PromptResources::default(),
        selection,
        tools_options: ToolsOptions::default(),
        custom_tools: Vec::new(),
        context_factory: Arc::new(|_, _| panic!("context requested")),
    }))
}

fn sorted_tool_names(session: &ToolPreview) -> Vec<String> {
    let mut names: Vec<String> = session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.sort();
    names
}

#[test]
fn uses_the_configured_list_as_the_initial_built_in_selection() {
    let session = create_session(&["grep", "find"], ToolSelectionOptions::default()).unwrap();

    assert_eq!(
        sorted_tool_names(&session),
        strings(&[
            "bash",
            "edit",
            "find",
            "grep",
            "ls",
            "powershell",
            "read",
            "webfetch",
            "write"
        ])
    );
    assert_eq!(session.get_active_tool_names(), strings(&["grep", "find"]));
    let prompt = session
        .system_prompt(chrono::DateTime::UNIX_EPOCH.fixed_offset())
        .unwrap();
    assert!(prompt.contains("- grep:"));
    assert!(!prompt.contains("- read:"));
}

#[test]
fn can_select_powershell_instead_of_bash() {
    let session = create_session(
        &["read", "powershell", "edit", "write"],
        ToolSelectionOptions::default(),
    )
    .unwrap();

    assert_eq!(
        session.get_active_tool_names(),
        strings(&["read", "powershell", "edit", "write"])
    );
    let prompt = session
        .system_prompt(chrono::DateTime::UNIX_EPOCH.fixed_offset())
        .unwrap();
    assert!(prompt.contains("- powershell: Execute PowerShell commands"));
    assert!(!prompt.contains("- bash:"));
}

#[test]
fn preserves_explicit_tool_option_precedence() {
    let allowlisted = create_session(
        &["grep"],
        ToolSelectionOptions {
            tools: Some(strings(&["read"])),
            ..ToolSelectionOptions::default()
        },
    )
    .unwrap();
    assert_eq!(allowlisted.get_active_tool_names(), strings(&["read"]));

    let excluded = create_session(
        &["read", "grep"],
        ToolSelectionOptions {
            exclude_tools: Some(strings(&["read"])),
            ..ToolSelectionOptions::default()
        },
    )
    .unwrap();
    assert_eq!(excluded.get_active_tool_names(), strings(&["grep"]));

    let tool_less = create_session(
        &["read"],
        ToolSelectionOptions {
            no_tools: Some(NoTools::All),
            ..ToolSelectionOptions::default()
        },
    )
    .unwrap();
    assert!(tool_less.get_all_tools().is_empty());
    assert!(tool_less.get_active_tool_names().is_empty());
}

#[test]
fn rejects_invalid_tool_modifier_options() {
    let mixed = create_session(
        &[],
        ToolSelectionOptions {
            tools: Some(strings(&["read", "+grep"])),
            ..ToolSelectionOptions::default()
        },
    );
    assert_eq!(
        mixed.err().unwrap(),
        "Invalid tools option: tool names cannot be mixed with +name or -name entries"
    );

    let pattern = create_session(
        &[],
        ToolSelectionOptions {
            tools: Some(strings(&["-gr*"])),
            ..ToolSelectionOptions::default()
        },
    );
    assert_eq!(
        pattern.err().unwrap(),
        "Invalid tools option: +name and -name entries take exact tool names, not patterns: -gr*"
    );
}

#[test]
fn applies_through_service_based_session_creation() {
    let session = create_session(&["ls"], ToolSelectionOptions::default()).unwrap();

    assert_eq!(
        sorted_tool_names(&session),
        strings(&[
            "bash",
            "edit",
            "find",
            "grep",
            "ls",
            "powershell",
            "read",
            "webfetch",
            "write"
        ])
    );
    assert_eq!(session.get_active_tool_names(), strings(&["ls"]));
}

#[test]
fn applies_plus_and_minus_modifiers_to_the_default_selection() {
    let session = create_session(
        &["+powershell"],
        ToolSelectionOptions {
            tools: Some(strings(&["-write", "+ls"])),
            ..ToolSelectionOptions::default()
        },
    )
    .unwrap();

    assert_eq!(
        session.get_active_tool_names(),
        strings(&[
            "read",
            "bash",
            "edit",
            "grep",
            "find",
            "webfetch",
            "powershell",
            "ls"
        ])
    );
}

#[test]
fn keeps_set_active_tools_by_name_order_stable_for_active_tools() {
    let mut session = create_session(
        &["read", "bash", "edit", "write"],
        ToolSelectionOptions::default(),
    )
    .unwrap();
    assert_eq!(
        session.get_active_tool_names(),
        strings(&["read", "bash", "edit", "write"])
    );

    session.set_active_tools_by_name(&strings(&["write", "grep", "read", "missing"]));

    assert_eq!(
        session.get_active_tool_names(),
        strings(&["read", "write", "grep"])
    );
    let prompt = session
        .system_prompt(chrono::DateTime::UNIX_EPOCH.fixed_offset())
        .unwrap();
    assert!(prompt.contains("- grep:"));
    assert!(!prompt.contains("- bash:"));
}

#[test]
fn matches_wildcard_allowlists_against_registered_tool_names() {
    let session = create_session(
        &["read"],
        ToolSelectionOptions {
            tools: Some(strings(&["g*", "f*", "read"])),
            exclude_tools: Some(strings(&["gr*"])),
            ..ToolSelectionOptions::default()
        },
    )
    .unwrap();

    assert_eq!(session.get_active_tool_names(), strings(&["read", "find"]));
    assert_eq!(sorted_tool_names(&session), strings(&["find", "read"]));
}

#[test]
fn shell_mode_tool_is_powershell_only_on_windows_without_a_bash() {
    let git_bash = "C:\\Program Files\\Git\\bin\\bash.exe";
    let custom = "D:\\tools\\bash.exe";
    let env = environment(&[("ProgramFiles", "C:\\Program Files")]);
    let with_git_bash = FakeProbe::only(&[git_bash]);
    let with_custom = FakeProbe::only(&[custom]);
    let without_bash = FakeProbe::only(&[]);
    for (platform, probe, shell_path, expected) in [
        (HostPlatform::Win32, &with_git_bash, None, ToolName::Bash),
        (
            HostPlatform::Win32,
            &without_bash,
            None,
            ToolName::Powershell,
        ),
        (
            HostPlatform::Win32,
            &with_custom,
            Some(custom),
            ToolName::Bash,
        ),
        (
            HostPlatform::Win32,
            &with_git_bash,
            Some(custom),
            ToolName::Powershell,
        ),
        (HostPlatform::Linux, &without_bash, None, ToolName::Bash),
    ] {
        let context = ShellContext {
            platform,
            environment: &env,
            probe,
        };
        assert_eq!(
            shell_mode_tool(&context, shell_path),
            expected,
            "{platform:?} {shell_path:?}"
        );
    }
}
