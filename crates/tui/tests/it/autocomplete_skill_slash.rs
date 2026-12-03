use std::sync::Arc;

use pixy_tui::autocomplete::{
    AutocompleteItem, AutocompleteProvider, CombinedAutocompleteProvider, CommandEntry,
    SlashCommand, SuggestionOptions,
};

fn command(name: &str, description: &str) -> CommandEntry {
    SlashCommand {
        name: name.to_string(),
        description: Some(description.to_string()),
        ..SlashCommand::default()
    }
    .into()
}

fn commands() -> Vec<CommandEntry> {
    vec![
        command("skill:deep-research", "Multi-agent deep research"),
        command(
            "skill:research-idea",
            "Refine a raw idea into a falsifiable seed",
        ),
        command("skill:to-sidecar", "Route work to a sidecar"),
        command("skill:brainstorm", "Generate ideas"),
        command("model", "Select the active model"),
    ]
}

fn provider(commands: Vec<CommandEntry>) -> CombinedAutocompleteProvider {
    CombinedAutocompleteProvider::new(commands, "/tmp", None, "/tmp")
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn suggestions_for(prefix: &str) -> Vec<String> {
    let provider = provider(commands());
    let line = format!("/{prefix}");
    let result = provider
        .get_suggestions(
            std::slice::from_ref(&line),
            0,
            units(&line),
            &SuggestionOptions::default(),
        )
        .unwrap_or_else(|| panic!("expected suggestions for \"/{prefix}\""));
    result.items.into_iter().map(|item| item.value).collect()
}

#[test]
fn ranks_skill_research_idea_first_for_query_idea() {
    let items = suggestions_for("idea");
    assert_eq!(items[0], "skill:research-idea");
    let position = |name: &str| items.iter().position(|item| item == name);
    assert!(position("skill:deep-research") > position("skill:research-idea"));
}

#[test]
fn keeps_ordinary_slash_commands_matching() {
    assert!(suggestions_for("mod").contains(&"model".to_string()));
}

#[test]
fn completes_commands_after_leading_whitespace_and_preserves_it() {
    let provider = provider(vec![
        SlashCommand {
            name: "model".into(),
            ..SlashCommand::default()
        }
        .into(),
    ]);
    for (line, expected) in [
        (" /", " /model "),
        ("  /mod", "  /model "),
        ("\t/mod", "\t/model "),
    ] {
        let lines = [line.to_string()];
        let result = provider
            .get_suggestions(&lines, 0, units(line), &SuggestionOptions::default())
            .unwrap();
        assert_eq!(result.prefix, line.trim_start());
        assert_eq!(
            result
                .items
                .iter()
                .map(|item| item.value.as_str())
                .collect::<Vec<_>>(),
            ["model"]
        );
        let applied =
            provider.apply_completion(&lines, 0, units(line), &result.items[0], &result.prefix);
        assert_eq!(applied.lines[0], expected);
        assert_eq!(applied.cursor_col, units(expected));
    }
}

#[test]
fn completes_command_arguments_after_leading_whitespace() {
    let provider = provider(vec![
        SlashCommand {
            name: "model".into(),
            get_argument_completions: Some(Arc::new(|prefix: &str| {
                assert_eq!(prefix, "son");
                Some(vec![AutocompleteItem {
                    value: "sonnet".into(),
                    label: "sonnet".into(),
                    description: None,
                }])
            })),
            ..SlashCommand::default()
        }
        .into(),
    ]);
    let line = "  /model son";
    let lines = [line.to_string()];
    let result = provider
        .get_suggestions(&lines, 0, units(line), &SuggestionOptions::default())
        .unwrap();
    assert_eq!(result.prefix, "son");
    let applied =
        provider.apply_completion(&lines, 0, units(line), &result.items[0], &result.prefix);
    assert_eq!(applied.lines[0], "  /model sonnet");
}

#[test]
fn keeps_explicit_skill_queries_working() {
    assert!(suggestions_for("skill:side").contains(&"skill:to-sidecar".to_string()));
}

#[test]
fn lists_skills_while_typing_the_skill_prefix() {
    let items = suggestions_for("skill");
    let skills: Vec<String> = items
        .into_iter()
        .filter(|item| item.starts_with("skill:"))
        .collect();
    assert_eq!(
        skills,
        [
            "skill:deep-research",
            "skill:research-idea",
            "skill:to-sidecar",
            "skill:brainstorm"
        ]
    );
}

#[test]
fn keeps_fuzzy_skill_prefix_shorthand_working() {
    assert!(suggestions_for("skbra").contains(&"skill:brainstorm".to_string()));
}

#[test]
fn describes_commands_with_argument_hints_and_skips_empty_descriptions() {
    let provider = provider(vec![
        SlashCommand {
            name: "open".into(),
            description: Some("Open a file".into()),
            argument_hint: Some("<path>".into()),
            ..SlashCommand::default()
        }
        .into(),
        SlashCommand {
            name: "close".into(),
            argument_hint: Some("[all]".into()),
            ..SlashCommand::default()
        }
        .into(),
        SlashCommand {
            name: "quit".into(),
            ..SlashCommand::default()
        }
        .into(),
    ]);
    let line = "/".to_string();
    let result = provider
        .get_suggestions(&[line], 0, 1, &SuggestionOptions::default())
        .unwrap();
    let descriptions: Vec<Option<&str>> = result
        .items
        .iter()
        .map(|item| item.description.as_deref())
        .collect();
    assert_eq!(
        descriptions,
        [Some("<path> — Open a file"), Some("[all]"), None]
    );
}
