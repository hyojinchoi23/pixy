use pixy_ai::types::ThinkingLevel;
use pixy_core::{
    cli::args::{
        Diagnostic, DiagnosticKind, FlagValue, ListModels, Mode, normalize_session_name, parse_args,
    },
    core::settings_schema::TuiMode,
};

#[test]
fn parses_version_flag() {
    let parsed = parse_args(&["--version"]);
    assert!(parsed.version);
}

#[test]
fn parses_v_shorthand() {
    let parsed = parse_args(&["-v"]);
    assert!(parsed.version);
}

#[test]
fn _version_takes_precedence_over_other_args() {
    let parsed = parse_args(&["--version", "--help", "some message"]);
    assert!(parsed.version);
    assert!(parsed.help);
    assert!(
        parsed
            .messages
            .iter()
            .any(|message| message == "some message")
    );
}

#[test]
fn parses_help_flag() {
    let parsed = parse_args(&["--help"]);
    assert!(parsed.help);
}

#[test]
fn parses_h_shorthand() {
    let parsed = parse_args(&["-h"]);
    assert!(parsed.help);
}

#[test]
fn parses_print_flag() {
    let parsed = parse_args(&["--print"]);
    assert!(parsed.print);
}

#[test]
fn parses_p_shorthand() {
    let parsed = parse_args(&["-p"]);
    assert!(parsed.print);
}

#[test]
fn parses_prompt_after_p_even_when_it_starts_with_yaml_frontmatter() {
    let parsed = parse_args(&["-p", "---\ntitle: hello\n---\nSay hi."]);
    assert!(parsed.print);
    assert_eq!(parsed.messages, ["---\ntitle: hello\n---\nSay hi."]);
    assert_eq!(parsed.unknown_flags.len(), 0);
}

#[test]
fn does_not_consume_options_after_p_as_prompts() {
    let parsed = parse_args(&["-p", "--provider", "openai", "Say hi."]);
    assert!(parsed.print);
    assert_eq!(parsed.provider.as_deref(), Some("openai"));
    assert_eq!(parsed.messages, ["Say hi."]);
}

#[test]
fn parses_continue_flag() {
    let parsed = parse_args(&["--continue"]);
    assert!(parsed.continue_session);
}

#[test]
fn parses_c_shorthand() {
    let parsed = parse_args(&["-c"]);
    assert!(parsed.continue_session);
}

#[test]
fn parses_resume_flag() {
    let parsed = parse_args(&["--resume"]);
    assert!(parsed.resume);
}

#[test]
fn parses_r_shorthand() {
    let parsed = parse_args(&["-r"]);
    assert!(parsed.resume);
}

#[test]
fn parses_provider() {
    let parsed = parse_args(&["--provider", "openai"]);
    assert_eq!(parsed.provider.as_deref(), Some("openai"));
}

#[test]
fn parses_model() {
    let parsed = parse_args(&["--model", "gpt-4o"]);
    assert_eq!(parsed.model.as_deref(), Some("gpt-4o"));
}

#[test]
fn parses_api_key() {
    let parsed = parse_args(&["--api-key", "sk-test-key"]);
    assert_eq!(parsed.api_key.as_deref(), Some("sk-test-key"));
}

#[test]
fn parses_system_prompt() {
    let parsed = parse_args(&["--system-prompt", "You are a helpful assistant"]);
    assert_eq!(
        parsed.system_prompt.as_deref(),
        Some("You are a helpful assistant")
    );
}

#[test]
fn parses_append_system_prompt() {
    let parsed = parse_args(&["--append-system-prompt", "Additional context"]);
    assert_eq!(parsed.append_system_prompt.unwrap(), ["Additional context"]);
}

#[test]
fn parses_multiple_append_system_prompt_flags() {
    let parsed = parse_args(&[
        "--append-system-prompt",
        "Context A",
        "--append-system-prompt",
        "Context B",
    ]);
    assert_eq!(
        parsed.append_system_prompt.unwrap(),
        ["Context A", "Context B"]
    );
}

#[test]
fn parses_session() {
    let parsed = parse_args(&["--session", "/path/to/session.jsonl"]);
    assert_eq!(parsed.session.as_deref(), Some("/path/to/session.jsonl"));
}

#[test]
fn parses_session_id() {
    let parsed = parse_args(&["--session-id", "orchestrated-session"]);
    assert_eq!(parsed.session_id.as_deref(), Some("orchestrated-session"));
}

#[test]
fn parses_fork() {
    let parsed = parse_args(&["--fork", "1234abcd"]);
    assert_eq!(parsed.fork.as_deref(), Some("1234abcd"));
    assert!(parsed.messages.is_empty());
}

#[test]
fn parses_export() {
    let parsed = parse_args(&["--export", "session.jsonl"]);
    assert_eq!(parsed.export_session.as_deref(), Some("session.jsonl"));
}

#[test]
fn parses_thinking() {
    let parsed = parse_args(&["--thinking", "high"]);
    assert_eq!(parsed.thinking, Some(ThinkingLevel::High));
}

#[test]
fn parses_models_as_comma_separated_list() {
    let parsed = parse_args(&["--models", "gpt-4o,claude-sonnet,gemini-pro"]);
    assert_eq!(
        parsed.models.unwrap(),
        ["gpt-4o", "claude-sonnet", "gemini-pro"]
    );
}

#[test]
fn ignores_empty_entries_in_models() {
    let parsed = parse_args(&["--models", "gpt-4o, ,claude-sonnet,"]);
    assert_eq!(parsed.models.unwrap(), ["gpt-4o", "claude-sonnet"]);
}

#[test]
fn parses_mode_text() {
    let parsed = parse_args(&["--mode", "text"]);
    assert_eq!(parsed.mode, Some(Mode::Text));
    assert_eq!(parsed.diagnostics, []);
}

#[test]
fn parses_mode_json() {
    let parsed = parse_args(&["--mode", "json"]);
    assert_eq!(parsed.mode, Some(Mode::Json));
    assert_eq!(parsed.diagnostics, []);
}

#[test]
fn parses_mode_rpc() {
    let parsed = parse_args(&["--mode", "rpc"]);
    assert_eq!(parsed.mode, Some(Mode::Rpc));
    assert_eq!(parsed.diagnostics, []);
}

#[test]
fn rejects_invalid_mode_value_yaml() {
    let parsed = parse_args(&["--mode", "yaml", "--version"]);
    assert_eq!(parsed.mode, None);
    assert!(parsed.version);
    assert!(parsed.messages.is_empty());
    assert_eq!(parsed.unknown_flags.len(), 0);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "Invalid mode \"yaml\". Valid values: text, json, rpc".into()
        }]
    );
}

#[test]
fn rejects_invalid_mode_value_empty() {
    let parsed = parse_args(&["--mode", "", "--version"]);
    assert_eq!(parsed.mode, None);
    assert!(parsed.version);
    assert!(parsed.messages.is_empty());
    assert_eq!(parsed.unknown_flags.len(), 0);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "Invalid mode \"\". Valid values: text, json, rpc".into()
        }]
    );
}

#[test]
fn reports_a_missing_mode_value() {
    let parsed = parse_args(&["--mode"]);
    assert_eq!(parsed.mode, None);
    assert_eq!(parsed.unknown_flags.len(), 0);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--mode requires text, json, or rpc".into()
        }]
    );
}

#[test]
fn does_not_consume_another_option_as_a_mode_value() {
    let parsed = parse_args(&["--mode", "--version"]);
    assert_eq!(parsed.mode, None);
    assert!(parsed.version);
    assert_eq!(parsed.unknown_flags.len(), 0);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--mode requires text, json, or rpc".into()
        }]
    );
}

#[test]
fn reports_an_invalid_mode_value_after_a_valid_one() {
    let parsed = parse_args(&["--mode", "json", "--mode", "yaml"]);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "Invalid mode \"yaml\". Valid values: text, json, rpc".into()
        }]
    );
}

#[test]
fn parses_name_flag_with_value() {
    let parsed = parse_args(&["--name", "my-session"]);
    assert_eq!(parsed.name.as_deref(), Some("my-session"));
}

#[test]
fn parses_n_shorthand() {
    let parsed = parse_args(&["-n", "quick-session"]);
    assert_eq!(parsed.name.as_deref(), Some("quick-session"));
}

#[test]
fn preserves_empty_values_for_main_validation() {
    let parsed = parse_args(&["--name", ""]);
    assert_eq!(parsed.name.as_deref(), Some(""));
}

#[test]
fn normalizes_display_names_and_rejects_whitespace_only_values() {
    assert_eq!(
        normalize_session_name("  named session  "),
        Some("named session")
    );
    assert_eq!(normalize_session_name("   "), None);
}

#[test]
fn reports_missing_value() {
    let parsed = parse_args(&["--name"]);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--name requires a value".into()
        }]
    );
}

#[test]
fn works_alongside_other_flags() {
    let parsed = parse_args(&[
        "--name",
        "named-run",
        "--print",
        "--model",
        "gpt-4o",
        "hello",
    ]);
    assert_eq!(parsed.name.as_deref(), Some("named-run"));
    assert!(parsed.print);
    assert_eq!(parsed.model.as_deref(), Some("gpt-4o"));
    assert_eq!(parsed.messages, ["hello"]);
}

#[test]
fn parses_no_session_flag() {
    let parsed = parse_args(&["--no-session"]);
    assert!(parsed.no_session);
}

#[test]
fn preserves_custom_session_ids_for_non_persisting_commands() {
    let parsed = parse_args(&["--session-id", "ephemeral-id", "--help"]);
    assert_eq!(parsed.session_id.as_deref(), Some("ephemeral-id"));
    assert!(parsed.help);
    let parsed = parse_args(&["--session-id", "ephemeral-id", "--list-models"]);
    assert_eq!(parsed.session_id.as_deref(), Some("ephemeral-id"));
    assert_eq!(parsed.list_models, Some(ListModels::All));
    let parsed = parse_args(&["--session-id", "ephemeral-id", "--no-session"]);
    assert_eq!(parsed.session_id.as_deref(), Some("ephemeral-id"));
    assert!(parsed.no_session);
}

#[test]
fn parses_single_extension() {
    let parsed = parse_args(&["--extension", "./my-extension.ts"]);
    assert_eq!(parsed.extensions.unwrap(), ["./my-extension.ts"]);
}

#[test]
fn parses_e_shorthand() {
    let parsed = parse_args(&["-e", "./my-extension.ts"]);
    assert_eq!(parsed.extensions.unwrap(), ["./my-extension.ts"]);
}

#[test]
fn parses_multiple_extension_flags() {
    let parsed = parse_args(&["--extension", "./ext1.ts", "-e", "./ext2.ts"]);
    assert_eq!(parsed.extensions.unwrap(), ["./ext1.ts", "./ext2.ts"]);
}

#[test]
fn parses_no_extensions_flag() {
    let parsed = parse_args(&["--no-extensions"]);
    assert!(parsed.no_extensions);
}

#[test]
fn parses_no_extensions_with_explicit_e_flags() {
    let parsed = parse_args(&["--no-extensions", "-e", "foo.ts", "-e", "bar.ts"]);
    assert!(parsed.no_extensions);
    assert_eq!(parsed.extensions.unwrap(), ["foo.ts", "bar.ts"]);
}

#[test]
fn parses_no_mcp_flag() {
    let parsed = parse_args(&["--no-mcp"]);
    assert!(parsed.no_mcp);
    assert_eq!(parsed.unknown_flags.len(), 0);
}

#[test]
fn parses_single_skill() {
    let parsed = parse_args(&["--skill", "./skill-dir"]);
    assert_eq!(parsed.skills.unwrap(), ["./skill-dir"]);
}

#[test]
fn parses_multiple_skill_flags() {
    let parsed = parse_args(&["--skill", "./skill-a", "--skill", "./skill-b"]);
    assert_eq!(parsed.skills.unwrap(), ["./skill-a", "./skill-b"]);
}

#[test]
fn parses_single_prompt_template() {
    let parsed = parse_args(&["--prompt-template", "./prompts"]);
    assert_eq!(parsed.prompt_templates.unwrap(), ["./prompts"]);
}

#[test]
fn parses_multiple_prompt_template_flags() {
    let parsed = parse_args(&["--prompt-template", "./one", "--prompt-template", "./two"]);
    assert_eq!(parsed.prompt_templates.unwrap(), ["./one", "./two"]);
}

#[test]
fn parses_single_theme() {
    let parsed = parse_args(&["--theme", "./theme.json"]);
    assert_eq!(parsed.themes.unwrap(), ["./theme.json"]);
}

#[test]
fn parses_multiple_theme_flags() {
    let parsed = parse_args(&["--theme", "./dark.json", "--theme", "./light.json"]);
    assert_eq!(parsed.themes.unwrap(), ["./dark.json", "./light.json"]);
}

#[test]
fn parses_use_theme() {
    let parsed = parse_args(&["--use-theme", "light"]);
    assert_eq!(parsed.use_theme.as_deref(), Some("light"));
}

#[test]
fn reports_when_the_theme_name_value_is_missing() {
    let parsed = parse_args(&["--use-theme", "--print"]);
    assert_eq!(parsed.use_theme, None);
    assert!(parsed.print);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--use-theme requires a theme name".into()
        }]
    );
}

#[test]
fn parses_no_skills_flag() {
    let parsed = parse_args(&["--no-skills"]);
    assert!(parsed.no_skills);
}

#[test]
fn parses_no_prompt_templates_flag() {
    let parsed = parse_args(&["--no-prompt-templates"]);
    assert!(parsed.no_prompt_templates);
}

#[test]
fn parses_no_themes_flag() {
    let parsed = parse_args(&["--no-themes"]);
    assert!(parsed.no_themes);
}

#[test]
fn parses_no_context_files_flag() {
    let parsed = parse_args(&["--no-context-files"]);
    assert!(parsed.no_context_files);
}

#[test]
fn parses_nc_shorthand() {
    let parsed = parse_args(&["-nc"]);
    assert!(parsed.no_context_files);
}

#[test]
fn parses_approve() {
    let parsed = parse_args(&["--approve"]);
    assert_eq!(parsed.project_trust_override, Some(true));
}

#[test]
fn parses_a_shorthand() {
    let parsed = parse_args(&["-a"]);
    assert_eq!(parsed.project_trust_override, Some(true));
}

#[test]
fn parses_no_approve() {
    let parsed = parse_args(&["--no-approve"]);
    assert_eq!(parsed.project_trust_override, Some(false));
}

#[test]
fn parses_na_shorthand() {
    let parsed = parse_args(&["-na"]);
    assert_eq!(parsed.project_trust_override, Some(false));
}

#[test]
fn parses_verbose_flag() {
    let parsed = parse_args(&["--verbose"]);
    assert!(parsed.verbose);
}

#[test]
fn parses_offline_flag() {
    let parsed = parse_args(&["--offline"]);
    assert!(parsed.offline);
}

#[test]
fn parses_regular_mode() {
    let parsed = parse_args(&["--tui-mode", "regular"]);
    assert_eq!(parsed.tui_mode, Some(TuiMode::Regular));
}

#[test]
fn parses_fullscreen_mode() {
    let parsed = parse_args(&["--tui-mode", "fullscreen"]);
    assert_eq!(parsed.tui_mode, Some(TuiMode::Fullscreen));
}

#[test]
fn rejects_invalid_modes() {
    let parsed = parse_args(&["--tui-mode", "other"]);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "Invalid TUI mode \"other\". Valid values: regular, fullscreen".into()
        }]
    );
}

#[test]
fn requires_a_mode() {
    let parsed = parse_args(&["--tui-mode"]);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--tui-mode requires regular or fullscreen".into()
        }]
    );
}

#[test]
fn does_not_recognize_the_old_ui_mode_flag() {
    let parsed = parse_args(&["--ui-mode", "fullscreen"]);
    assert_eq!(parsed.tui_mode, None);
    assert_eq!(
        parsed.unknown_flags.get("ui-mode"),
        Some(&FlagValue::String("fullscreen".into()))
    );
}

#[test]
fn parses_no_tools_flag() {
    let parsed = parse_args(&["--no-tools"]);
    assert!(parsed.no_tools);
}

#[test]
fn parses_nt_shorthand() {
    let parsed = parse_args(&["-nt"]);
    assert!(parsed.no_tools);
}

#[test]
fn parses_no_builtin_tools_flag() {
    let parsed = parse_args(&["--no-builtin-tools"]);
    assert!(parsed.no_builtin_tools);
}

#[test]
fn parses_nbt_shorthand() {
    let parsed = parse_args(&["-nbt"]);
    assert!(parsed.no_builtin_tools);
}

#[test]
fn parses_tools_flag() {
    let parsed = parse_args(&["--tools", "read,bash"]);
    assert_eq!(parsed.tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_t_shorthand() {
    let parsed = parse_args(&["-t", "read,bash"]);
    assert_eq!(parsed.tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_name_and_name_tool_modifiers() {
    let parsed = parse_args(&["-t", "+codemode,-write"]);
    assert_eq!(parsed.tools.unwrap(), ["+codemode", "-write"]);
    assert_eq!(parsed.diagnostics, []);
}

#[test]
fn rejects_tool_names_mixed_with_modifiers() {
    let parsed = parse_args(&["--tools", "read,+codemode"]);
    assert_eq!(parsed.tools, None);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message: "--tools: tool names cannot be mixed with +name or -name entries".into()
        }]
    );
}

#[test]
fn rejects_patterns_in_tool_modifiers() {
    let parsed = parse_args(&["-t", "+mcp__radius__*"]);
    assert_eq!(parsed.tools, None);
    assert_eq!(
        parsed.diagnostics,
        [Diagnostic {
            kind: DiagnosticKind::Error,
            message:
                "-t: +name and -name entries take exact tool names, not patterns: +mcp__radius__*"
                    .into()
        }]
    );
}

#[test]
fn parses_exclude_tools_flag() {
    let parsed = parse_args(&["--exclude-tools", "read,bash"]);
    assert_eq!(parsed.exclude_tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_xt_shorthand() {
    let parsed = parse_args(&["-xt", "read,bash"]);
    assert_eq!(parsed.exclude_tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_no_tools_with_explicit_tools_flags() {
    let parsed = parse_args(&["--no-tools", "--tools", "read,bash"]);
    assert!(parsed.no_tools);
    assert_eq!(parsed.tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_no_builtin_tools_with_explicit_tools_flags() {
    let parsed = parse_args(&["--no-builtin-tools", "--tools", "read,bash"]);
    assert!(parsed.no_builtin_tools);
    assert_eq!(parsed.tools.unwrap(), ["read", "bash"]);
}

#[test]
fn parses_plain_text_messages() {
    let parsed = parse_args(&["hello", "world"]);
    assert_eq!(parsed.messages, ["hello", "world"]);
}

#[test]
fn parses_file_arguments() {
    let parsed = parse_args(&["@README.md", "@src/main.ts"]);
    assert_eq!(parsed.file_args, ["README.md", "src/main.ts"]);
}

#[test]
fn parses_mixed_messages_and_file_args() {
    let parsed = parse_args(&["@file.txt", "explain this", "@image.png"]);
    assert_eq!(parsed.file_args, ["file.txt", "image.png"]);
    assert_eq!(parsed.messages, ["explain this"]);
}

#[test]
fn captures_unknown_long_flags_with_string_values() {
    let parsed = parse_args(&["--unknown-flag", "message"]);
    assert!(parsed.messages.is_empty());
    assert_eq!(
        parsed.unknown_flags.get("unknown-flag"),
        Some(&FlagValue::String("message".into()))
    );
}

#[test]
fn captures_unknown_boolean_long_flags() {
    let parsed = parse_args(&["--unknown-flag"]);
    assert_eq!(
        parsed.unknown_flags.get("unknown-flag"),
        Some(&FlagValue::Boolean(true))
    );
}

#[test]
fn captures_unknown_long_flags_with_equals_syntax() {
    let parsed = parse_args(&["--unknown-flag=value"]);
    assert_eq!(
        parsed.unknown_flags.get("unknown-flag"),
        Some(&FlagValue::String("value".into()))
    );
}

#[test]
fn parses_multiple_flags_together() {
    let parsed = parse_args(&[
        "--provider",
        "anthropic",
        "--model",
        "claude-sonnet",
        "--print",
        "--thinking",
        "high",
        "@prompt.md",
        "Do the task",
    ]);
    assert_eq!(parsed.provider.as_deref(), Some("anthropic"));
    assert_eq!(parsed.model.as_deref(), Some("claude-sonnet"));
    assert!(parsed.print);
    assert_eq!(parsed.thinking, Some(ThinkingLevel::High));
    assert_eq!(parsed.file_args, ["prompt.md"]);
    assert_eq!(parsed.messages, ["Do the task"]);
}

#[test]
fn records_restriction_and_resource_flags_as_typed_in_order_with_their_values() {
    let parsed = parse_args(&[
        "-t",
        "read,grep",
        "--no-extensions",
        "-e",
        "./ext.ts",
        "--extension",
        "/abs/other.ts",
        "--skill",
        "./skills",
        "--append-system-prompt",
        "Be terse",
        "-na",
    ]);
    assert_eq!(
        parsed.resume_flags,
        [
            "-t",
            "read,grep",
            "--no-extensions",
            "-e",
            "./ext.ts",
            "--extension",
            "/abs/other.ts",
            "--skill",
            "./skills",
            "--append-system-prompt",
            "Be terse",
            "-na"
        ]
    );
}

#[test]
fn leaves_out_flags_kept_in_the_session_session_pickers_secrets_cosmetics_and_messages() {
    let parsed = parse_args(&[
        "--model",
        "sonnet",
        "--thinking",
        "high",
        "--api-key",
        "secret",
        "--session",
        "abc",
        "-c",
        "--offline",
        "--tools",
        "read",
        "@notes.md",
        "hello",
        "--",
        "--no-tools",
    ]);
    assert_eq!(parsed.resume_flags, ["--tools", "read"]);
}
