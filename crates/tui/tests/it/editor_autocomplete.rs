use pixy_tui::components::editor::Cursor;
use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pixy_tui::autocomplete::{
    AppliedCompletion, ArgumentCompletions, AutocompleteItem, AutocompleteProvider,
    AutocompleteSuggestions, CombinedAutocompleteProvider, CommandEntry, PendingSuggestions,
    SlashCommand, SuggestionOptions, SuggestionRequest,
};
use tempfile::TempDir;

fn argument_provider(
    command: &'static str,
    values: &'static [&'static str],
    filter: bool,
) -> Rc<MockProvider> {
    MockProvider::new(move |lines, cursor_line, cursor_col, _| {
        let before = before_cursor(lines, cursor_line, cursor_col);
        let argument = command_argument(&before, command)?;
        let items: Vec<AutocompleteItem> = values
            .iter()
            .filter(|value| !filter || value.starts_with(&argument))
            .map(|value| item(value, value))
            .collect();
        (!items.is_empty())
            .then(|| suggestions(&argument, items))
            .flatten()
    })
}
use crate::editor_support::*;
use pixy_tui::tui::Component;

#[test]
fn moves_the_autocomplete_selection_with_selection_page_keys_hash_7629() {
    let mut editor = editor();
    let submitted = capture_submit(&mut editor);
    editor.set_autocomplete_provider(MockProvider::new(|_, _, _, _| {
        suggestions(
            "/",
            (0..12)
                .map(|index| item(&format!("/command-{index}"), &format!("command-{index}")))
                .collect(),
        )
    }));
    assert!(!editor.captures_viewport_input());
    editor.handle_input("/");
    assert!(editor.captures_viewport_input());
    editor.handle_input("\x1b[6~");
    editor.handle_input("\x1b[6~");
    editor.handle_input("\x1b[5~");
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), "/command-5");
}

#[test]
fn triggers_and_debounces_symbol_completion_after_cjk_punctuation() {
    let rig = Rig::new(80.0, 24.0);
    let mut befores: Vec<String> = vec!["查看，".to_string(), "\u{3000}".to_string()];
    befores.extend(
        "，．：；！？（）［］｛｝“”‘’…—。、「」『』《》【】"
            .chars()
            .map(String::from),
    );
    befores.extend(["(", "see (", "`", "["].map(String::from));
    for before in &befores {
        for trigger in ["@", "#", "$", "-"] {
            let mut editor = rig.editor();
            let requests = Rc::new(RefCell::new(Vec::<String>::new()));
            let sink = Rc::clone(&requests);
            editor.set_autocomplete_provider(MockProvider::with_triggers(
                &["$", "-"],
                move |lines, cursor_line, cursor_col, _| {
                    sink.borrow_mut()
                        .push(before_cursor(lines, cursor_line, cursor_col));
                    None
                },
            ));
            editor.set_text(before);
            editor.handle_input(trigger);
            rig.advance(19.0);
            editor.poll();
            assert_eq!(*requests.borrow(), Vec::<String>::new());
            rig.advance(1.0);
            editor.poll();
            assert_eq!(*requests.borrow(), vec![format!("{before}{trigger}")]);
            editor.handle_input("r");
            editor.handle_input("e");
            rig.advance(19.0);
            editor.poll();
            assert_eq!(requests.borrow().len(), 1);
            rig.advance(1.0);
            editor.poll();
            assert_eq!(
                *requests.borrow(),
                vec![format!("{before}{trigger}"), format!("{before}{trigger}re")]
            );
        }
    }
}

#[test]
fn does_not_auto_trigger_after_cjk_letters_or_for_unprefixed_paths() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let requests = Rc::new(Cell::new(0));
    let counter = Rc::clone(&requests);
    editor.set_autocomplete_provider(MockProvider::new(move |_, _, _, _| {
        counter.set(counter.get() + 1);
        None
    }));
    for text in [
        "user@example.com",
        "张三@example.com",
        "查看@src",
        "あ@src",
        "カ@src",
        "한@src",
        "ㄅ@src",
        "𠮷@src",
        "か\u{3099}@src",
        "禰\u{e0100}@src",
        "々@src",
        "Ａ@src",
        "文档@备份",
        "prefix#123",
        "foo(@src",
        "问题#123",
        "查看，/path/",
        "查看，./文档/",
        "src/index.ts",
        "./文档/说明.md",
        "文档/说明.md",
        "查看src/index.ts",
    ] {
        editor.set_text("");
        type_chars(&mut editor, text);
        rig.advance(20.0);
        editor.poll();
        assert_eq!(requests.get(), 0, "{text}");
    }
}

#[test]
fn requests_path_completion_after_cjk_punctuation_only_on_tab() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let requests = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let sink = Rc::clone(&requests);
    editor.set_autocomplete_provider(MockProvider::new(
        move |lines, cursor_line, cursor_col, options| {
            sink.borrow_mut()
                .push((before_cursor(lines, cursor_line, cursor_col), options.force));
            None
        },
    ));
    let text = "查看，/path/";
    type_chars(&mut editor, text);
    rig.advance(20.0);
    editor.poll();
    assert!(requests.borrow().is_empty());
    editor.handle_input("\t");
    assert_eq!(*requests.borrow(), vec![(text.to_string(), true)]);
}

#[test]
fn completes_chinese_path_prefixes_after_whitespace_or_cjk_punctuation_with_tab() {
    let base_dir = TempDir::new().unwrap();
    fs::create_dir(base_dir.path().join("文档")).unwrap();
    fs::write(base_dir.path().join("文档").join("说明.md"), "text").unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    let mut editor = editor();
    editor.set_autocomplete_provider(Rc::new(CombinedAutocompleteProvider::new(
        Vec::new(),
        &base,
        None,
        &base,
    )));
    for separator in [" ", "\t", "\u{3000}", "\u{a0}", "，", "。"] {
        editor.set_text(&format!("查看{separator}"));
        let before = editor.get_text();
        editor.handle_input("文");
        editor.handle_input("\t");
        assert_eq!(editor.get_text(), format!("{before}文档/"));
        editor.handle_input("说");
        editor.handle_input("\t");
        assert_eq!(editor.get_text(), format!("{before}文档/说明.md"));
        assert_eq!(
            editor.get_cursor(),
            Cursor {
                line: 0,
                col: units(&editor.get_text())
            }
        );
    }
}

#[test]
fn enter_on_a_tab_path_menu_with_a_prefix_completes_without_submitting() {
    let mut editor = editor();
    let submitted = capture_submits(&mut editor);
    editor.set_autocomplete_provider(MockProvider::new(|_, _, _, _| {
        suggestions(
            "/tmp/x/fi",
            vec![
                item("/tmp/x/file-one.md", "file-one.md"),
                item("/tmp/x/file-two.md", "file-two.md"),
            ],
        )
    }));
    editor.set_text("look at /tmp/x/fi");
    editor.handle_input("\t");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert!(submitted.borrow().is_empty());
    assert_eq!(editor.get_text(), "look at /tmp/x/file-one.md");
}

#[test]
fn enter_on_an_argument_menu_with_a_prefix_completes_without_submitting() {
    let base_dir = TempDir::new().unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    let mut editor = editor();
    let submitted = capture_submits(&mut editor);
    let completions: ArgumentCompletions = Arc::new(|prefix: &str| {
        prefix
            .starts_with('/')
            .then(|| vec![item("/tmp/alpha", "alpha")])
    });
    editor.set_autocomplete_provider(Rc::new(CombinedAutocompleteProvider::new(
        vec![CommandEntry::Command(SlashCommand {
            name: "open".to_string(),
            get_argument_completions: Some(completions),
            ..SlashCommand::default()
        })],
        &base,
        None,
        &base,
    )));
    type_chars(&mut editor, "/open /tm");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert!(submitted.borrow().is_empty());
    assert_eq!(editor.get_text(), "/open /tmp/alpha");
}

#[test]
fn enter_on_a_tab_slash_command_menu_submits_the_command() {
    let base_dir = TempDir::new().unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    let mut editor = editor();
    let submitted = capture_submits(&mut editor);
    editor.set_autocomplete_provider(Rc::new(CombinedAutocompleteProvider::new(
        vec![
            CommandEntry::Command(SlashCommand {
                name: "model".to_string(),
                ..SlashCommand::default()
            }),
            CommandEntry::Command(SlashCommand {
                name: "session".to_string(),
                ..SlashCommand::default()
            }),
        ],
        &base,
        None,
        &base,
    )));
    editor.set_text("/mo");
    editor.handle_input("\t");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(*submitted.borrow(), vec!["/model".to_string()]);
}

#[test]
fn ends_unquoted_trigger_and_debounce_contexts_at_whitespace_or_cjk_punctuation() {
    let rig = Rig::new(80.0, 24.0);
    for separator in [" ", "\u{3000}", "，", "。"] {
        for trigger in ["@", "#", "$"] {
            let mut editor = rig.editor();
            let requests = Rc::new(RefCell::new(Vec::<String>::new()));
            let sink = Rc::clone(&requests);
            let prefix = format!("{trigger}src");
            let expected = prefix.clone();
            editor.set_autocomplete_provider(MockProvider::with_triggers(
                &["$"],
                move |lines, cursor_line, cursor_col, _| {
                    let text = before_cursor(lines, cursor_line, cursor_col);
                    sink.borrow_mut().push(text.clone());
                    (text == expected)
                        .then(|| {
                            suggestions(&expected, vec![item(&format!("{expected}/"), "src/")])
                        })
                        .flatten()
                },
            ));
            editor.set_text(&format!("{trigger}sr"));
            editor.handle_input("c");
            rig.advance(20.0);
            editor.poll();
            assert!(editor.is_showing_autocomplete());
            editor.handle_input(separator);
            assert_eq!(
                *requests.borrow(),
                vec![prefix.clone(), format!("{prefix}{separator}")]
            );
            assert!(!editor.is_showing_autocomplete());
            editor.handle_input("文");
            rig.advance(20.0);
            editor.poll();
            assert_eq!(
                *requests.borrow(),
                vec![prefix.clone(), format!("{prefix}{separator}")]
            );
        }
    }
}

#[test]
fn re_triggers_cjk_path_completion_after_accepting_directories_and_deleting() {
    let rig = Rig::new(80.0, 24.0);
    let base_dir = TempDir::new().unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    for directory in ["文档", "我的 文档", "资料，归档"] {
        let quoted = directory != "文档";
        let initial = if quoted {
            format!("@\"{}", slice16(directory, 0, 2))
        } else {
            "@文".to_string()
        };
        let directory_value = if quoted {
            format!("@\"{directory}/\"")
        } else {
            format!("@{directory}/")
        };
        let file_value = if quoted {
            format!("@\"{directory}/说明.md\"")
        } else {
            format!("@{directory}/说明.md")
        };
        let file_prefix = if quoted {
            format!("@\"{directory}/说")
        } else {
            format!("@{directory}/说")
        };
        let mut editor = rig.editor();
        let (initial_prefix, dir_value, file_value_for, file_prefix_for) = (
            initial.clone(),
            directory_value.clone(),
            file_value.clone(),
            file_prefix.clone(),
        );
        let directory_label = format!("{directory}/");
        editor.set_autocomplete_provider(MockProvider::delegating(
            CombinedAutocompleteProvider::new(Vec::new(), &base, None, &base),
            move |lines, cursor_line, cursor_col, _| {
                let before = before_cursor(lines, cursor_line, cursor_col);
                let at = before.find('@')?;
                let prefix = before[at..].to_string();
                if prefix == initial_prefix {
                    return suggestions(&prefix, vec![item(&dir_value, &directory_label)]);
                }
                (prefix == file_prefix_for)
                    .then(|| suggestions(&prefix, vec![item(&file_value_for, "说明.md")]))
                    .flatten()
            },
        ));
        editor.set_text(&format!("查看：{initial}"));
        editor.handle_input("\t");
        assert_eq!(editor.get_text(), format!("查看：{directory_value}"));
        assert!(!editor.is_showing_autocomplete());
        editor.handle_input("说");
        rig.advance(20.0);
        editor.poll();
        assert!(editor.is_showing_autocomplete());
        for deletion in ["\x7f", "\x1b[3~"] {
            editor.handle_input("错");
            rig.advance(20.0);
            editor.poll();
            assert!(!editor.is_showing_autocomplete());
            if deletion == "\x1b[3~" {
                editor.handle_input("\x1b[D");
            }
            editor.handle_input(deletion);
            rig.advance(20.0);
            editor.poll();
            assert!(editor.is_showing_autocomplete());
        }
        editor.handle_input("\t");
        assert_eq!(editor.get_text(), format!("查看：{file_value} "));
        assert_eq!(
            editor.get_cursor(),
            Cursor {
                line: 0,
                col: units(&editor.get_text())
            }
        );
    }
}

#[test]
fn auto_applies_single_force_file_suggestion_without_showing_menu() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|lines, _, cursor_col, options| {
        if !options.force {
            return None;
        }
        let prefix = slice16(lines.first().map_or("", String::as_str), 0, cursor_col);
        (prefix == "Work")
            .then(|| suggestions("Work", vec![item("Workspace/", "Workspace/")]))
            .flatten()
    }));
    type_chars(&mut editor, "Work");
    assert_eq!(editor.get_text(), "Work");
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "Workspace/");
    assert!(!editor.is_showing_autocomplete());
    editor.handle_input("\x1b[45;5u");
    assert_eq!(editor.get_text(), "Work");
}

#[test]
fn shows_menu_when_force_file_has_multiple_suggestions() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|lines, _, cursor_col, options| {
        if !options.force {
            return None;
        }
        let prefix = slice16(lines.first().map_or("", String::as_str), 0, cursor_col);
        (prefix == "src")
            .then(|| {
                suggestions(
                    "src",
                    vec![item("src/", "src/"), item("src.txt", "src.txt")],
                )
            })
            .flatten()
    }));
    type_chars(&mut editor, "src");
    assert_eq!(editor.get_text(), "src");
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "src");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "src/");
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn keeps_suggestions_open_when_typing_in_force_mode_tab_triggered() {
    let mut editor = editor();
    let all_files = ["readme.md", "package.json", "src/", "dist/"];
    editor.set_autocomplete_provider(MockProvider::new(move |lines, _, cursor_col, options| {
        let prefix = slice16(lines.first().map_or("", String::as_str), 0, cursor_col);
        let should_match = options.force || prefix.contains('/') || prefix.starts_with('.');
        if !should_match {
            return None;
        }
        let filtered: Vec<AutocompleteItem> = all_files
            .iter()
            .filter(|file| file.to_lowercase().starts_with(&prefix.to_lowercase()))
            .map(|file| item(file, file))
            .collect();
        (!filtered.is_empty())
            .then(|| suggestions(&prefix, filtered))
            .flatten()
    }));
    editor.handle_input("\t");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("r");
    assert_eq!(editor.get_text(), "r");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("e");
    assert_eq!(editor.get_text(), "re");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "readme.md");
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn debounces_at_autocomplete_while_typing() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let calls = Rc::new(Cell::new(0));
    let counter = Rc::clone(&calls);
    editor.set_autocomplete_provider(MockProvider::new(
        move |lines, cursor_line, cursor_col, _| {
            counter.set(counter.get() + 1);
            suggestions(
                &before_cursor(lines, cursor_line, cursor_col),
                vec![item("@main.ts", "main.ts")],
            )
        },
    ));
    type_chars(&mut editor, "@mai");
    assert_eq!(calls.get(), 0);
    assert!(!editor.is_showing_autocomplete());
    rig.advance(50.0);
    editor.poll();
    assert_eq!(calls.get(), 1);
    assert!(editor.is_showing_autocomplete());
}

#[test]
fn re_queries_the_autocomplete_picker_when_the_cursor_moves_back_into_the_command_name() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|lines, cursor_line, cursor_col, _| {
        let before = before_cursor(lines, cursor_line, cursor_col);
        if !before.starts_with('/') {
            return None;
        }
        if let Some(space) = before.find(' ') {
            return suggestions(
                &before[space + 1..],
                vec![
                    item("repo", "repo"),
                    item("message", "message"),
                    item("help", "help"),
                ],
            );
        }
        suggestions(&before, vec![item("cmd", "cmd")])
    }));
    type_chars(&mut editor, "/cmd ");
    assert_eq!(editor.get_text(), "/cmd ");
    assert!(editor.is_showing_autocomplete());
    let at_arg = editor
        .render(80)
        .iter()
        .map(|line| plain(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        at_arg.contains("repo"),
        "argument menu should be visible at `/cmd `"
    );
    editor.handle_input("\x1b[D");
    let after_move = editor
        .render(80)
        .iter()
        .map(|line| plain(line))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !after_move.contains("repo"),
        "stale argument menu must not survive the cursor move"
    );
    assert!(
        !after_move.contains("message"),
        "stale argument menu must not survive the cursor move"
    );
}

#[test]
fn debounces_hash_autocomplete_while_typing() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let calls = Rc::new(Cell::new(0));
    let counter = Rc::clone(&calls);
    editor.set_autocomplete_provider(MockProvider::new(
        move |lines, cursor_line, cursor_col, _| {
            counter.set(counter.get() + 1);
            suggestions(
                &before_cursor(lines, cursor_line, cursor_col),
                vec![item("#2983", "#2983")],
            )
        },
    ));
    type_chars(&mut editor, "#298");
    assert_eq!(calls.get(), 0);
    assert!(!editor.is_showing_autocomplete());
    rig.advance(50.0);
    editor.poll();
    assert_eq!(calls.get(), 1);
    assert!(editor.is_showing_autocomplete());
}

#[test]
fn debounces_custom_triggercharacters_autocomplete_while_typing() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let calls = Rc::new(Cell::new(0));
    let counter = Rc::clone(&calls);
    editor.set_autocomplete_provider(MockProvider::with_triggers(
        &["$"],
        move |lines, cursor_line, cursor_col, _| {
            counter.set(counter.get() + 1);
            suggestions(
                &before_cursor(lines, cursor_line, cursor_col),
                vec![item("$skill-name", "skill-name")],
            )
        },
    ));
    type_chars(&mut editor, "$sk");
    assert_eq!(calls.get(), 0);
    rig.advance(50.0);
    editor.poll();
    assert_eq!(calls.get(), 1);
    assert!(editor.is_showing_autocomplete());
}

#[test]
fn resets_custom_triggercharacters_when_provider_changes() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let calls = Rc::new(Cell::new(0));
    let counter = Rc::clone(&calls);
    editor.set_autocomplete_provider(MockProvider::with_triggers(&["$"], |_, _, _, _| {
        suggestions("$", vec![item("$skill-name", "skill-name")])
    }));
    editor.set_autocomplete_provider(MockProvider::new(move |_, _, _, _| {
        counter.set(counter.get() + 1);
        suggestions("$", vec![item("$skill-name", "skill-name")])
    }));
    editor.handle_input("$");
    editor.handle_input("s");
    rig.advance(50.0);
    editor.poll();
    assert_eq!(calls.get(), 0);
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn hides_autocomplete_when_backspacing_slash_command_to_empty() {
    let mut editor = editor();
    editor.set_autocomplete_provider(MockProvider::new(|lines, _, cursor_col, _| {
        let prefix = slice16(lines.first().map_or("", String::as_str), 0, cursor_col);
        let query = prefix.strip_prefix('/')?;
        let filtered: Vec<AutocompleteItem> = [
            ("/model", "model", "Change model"),
            ("/help", "help", "Show help"),
        ]
        .iter()
        .filter(|(value, _, _)| value.starts_with(query))
        .map(|(value, label, description)| AutocompleteItem {
            value: (*value).to_string(),
            label: (*label).to_string(),
            description: Some((*description).to_string()),
        })
        .collect();
        (!filtered.is_empty())
            .then(|| suggestions(&prefix, filtered))
            .flatten()
    }));
    editor.handle_input("/");
    assert_eq!(editor.get_text(), "/");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\x7f");
    assert_eq!(editor.get_text(), "");
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn applies_exact_typed_slash_argument_value_on_enter_even_when_first_item_is_highlighted() {
    let mut editor = editor();
    editor.set_autocomplete_provider(argument_provider(
        "/argtest",
        &["one", "two", "three"],
        true,
    ));
    type_chars(&mut editor, "/argtest two");
    assert_eq!(editor.get_text(), "/argtest two");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "/argtest two");
}

#[test]
fn selects_first_prefix_match_on_enter_when_typed_arg_is_not_exact_match() {
    let mut editor = editor();
    editor.set_autocomplete_provider(argument_provider(
        "/argtest",
        &["two", "three", "twelve"],
        true,
    ));
    type_chars(&mut editor, "/argtest t");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "/argtest two");
}

#[test]
fn highlights_unique_prefix_match_as_user_types_before_full_exact_match() {
    let mut editor = editor();
    editor.set_autocomplete_provider(argument_provider(
        "/argtest",
        &["one", "two", "three"],
        false,
    ));
    type_chars(&mut editor, "/argtest tw");
    assert_eq!(editor.get_text(), "/argtest tw");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "/argtest two");
}

#[test]
fn selects_first_prefix_match_when_multiple_items_match() {
    let mut editor = editor();
    editor.set_autocomplete_provider(argument_provider(
        "/argtest",
        &["one", "two", "three"],
        false,
    ));
    type_chars(&mut editor, "/argtest t");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "/argtest two");
}

#[test]
fn works_for_built_in_style_command_argument_completion_path_model_like() {
    let mut editor = editor();
    editor.set_autocomplete_provider(argument_provider(
        "/model",
        &["gpt-4o", "gpt-4o-mini", "claude-sonnet"],
        true,
    ));
    type_chars(&mut editor, "/model gpt-4o-mini");
    assert_eq!(editor.get_text(), "/model gpt-4o-mini");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\r");
    assert_eq!(editor.get_text(), "/model gpt-4o-mini");
}

#[test]
fn awaits_async_slash_command_argument_completions() {
    let base_dir = TempDir::new().unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    let mut editor = editor();
    let completions: ArgumentCompletions = Arc::new(|prefix: &str| {
        prefix
            .starts_with('s')
            .then(|| vec![item("skill-a", "skill-a")])
    });
    editor.set_autocomplete_provider(Rc::new(CombinedAutocompleteProvider::new(
        vec![CommandEntry::Command(SlashCommand {
            name: "load-skills".to_string(),
            description: Some("Load skills".to_string()),
            get_argument_completions: Some(completions),
            ..SlashCommand::default()
        })],
        &base,
        None,
        &base,
    )));
    editor.set_text("/load-skills ");
    editor.handle_input("s");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "/load-skills skill-a");
    assert!(!editor.is_showing_autocomplete());
}

#[test]
fn does_not_show_argument_completions_when_command_has_no_argument_completer() {
    let base_dir = TempDir::new().unwrap();
    let base = base_dir.path().to_string_lossy().into_owned();
    let mut editor = editor();
    let completions: ArgumentCompletions =
        Arc::new(|_: &str| Some(vec![item("claude-opus", "claude-opus")]));
    editor.set_autocomplete_provider(Rc::new(CombinedAutocompleteProvider::new(
        vec![
            CommandEntry::Command(SlashCommand {
                name: "help".to_string(),
                description: Some("Show help".to_string()),
                ..SlashCommand::default()
            }),
            CommandEntry::Command(SlashCommand {
                name: "model".to_string(),
                description: Some("Switch model".to_string()),
                get_argument_completions: Some(completions),
                ..SlashCommand::default()
            }),
        ],
        &base,
        None,
        &base,
    )));
    type_chars(&mut editor, "/he");
    assert!(editor.is_showing_autocomplete());
    editor.handle_input("\t");
    assert_eq!(editor.get_text(), "/help ");
    assert!(!editor.is_showing_autocomplete());
}

struct SlowPending {
    clock: Rc<Cell<f64>>,
    due: f64,
}

impl PendingSuggestions for SlowPending {
    fn poll(&mut self) -> Option<Option<AutocompleteSuggestions>> {
        (self.clock.get() >= self.due)
            .then(|| suggestions("@main", vec![item("@main.ts", "main.ts")]))
    }
}

struct SlowProvider {
    clock: Rc<Cell<f64>>,
    aborts: Arc<AtomicUsize>,
}

#[test]
fn displays_pending_autocomplete_from_screen_timers_without_more_input() {
    let mut screen = crate::alt_support::AltHarness::new(80.0, 24.0);
    let rig = Rig::new(80.0, 24.0);
    let mut context = rig.context();
    context.clock = screen.tui.clock_source();
    context.handle = screen.tui.handle();
    context.terminal = screen.terminal.clone();
    let clock = Rc::new(Cell::new(0.0));
    let mut editor =
        pixy_tui::components::editor::Editor::new(context, rig.theme(), Default::default());
    editor.set_autocomplete_provider(Rc::new(SlowProvider {
        clock: Rc::clone(&clock),
        aborts: Arc::default(),
    }));
    let (editor, component) = crate::components_support::shared(editor);
    screen.tui.add_child(component.clone());
    screen.tui.set_focus(Some(component));
    screen.start();

    for key in ["@", "m", "a", "i", "n"] {
        screen.send_input(key);
    }
    screen.wait_for_render();
    assert!(screen.tui.next_deadline().is_some());
    screen.advance(300.0);
    assert!(!editor.borrow().is_showing_autocomplete());
    clock.set(500.0);
    screen.advance(500.0);
    assert!(screen.viewport_contains("main.ts"));
}

impl AutocompleteProvider for SlowProvider {
    fn get_suggestions(
        &self,
        _lines: &[String],
        _cursor_line: usize,
        _cursor_col: usize,
        _options: &SuggestionOptions,
    ) -> Option<AutocompleteSuggestions> {
        None
    }

    fn request_suggestions(
        &self,
        _lines: &[String],
        _cursor_line: usize,
        _cursor_col: usize,
        options: &SuggestionOptions,
    ) -> SuggestionRequest {
        let aborts = Arc::clone(&self.aborts);
        options.signal.on_abort(move || {
            aborts.fetch_add(1, Ordering::SeqCst);
        });
        SuggestionRequest::Pending(Box::new(SlowPending {
            clock: Rc::clone(&self.clock),
            due: self.clock.get() + 500.0,
        }))
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> AppliedCompletion {
        apply_completion(lines, cursor_line, cursor_col, item, prefix)
    }
}

#[test]
fn aborts_active_at_autocomplete_when_typing_continues() {
    let rig = Rig::new(80.0, 24.0);
    let mut editor = rig.editor();
    let aborts = Arc::new(AtomicUsize::new(0));
    editor.set_autocomplete_provider(Rc::new(SlowProvider {
        clock: Rc::clone(&rig.clock),
        aborts: Arc::clone(&aborts),
    }));

    for key in ["@", "m", "a", "i"] {
        editor.handle_input(key);
    }
    rig.advance(20.0);
    editor.poll();
    rig.advance(230.0);
    editor.poll();
    assert_eq!(aborts.load(Ordering::SeqCst), 0);
    editor.handle_input("n");
    rig.advance(50.0);
    editor.poll();
    assert_eq!(aborts.load(Ordering::SeqCst), 1);
    assert!(!editor.is_showing_autocomplete());

    rig.advance(500.0);
    editor.poll();
    assert!(editor.is_showing_autocomplete());
    assert_eq!(aborts.load(Ordering::SeqCst), 1);
}
