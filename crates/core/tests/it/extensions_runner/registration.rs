use super::*;
use pixy_ai::types::Tool;
use serde_json::{Value, json};

fn register_shortcut(runner: &ExtensionRunner, path: &str, key: &str, description: &str) {
    runner
        .register_extension(path, |api| {
            api.register_shortcut(
                key,
                Some(description.into()),
                Arc::new(|_| Box::pin(async { Ok(()) })),
            )
        })
        .unwrap();
}

fn keybindings(bindings: &[(&str, &[&str])]) -> KeybindingsConfig {
    bindings
        .iter()
        .map(|(action, keys)| {
            (
                (*action).to_owned(),
                keys.iter().map(|key| (*key).to_owned()).collect(),
            )
        })
        .collect()
}

fn assert_blocked(runner: &ExtensionRunner, key: &str, bindings: &KeybindingsConfig) {
    assert!(!runner.get_shortcuts(bindings).contains_key(key));
    assert!(
        runner.get_shortcut_diagnostics()[0]
            .message
            .contains("conflicts with built-in")
    );
}

fn assert_allowed_with_warning(runner: &ExtensionRunner, key: &str, bindings: &KeybindingsConfig) {
    assert!(runner.get_shortcuts(bindings).contains_key(key));
    assert!(
        runner.get_shortcut_diagnostics()[0]
            .message
            .contains("built-in shortcut for app.clipboard.pasteImage")
    );
}

#[test]
fn warns_when_extension_shortcut_conflicts_with_built_in() {
    let runner = runner();
    register_shortcut(&runner, "conflict.ts", "ctrl+c", "Conflicts with built-in");
    assert_blocked(
        &runner,
        "ctrl+c",
        &keybindings(&[("app.interrupt", &["ctrl+c"])]),
    );
}

#[test]
fn allows_shortcut_when_reserved_default_key_is_freed() {
    let runner = runner();
    register_shortcut(&runner, "rebinding.ts", "ctrl+p", "Uses freed default");
    let shortcuts = runner.get_shortcuts(&keybindings(&[("app.model.cycleForward", &["ctrl+n"])]));
    assert!(shortcuts.contains_key("ctrl+p"));
    assert!(
        runner
            .get_shortcut_diagnostics()
            .iter()
            .all(|diagnostic| !diagnostic.message.contains("conflicts with built-in"))
    );
}

#[test]
fn warns_but_allows_non_reserved_builtin_shortcut() {
    let runner = runner();
    let key = if cfg!(windows) { "alt+v" } else { "ctrl+v" };
    register_shortcut(&runner, "non-reserved.ts", key, "Overrides non-reserved");
    assert_allowed_with_warning(
        &runner,
        key,
        &keybindings(&[("app.clipboard.pasteImage", &[key])]),
    );
}

#[test]
fn blocks_shortcuts_for_reserved_actions_even_when_rebound() {
    let runner = runner();
    register_shortcut(
        &runner,
        "rebound-reserved.ts",
        "ctrl+x",
        "Conflicts with rebound reserved",
    );
    assert_blocked(
        &runner,
        "ctrl+x",
        &keybindings(&[("app.interrupt", &["ctrl+x"])]),
    );
}

#[test]
fn blocks_shortcuts_shared_by_reserved_and_non_reserved_actions() {
    let runner = runner();
    register_shortcut(
        &runner,
        "shared-reserved.ts",
        "ctrl+p",
        "Conflicts with shared reserved default",
    );
    assert_blocked(
        &runner,
        "ctrl+p",
        &keybindings(&[
            ("app.model.cycleForward", &["ctrl+p"]),
            ("app.clipboard.pasteImage", &["ctrl+p"]),
        ]),
    );
}

#[test]
fn blocks_shortcuts_when_reserved_action_has_multiple_keys() {
    let runner = runner();
    register_shortcut(
        &runner,
        "multi-reserved.ts",
        "ctrl+y",
        "Conflicts with multi-key reserved",
    );
    assert_blocked(
        &runner,
        "ctrl+y",
        &keybindings(&[("app.clear", &["ctrl+x", "ctrl+y"])]),
    );
}

#[test]
fn warns_but_allows_shortcut_when_non_reserved_action_has_multiple_keys() {
    let runner = runner();
    register_shortcut(
        &runner,
        "multi-non-reserved.ts",
        "ctrl+y",
        "Overrides multi-key non-reserved",
    );
    assert_allowed_with_warning(
        &runner,
        "ctrl+y",
        &keybindings(&[("app.clipboard.pasteImage", &["ctrl+x", "ctrl+y"])]),
    );
}

#[test]
fn warns_when_two_extensions_register_same_shortcut() {
    let runner = runner();
    register_shortcut(&runner, "ext1.ts", "ctrl+shift+x", "First extension");
    register_shortcut(&runner, "ext2.ts", "ctrl+shift+x", "Second extension");
    let shortcuts = runner.get_shortcuts(&KeybindingsConfig::new());
    assert_eq!(
        shortcuts["ctrl+shift+x"].extension_path,
        PathBuf::from("ext2.ts")
    );
    assert!(
        runner.get_shortcut_diagnostics()[0]
            .message
            .contains("shortcut conflict")
    );
}

fn tool(name: &str, description: &str, parameters: Value) -> ToolDefinition {
    ToolDefinition::new(
        Tool {
            name: name.into(),
            description: description.into(),
            parameters,
            constrained_sampling: None,
        },
        name,
        Arc::new(|_| Box::pin(async { Ok(Default::default()) })),
    )
}

#[test]
fn collects_tools_from_multiple_extensions() {
    let runner = runner();
    for (path, name) in [("tool-a.ts", "tool_a"), ("tool-b.ts", "tool_b")] {
        runner
            .register_extension(path, |api| {
                api.register_tool(tool(name, "Test tool", json!({"type":"object"})))
            })
            .unwrap();
    }
    let tools = runner.get_all_registered_tools();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.definition.name())
            .collect::<Vec<_>>(),
        ["tool_a", "tool_b"]
    );
}

#[test]
fn rejects_extension_tools_without_a_parameter_schema() {
    let runner = runner();
    let error = runner
        .register_extension("missing-parameters.js", |api| {
            api.register_tool(tool("noop", "Do nothing", Value::Null))
        })
        .unwrap_err();
    assert!(runner.get_extension_paths().is_empty());
    assert_eq!(
        error,
        "Failed to load extension: Tool \"noop\" registered by extension \"missing-parameters.js\" must define an object parameter schema."
    );
}

#[test]
fn keeps_first_tool_when_two_extensions_register_the_same_name() {
    let runner = runner();
    for (path, description) in [("a-first.ts", "first"), ("b-second.ts", "second")] {
        runner
            .register_extension(path, |api| {
                api.register_tool(tool("shared", description, json!({"type":"object"})))
            })
            .unwrap();
    }
    let tools = runner.get_all_registered_tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition.declaration.description, "first");
    assert_eq!(
        runner
            .get_tool_definition("shared")
            .unwrap()
            .declaration
            .description,
        "first"
    );
}

fn command(runner: &ExtensionRunner, path: &str, name: &str, description: &str) {
    runner
        .register_extension(path, |api| {
            api.register_command(
                name,
                CommandOptions {
                    description: Some(description.into()),
                    get_argument_completions: None,
                    handler: Arc::new(|_| Box::pin(async { Ok(()) })),
                },
            )
        })
        .unwrap();
}

#[test]
fn collects_commands_from_multiple_extensions() {
    let runner = runner();
    command(&runner, "cmd-a.ts", "cmd-a", "Test command");
    command(&runner, "cmd-b.ts", "cmd-b", "Test command");
    let commands = runner.get_registered_commands();
    assert_eq!(
        commands
            .iter()
            .map(|command| command.command.name.as_str())
            .collect::<Vec<_>>(),
        ["cmd-a", "cmd-b"]
    );
    assert_eq!(
        commands
            .iter()
            .map(|command| command.invocation_name.as_str())
            .collect::<Vec<_>>(),
        ["cmd-a", "cmd-b"]
    );
}

#[test]
fn gets_command_by_invocation_name() {
    let runner = runner();
    command(&runner, "cmd.ts", "my-cmd", "My command");
    let command = runner.get_command("my-cmd").unwrap();
    assert_eq!(command.command.name, "my-cmd");
    assert_eq!(command.invocation_name, "my-cmd");
    assert_eq!(
        command.command.options.description.as_deref(),
        Some("My command")
    );
    assert!(runner.get_command("not-exists").is_none());
}

#[test]
fn suffixes_duplicate_extension_commands_in_insertion_order() {
    let runner = runner();
    command(&runner, "cmd-a.ts", "shared-cmd", "First command");
    command(&runner, "cmd-b.ts", "shared-cmd", "Second command");
    let commands = runner.get_registered_commands();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].command.name, "shared-cmd");
    assert_eq!(commands[1].command.name, "shared-cmd");
    assert_eq!(commands[0].invocation_name, "shared-cmd:1");
    assert_eq!(commands[1].invocation_name, "shared-cmd:2");
    assert_eq!(
        commands[0].command.options.description.as_deref(),
        Some("First command")
    );
    assert_eq!(
        commands[1].command.options.description.as_deref(),
        Some("Second command")
    );
    assert!(runner.get_command_diagnostics().is_empty());
    assert_eq!(
        runner
            .get_command("shared-cmd:1")
            .unwrap()
            .command
            .options
            .description
            .as_deref(),
        Some("First command")
    );
    assert_eq!(
        runner
            .get_command("shared-cmd:2")
            .unwrap()
            .command
            .options
            .description
            .as_deref(),
        Some("Second command")
    );
}

#[test]
fn gets_markdown_transformers_in_extension_load_order() {
    let runner = runner();
    for name in ["a", "b"] {
        runner
            .register_extension(name, |api| {
                api.register_markdown_transformer(
                    Arc::new(move |markdown, _| format!("{markdown}{name}")),
                    None,
                )
            })
            .unwrap();
    }
    let transformers = runner.get_markdown_transformers();
    let context = MarkdownTransformContext {
        message_type: MarkdownMessageType::User,
        is_streaming: false,
        available_width: 80,
        message_id: None,
        timestamp: None,
    };
    assert_eq!(transformers.len(), 2);
    assert_eq!(transformers[0]("text", &context), "texta");
    assert_eq!(transformers[1]("text", &context), "textb");
}

#[test]
fn runs_markdown_transformers_only_on_their_message_types() {
    use MarkdownMessageType::*;
    let runner = runner();
    runner
        .register_extension("markdown-default.ts", |api| {
            api.register_markdown_transformer(
                Arc::new(|markdown, _| format!("{markdown} default")),
                None,
            )
        })
        .unwrap();
    runner
        .register_extension("markdown-opt-in.ts", |api| {
            api.register_markdown_transformer(
                Arc::new(|markdown, _| format!("{markdown} opt-in")),
                Some(&[Assistant, Changelog]),
            )
        })
        .unwrap();
    let transformers = runner.get_markdown_transformers();
    for (message_type, expected) in [
        (User, "text default"),
        (AssistantThinking, "text default"),
        (Assistant, "text default opt-in"),
        (Changelog, "text opt-in"),
        (Custom, "text"),
    ] {
        let context = MarkdownTransformContext {
            message_type,
            is_streaming: false,
            available_width: 80,
            message_id: None,
            timestamp: None,
        };
        assert_eq!(
            transformers
                .iter()
                .fold("text".to_owned(), |current, transform| transform(
                    &current, &context
                )),
            expected
        );
    }
}

#[test]
fn gets_message_renderer_by_type() {
    let runner = runner();
    runner
        .register_extension("renderer.ts", |api| {
            api.register_message_renderer("my-type", Arc::new(|_, _| None))
        })
        .unwrap();
    assert!(runner.get_message_renderer("my-type").is_some());
    assert!(runner.get_message_renderer("not-exists").is_none());
}

#[test]
fn gets_entry_renderer_by_type() {
    let runner = runner();
    runner
        .register_extension("entry-renderer.ts", |api| {
            api.register_entry_renderer("my-entry", Arc::new(|_, _| None))
        })
        .unwrap();
    assert!(runner.get_entry_renderer("my-entry").is_some());
    assert!(runner.get_entry_renderer("not-exists").is_none());
}

#[test]
fn collects_flags_from_extensions() {
    let runner = runner();
    runner
        .register_extension("with-flag.ts", |api| {
            api.register_flag("my-flag", FlagType::Boolean, Some("My flag".into()), None)
        })
        .unwrap();
    assert!(runner.get_flags().contains_key("my-flag"));
}

#[test]
fn keeps_first_flag_when_two_extensions_register_the_same_name() {
    let runner = runner();
    for (name, default) in [("first", true), ("second", false)] {
        runner
            .register_extension(name, |api| {
                api.register_flag(
                    "shared-flag",
                    FlagType::Boolean,
                    Some(name.into()),
                    Some(FlagValue::Boolean(default)),
                )
            })
            .unwrap();
    }
    assert_eq!(
        runner.get_flags()["shared-flag"].description.as_deref(),
        Some("first")
    );
    assert_eq!(
        runner.get_flag_values()["shared-flag"],
        FlagValue::Boolean(true)
    );
}

#[test]
fn rejects_default_values_that_do_not_match_the_flag_type() {
    let runner = runner();
    let error = runner
        .register_extension("bad-flag-default.ts", |api| {
            api.register_flag(
                "safe-mode",
                FlagType::Boolean,
                None,
                Some(FlagValue::String("false".into())),
            )
        })
        .unwrap_err();
    assert!(runner.get_extension_paths().is_empty());
    assert!(error.contains("Invalid default for flag \"safe-mode\": expected boolean, got string"));
    assert!(!runner.get_flag_values().contains_key("safe-mode"));
}

#[test]
fn can_set_flag_values() {
    let runner = runner();
    runner
        .register_extension("flag.ts", |api| {
            api.register_flag(
                "test-flag",
                FlagType::Boolean,
                Some("Test flag".into()),
                None,
            )
        })
        .unwrap();
    runner.set_flag_value("--test-flag", FlagValue::Boolean(true));
    assert_eq!(
        runner.get_flag_values()["--test-flag"],
        FlagValue::Boolean(true)
    );
}

#[test]
fn resolves_tool_renderers_in_extension_load_order() {
    let runner = runner();
    let render_call: ToolCallRenderer = Arc::new(|_, _| Arc::new(()));
    runner
        .register_extension("first", |api| {
            let render_call = render_call.clone();
            api.register_tool_renderer(Arc::new(move |name, next| {
                if name == "a" {
                    Some(ToolRenderers {
                        render_call: Some(render_call.clone()),
                        ..Default::default()
                    })
                } else {
                    next()
                }
            }))
        })
        .unwrap();
    runner
        .register_extension("second", |api| {
            api.register_tool_renderer(Arc::new(|_, next| {
                next().or(Some(ToolRenderers {
                    render_shell: Some(RenderShell::SelfFraming),
                    ..Default::default()
                }))
            }))
        })
        .unwrap();

    let a = runner.resolve_tool_renderers("a", || None).unwrap();
    assert!(Arc::ptr_eq(a.render_call.as_ref().unwrap(), &render_call));
    assert!(a.render_shell.is_none());
    let b = runner.resolve_tool_renderers("b", || None).unwrap();
    assert_eq!(b.render_shell, Some(RenderShell::SelfFraming));
    assert!(b.render_call.is_none());
    let base = runner
        .resolve_tool_renderers("b", || {
            Some(ToolRenderers {
                render_call: Some(render_call.clone()),
                ..Default::default()
            })
        })
        .unwrap();
    assert!(Arc::ptr_eq(
        base.render_call.as_ref().unwrap(),
        &render_call
    ));
    assert!(base.render_shell.is_none());
}
