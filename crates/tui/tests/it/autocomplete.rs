use std::fs;
use std::path::Path;
use std::process::Command;

use pixy_tui::autocomplete::{
    AbortController, AutocompleteItem, AutocompleteProvider, AutocompleteSuggestions,
    CombinedAutocompleteProvider, SuggestionOptions,
};
use tempfile::TempDir;

fn resolve_fd_path() -> Option<String> {
    let command = if cfg!(windows) { "where" } else { "which" };
    let output = Command::new(command).arg("fd").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find(|line| !line.is_empty())
        .map(|line| line.trim().to_string())
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn setup_folder(base_dir: &Path, dirs: &[&str], files: &[(&str, &str)]) {
    for dir in dirs {
        fs::create_dir_all(base_dir.join(dir)).unwrap();
    }
    for (file_path, contents) in files {
        let full_path = base_dir.join(file_path);
        fs::create_dir_all(full_path.parent().unwrap()).unwrap();
        fs::write(full_path, contents).unwrap();
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn provider(base_dir: &Path, fd_path: Option<&str>) -> CombinedAutocompleteProvider {
    CombinedAutocompleteProvider::new(Vec::new(), &text(base_dir), fd_path, "/nonexistent-home")
}

fn get_suggestions(
    provider: &CombinedAutocompleteProvider,
    lines: &[String],
    cursor_col: usize,
    force: bool,
) -> Option<AutocompleteSuggestions> {
    provider.get_suggestions(
        lines,
        0,
        cursor_col,
        &SuggestionOptions {
            signal: AbortController::new().signal(),
            force,
        },
    )
}

fn suggest(
    provider: &CombinedAutocompleteProvider,
    line: &str,
    cursor_col: usize,
    force: bool,
) -> Option<AutocompleteSuggestions> {
    get_suggestions(provider, &[line.to_string()], cursor_col, force)
}

fn values(result: &Option<AutocompleteSuggestions>) -> Vec<String> {
    result
        .as_ref()
        .map(|result| result.items.iter().map(|item| item.value.clone()).collect())
        .unwrap_or_default()
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn find_item<'a>(result: &'a AutocompleteSuggestions, value: &str) -> &'a AutocompleteItem {
    result
        .items
        .iter()
        .find(|item| item.value == value)
        .unwrap_or_else(|| panic!("missing item {value}"))
}

struct Sandbox {
    _root: TempDir,
    base_dir: std::path::PathBuf,
    outside_dir: std::path::PathBuf,
}

fn sandbox() -> Sandbox {
    let root = tempfile::Builder::new()
        .prefix("pi-autocomplete-root-")
        .tempdir()
        .unwrap();
    let base_dir = root.path().join("cwd");
    let outside_dir = root.path().join("outside");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    Sandbox {
        _root: root,
        base_dir,
        outside_dir,
    }
}

fn plain_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("pi-autocomplete-")
        .tempdir()
        .unwrap()
}

#[test]
fn extracts_slash_from_hey_slash_when_forced() {
    let provider = provider(Path::new("/tmp"), None);
    let result = suggest(&provider, "hey /", 5, true);
    assert!(
        result.is_some(),
        "Should return suggestions for root directory"
    );
    assert_eq!(result.unwrap().prefix, "/");
}

#[test]
fn extracts_slash_a_from_slash_a_when_forced() {
    let provider = provider(Path::new("/tmp"), None);
    if let Some(result) = suggest(&provider, "/A", 2, true) {
        assert_eq!(result.prefix, "/A");
    }
}

#[test]
fn does_not_trigger_for_slash_commands() {
    let provider = provider(Path::new("/tmp"), None);
    assert_eq!(suggest(&provider, "/model", 6, true), None);
}

#[test]
fn triggers_for_absolute_paths_after_slash_command_argument() {
    let provider = provider(Path::new("/tmp"), None);
    let result = suggest(&provider, "/command /", 10, true);
    assert!(
        result.is_some(),
        "Should trigger for absolute paths in command arguments"
    );
    assert_eq!(result.unwrap().prefix, "/");
}

fn walking_provider(base_dir: &Path) -> CombinedAutocompleteProvider {
    provider(base_dir, Some("fd"))
}

fn at_values(provider: &CombinedAutocompleteProvider, line: &str) -> Vec<String> {
    sorted(values(&suggest(provider, line, units(line), false)))
}

#[test]
fn walks_with_the_library_and_matches_leading_hyphen_queries_literally() {
    let dir = plain_dir();
    setup_folder(
        dir.path(),
        &[],
        &[
            ("src/-config.ts", "x"),
            ("flag-u.ts", "x"),
            ("flag--no-ignore.ts", "x"),
            ("user-test.ts", "x"),
        ],
    );
    let provider = walking_provider(dir.path());
    for (line, expected) in [
        ("@-test", "@user-test.ts"),
        ("@src/-config", "@src/-config.ts"),
        ("@-u", "@flag-u.ts"),
        ("@--no-ignore", "@flag--no-ignore.ts"),
    ] {
        assert_eq!(at_values(&provider, line), [expected.to_string()], "{line}");
    }
}

#[test]
fn lists_hidden_entries_and_directory_slashes_but_never_git_internals() {
    let dir = plain_dir();
    setup_folder(
        dir.path(),
        &[".git", "pkg/.git"],
        &[
            (".env", "x"),
            (".git/config", "x"),
            ("pkg/inner.txt", "x"),
            ("pkg/.git/HEAD", "x"),
            ("pkg/.hidden/deep.txt", "x"),
        ],
    );
    let provider = walking_provider(dir.path());
    assert_eq!(
        at_values(&provider, "@"),
        sorted(strings(&[
            "@.env",
            "@pkg/",
            "@pkg/.hidden/",
            "@pkg/.hidden/deep.txt",
            "@pkg/inner.txt",
        ]))
    );
}

#[test]
fn honors_gitignore_inside_a_git_repository_and_ignores_it_outside() {
    let repo = plain_dir();
    setup_folder(
        repo.path(),
        &[".git"],
        &[
            (".gitignore", "skipped.txt\nbuild/\n"),
            ("skipped.txt", "x"),
            ("build/out.txt", "x"),
            ("kept.txt", "x"),
            (".fdignore", "fdskipped.txt\n"),
            ("fdskipped.txt", "x"),
        ],
    );
    assert_eq!(
        at_values(&walking_provider(repo.path()), "@txt"),
        strings(&["@kept.txt"])
    );

    let plain = plain_dir();
    setup_folder(
        plain.path(),
        &[],
        &[(".gitignore", "skipped.txt\n"), ("skipped.txt", "x")],
    );
    assert_eq!(
        at_values(&walking_provider(plain.path()), "@skipped"),
        strings(&["@skipped.txt"])
    );
}

#[test]
fn reads_the_global_fd_ignore_file_given_by_the_host() {
    let dir = plain_dir();
    setup_folder(dir.path(), &[], &[("a.log", "x"), ("b.txt", "x")]);
    let config = plain_dir();
    setup_folder(config.path(), &[], &[("fd/ignore", "*.log\n")]);
    let ignore_path = text(&config.path().join("fd").join("ignore"));
    let provider = walking_provider(dir.path()).with_fd_global_ignore(Some(&ignore_path));
    assert_eq!(at_values(&provider, "@"), strings(&["@b.txt"]));
}

#[test]
fn applies_smart_case_to_queries() {
    let dir = plain_dir();
    setup_folder(dir.path(), &[], &[("README.md", "x"), ("readme.txt", "x")]);
    let provider = walking_provider(dir.path());
    assert_eq!(
        at_values(&provider, "@readme"),
        sorted(strings(&["@README.md", "@readme.txt"]))
    );
    assert_eq!(at_values(&provider, "@READ"), strings(&["@README.md"]));
}

#[test]
fn limits_walk_results_to_one_hundred_entries() {
    let dir = plain_dir();
    for index in 0..150 {
        fs::write(dir.path().join(format!("file-{index:03}.txt")), "x").unwrap();
    }
    let provider = walking_provider(dir.path());
    let found = at_values(&provider, "@file");
    assert!(!found.is_empty() && found.len() <= 100, "{}", found.len());
}

#[cfg(unix)]
#[test]
fn follows_symlinked_directories() {
    let dir = plain_dir();
    let target = plain_dir();
    setup_folder(target.path(), &[], &[("inside.txt", "x")]);
    std::os::unix::fs::symlink(target.path(), dir.path().join("linked")).unwrap();
    let provider = walking_provider(dir.path());
    assert_eq!(
        at_values(&provider, "@"),
        sorted(strings(&["@linked/", "@linked/inside.txt"]))
    );
}

#[test]
fn scopes_the_shallow_pass_to_direct_children_and_the_recursive_pass_to_all_levels() {
    let dir = plain_dir();
    setup_folder(
        dir.path(),
        &[],
        &[
            ("src.txt", "x"),
            ("src/deep/src-file.ts", "x"),
            ("src/a.ts", "x"),
        ],
    );
    let provider = walking_provider(dir.path());
    assert_eq!(
        at_values(&provider, "@src"),
        sorted(strings(&["@src.txt", "@src/", "@src/deep/src-file.ts",]))
    );
}

#[test]
fn without_a_fd_path_there_are_no_file_suggestions_and_aborted_signals_skip_the_walk() {
    let dir = plain_dir();
    setup_folder(dir.path(), &[], &[("a.txt", "x")]);
    assert_eq!(suggest(&provider(dir.path(), None), "@a", 2, false), None);
    let provider = walking_provider(dir.path());
    let controller = AbortController::new();
    controller.abort();
    let result = provider.get_suggestions(
        &["@a".to_string()],
        0,
        2,
        &SuggestionOptions {
            signal: controller.signal(),
            force: false,
        },
    );
    assert_eq!(result, None);
}

#[test]
fn completes_chinese_path_prefixes_after_whitespace_or_cjk_punctuation_on_tab() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(
        base_dir,
        &[],
        &[("说明.md", "file"), ("文档/说明.md", "nested file")],
    );
    let provider = provider(base_dir, None);
    let absolute_prefix = format!("{}/文档/说", text(base_dir));
    let absolute_value = format!("{}/文档/说明.md", text(base_dir));
    let mut completions: Vec<(String, String)> = vec![
        ("说".into(), "说明.md".into()),
        ("文".into(), "文档/".into()),
        ("文档/说".into(), "文档/说明.md".into()),
        ("./文档/说".into(), "./文档/说明.md".into()),
    ];
    if !cfg!(windows) {
        completions.push((absolute_prefix, absolute_value));
    }
    for separator in " \t\u{3000}\u{a0}，：；。！？（「《".chars() {
        for (prefix, value) in &completions {
            let before = format!("查看𠮷{separator}");
            let line = format!("{before}{prefix} 后文");
            let cursor_col = units(&before) + units(prefix);
            let result = suggest(&provider, &line, cursor_col, true);
            assert!(result.is_some(), "{line}");
            let result = result.unwrap();
            assert_eq!(&result.prefix, prefix);
            assert_eq!(values(&Some(result.clone())), std::slice::from_ref(value));
            let applied = provider.apply_completion(
                std::slice::from_ref(&line),
                0,
                cursor_col,
                &result.items[0],
                &result.prefix,
            );
            assert_eq!(applied.lines[0], format!("{before}{value} 后文"));
            assert_eq!(applied.cursor_col, units(&before) + units(value));
        }
    }
}

#[test]
fn treats_unquoted_separators_as_boundaries_even_when_a_matching_literal_path_exists() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("归档/说明.md", "other")]);
    let provider = provider(base_dir, None);
    for separator in [" ", "\u{3000}", "，", "。"] {
        let directory = format!("资料{separator}归档");
        setup_folder(
            base_dir,
            &[],
            &[(&format!("{directory}/说明.md"), "archive")],
        );
        for marker in ["", "@"] {
            let line = format!("{marker}{directory}/说");
            let result = suggest(&provider, &line, units(&line), true);
            assert!(result.is_some(), "{line}");
            assert_eq!(result.as_ref().unwrap().prefix, "归档/说");
            assert_eq!(values(&result), strings(&["归档/说明.md"]));
        }
        let quoted = format!("查看，\"{directory}/说\"后文");
        let cursor_col = units(&quoted[..quoted.find("\"后文").unwrap()]);
        let result = suggest(&provider, &quoted, cursor_col, true);
        assert!(result.is_some());
        assert_eq!(result.as_ref().unwrap().prefix, format!("\"{directory}/说"));
        assert_eq!(values(&result), [format!("\"{directory}/说明.md\"")]);
        let applied = provider.apply_completion(
            std::slice::from_ref(&quoted),
            0,
            cursor_col,
            &result.as_ref().unwrap().items[0],
            &result.as_ref().unwrap().prefix,
        );
        assert_eq!(
            applied.lines[0],
            format!("查看，\"{directory}/说明.md\"后文")
        );
        let missing = format!("查看，\"不存在{separator}归档/说");
        assert_eq!(suggest(&provider, &missing, units(&missing), true), None);
    }
}

#[test]
fn handles_an_empty_prefix_after_whitespace_or_cjk_punctuation_consistently() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("说明.md", "text")]);
    let provider = provider(base_dir, None);
    for separator in [" ", "\t", "\u{3000}", "，", "。"] {
        for force in [false, true] {
            let line = format!("查看{separator}");
            let result = suggest(&provider, &line, units(&line), force);
            assert!(result.is_some(), "{line}");
            assert_eq!(result.as_ref().unwrap().prefix, "");
            assert_eq!(values(&result), strings(&["说明.md"]));
        }
    }
    assert_eq!(suggest(&provider, "", 0, false), None);
}

#[test]
fn completes_paths_after_opening_wrappers_like_brackets_and_backticks() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("src/main.ts", "x")]);
    let provider = provider(base_dir, None);
    for wrapper in ["(", "[", "{", "<", "`", "((", "(`"] {
        for prefix in ["src/ma", "./src/ma"] {
            let before = format!("see {wrapper}");
            let line = format!("{before}{prefix}");
            let result = suggest(&provider, &line, units(&line), true);
            assert!(result.is_some(), "{line}");
            assert_eq!(result.as_ref().unwrap().prefix, prefix);
            let value = prefix.replace("src/ma", "src/main.ts");
            assert_eq!(values(&result), std::slice::from_ref(&value));
            let applied = provider.apply_completion(
                std::slice::from_ref(&line),
                0,
                units(&line),
                &result.as_ref().unwrap().items[0],
                &result.as_ref().unwrap().prefix,
            );
            assert_eq!(applied.lines[0], format!("{before}{value}"));
        }
    }
}

#[test]
fn completes_quoted_paths_after_opening_wrappers() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("my dir/main.ts", "x")]);
    let provider = provider(base_dir, None);
    let line = "see (\"my dir/ma";
    let result = suggest(&provider, line, units(line), true);
    assert!(result.is_some());
    assert_eq!(result.as_ref().unwrap().prefix, "\"my dir/ma");
    assert_eq!(values(&result), strings(&["\"my dir/main.ts\""]));
}

#[test]
fn keeps_wrappers_that_are_closed_inside_the_path() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(
        base_dir,
        &[],
        &[("[slug]/page.tsx", "x"), ("(group)/layout.tsx", "x")],
    );
    let provider = provider(base_dir, None);
    for (prefix, value) in [
        ("[slug]/pa", "[slug]/page.tsx"),
        ("(group)/la", "(group)/layout.tsx"),
        ("./[slug]/pa", "./[slug]/page.tsx"),
    ] {
        let line = format!("see {prefix}");
        let result = suggest(&provider, &line, units(&line), true);
        assert!(result.is_some(), "{line}");
        assert_eq!(result.as_ref().unwrap().prefix, prefix);
        assert_eq!(values(&result), [value.to_string()]);
    }
}

#[test]
fn preserves_cjk_characters_in_unprefixed_tab_completions() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("文档/说明.md", "text")]);
    let provider = provider(base_dir, None);
    let line = "文档/说";
    let result = suggest(&provider, line, units(line), true);
    assert!(result.is_some());
    assert_eq!(result.as_ref().unwrap().prefix, line);
    assert_eq!(values(&result), strings(&["文档/说明.md"]));
}

#[test]
fn preserves_dot_slash_prefix_when_completing_paths() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(
        base_dir,
        &[],
        &[("update.sh", "#!/bin/bash"), ("utils.ts", "export {};")],
    );
    let provider = provider(base_dir, None);
    let line = "./up";
    let result = suggest(&provider, line, units(line), true);
    assert!(result.is_some(), "Should return suggestions for ./ path");
    assert!(values(&result).contains(&"./update.sh".to_string()));
}

#[test]
fn preserves_dot_slash_prefix_for_directory_completions() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &["src"], &[("src/index.ts", "export {};")]);
    let provider = provider(base_dir, None);
    let line = "./sr";
    let result = suggest(&provider, line, units(line), true);
    assert!(
        result.is_some(),
        "Should return suggestions for ./ directory path"
    );
    assert!(values(&result).contains(&"./src/".to_string()));
}

#[test]
fn quotes_paths_containing_whitespace_or_cjk_punctuation_for_direct_completion() {
    let dir = plain_dir();
    let base_dir = dir.path();
    let provider = provider(base_dir, None);
    for separator in [" ", "\u{3000}", "，", "。"] {
        let directory = format!("my{separator}folder");
        setup_folder(
            base_dir,
            &[],
            &[(&format!("{directory}/test.txt"), "content")],
        );
        let result = suggest(&provider, "my", 2, true).unwrap();
        let item = find_item(&result, &format!("\"{directory}/\"")).clone();
        let applied = provider.apply_completion(&["my".to_string()], 0, 2, &item, &result.prefix);
        let continued = get_suggestions(&provider, &applied.lines, applied.cursor_col, true);
        assert_eq!(
            continued.as_ref().map(|result| result.prefix.clone()),
            Some(format!("\"{directory}/"))
        );
        assert_eq!(values(&continued), [format!("\"{directory}/test.txt\"")]);
    }
}

#[test]
fn keeps_quoted_directories_before_files() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &["z folder", "z，folder"], &[("a.txt", "text")]);
    let provider = provider(base_dir, None);
    let result = suggest(&provider, "", 0, true).unwrap();
    assert_eq!(
        result
            .items
            .iter()
            .map(|item| item.label.ends_with('/'))
            .collect::<Vec<_>>(),
        [true, true, false]
    );
}

#[test]
fn continues_completion_inside_quoted_paths() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(
        base_dir,
        &[],
        &[
            ("my folder/test.txt", "content"),
            ("my folder/other.txt", "content"),
        ],
    );
    let provider = provider(base_dir, None);
    let line = "\"my folder/\"";
    let result = suggest(&provider, line, units(line) - 1, true);
    assert!(
        result.is_some(),
        "Should return suggestions for quoted folder path"
    );
    let found = values(&result);
    assert!(found.contains(&"\"my folder/test.txt\"".to_string()));
    assert!(found.contains(&"\"my folder/other.txt\"".to_string()));
}

#[test]
fn applies_quoted_completion_without_duplicating_closing_quote() {
    let dir = plain_dir();
    let base_dir = dir.path();
    setup_folder(base_dir, &[], &[("my folder/test.txt", "content")]);
    let provider = provider(base_dir, None);
    let line = "\"my folder/te\"";
    let cursor_col = units(line) - 1;
    let result = suggest(&provider, line, cursor_col, true);
    assert!(
        result.is_some(),
        "Should return suggestions for quoted path"
    );
    let result = result.unwrap();
    let item = find_item(&result, "\"my folder/test.txt\"");
    let applied =
        provider.apply_completion(&[line.to_string()], 0, cursor_col, item, &result.prefix);
    assert_eq!(applied.lines[0], "\"my folder/test.txt\"");
}

#[test]
fn expands_the_session_home_directory_for_tilde_prefixes() {
    let home = plain_dir();
    setup_folder(
        home.path(),
        &["docs"],
        &[("docs/readme.md", "x"), ("notes.txt", "x")],
    );
    let base = plain_dir();
    let provider =
        CombinedAutocompleteProvider::new(Vec::new(), &text(base.path()), None, &text(home.path()));
    let result = suggest(&provider, "~/", 2, false);
    assert_eq!(values(&result), strings(&["~/docs/", "~/notes.txt"]));
    let nested = suggest(&provider, "~/docs/re", 9, false);
    assert_eq!(values(&nested), strings(&["~/docs/readme.md"]));
}

#[test]
fn shows_extension_hint_for_lowercase_prefix_matching_uppercase_names() {
    let dir = plain_dir();
    setup_folder(dir.path(), &[], &[("README.md", "x"), ("readme.txt", "x")]);
    let provider = provider(dir.path(), None);
    let result = suggest(&provider, "./re", 4, true);
    assert_eq!(
        sorted(values(&result)),
        sorted(strings(&["./README.md", "./readme.txt"]))
    );
}

#[test]
fn does_not_suggest_files_for_unforced_plain_words() {
    let dir = plain_dir();
    setup_folder(dir.path(), &[], &[("readme.md", "x")]);
    let provider = provider(dir.path(), None);
    assert_eq!(suggest(&provider, "read", 4, false), None);
}

#[test]
fn should_trigger_file_completion_is_false_only_for_bare_slash_commands() {
    let dir = plain_dir();
    let provider = provider(dir.path(), None);
    let check =
        |line: &str| provider.should_trigger_file_completion(&[line.to_string()], 0, units(line));
    assert_eq!(check("/model"), Some(false));
    assert_eq!(check("  /model"), Some(false));
    assert_eq!(check("/model arg"), Some(true));
    assert_eq!(check("hello"), Some(true));
}

fn fd_provider(sandbox: &Sandbox, fd: &str) -> CombinedAutocompleteProvider {
    provider(&sandbox.base_dir, Some(fd))
}

fn at_suggest(
    provider: &CombinedAutocompleteProvider,
    line: &str,
) -> Option<AutocompleteSuggestions> {
    suggest(provider, line, units(line), false)
}

#[test]
fn fd_returns_all_files_and_folders_for_empty_at_query() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &["src"], &[("README.md", "readme")]);
    let provider = fd_provider(&sandbox, &fd);
    let result = at_suggest(&provider, "@");
    assert_eq!(
        sorted(values(&result)),
        sorted(strings(&["@README.md", "@src/"]))
    );
}

#[test]
fn fd_recognizes_at_after_cjk_punctuation_without_consuming_the_preceding_text() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("README.md", "readme")]);
    let provider = fd_provider(&sandbox, &fd);
    let mut befores: Vec<String> = vec!["查看，".into(), "\u{3000}".into()];
    befores.extend(
        "，．：；！？（）［］｛｝“”‘’…—。、「」『』《》【】"
            .chars()
            .map(String::from),
    );
    for before in befores {
        for force in [false, true] {
            let line = format!("{before}@REA");
            let result = suggest(&provider, &line, units(&line), force);
            assert!(result.is_some(), "{line}");
            let result = result.unwrap();
            assert_eq!(result.prefix, "@REA");
            assert_eq!(values(&Some(result.clone())), strings(&["@README.md"]));
            let applied = provider.apply_completion(
                std::slice::from_ref(&line),
                0,
                units(&line),
                &result.items[0],
                &result.prefix,
            );
            assert_eq!(applied.lines[0], format!("{before}@README.md "));
            assert_eq!(applied.cursor_col, units(&applied.lines[0]));
        }
    }
}

#[test]
fn fd_recognizes_at_after_opening_wrappers_like_parens_and_backticks() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("README.md", "readme")]);
    let provider = fd_provider(&sandbox, &fd);
    for before in ["(", "see (", "[", "`", "<", "{"] {
        let line = format!("{before}@REA");
        let result = at_suggest(&provider, &line);
        assert!(result.is_some(), "{line}");
        let result = result.unwrap();
        assert_eq!(result.prefix, "@REA");
        let applied = provider.apply_completion(
            std::slice::from_ref(&line),
            0,
            units(&line),
            &result.items[0],
            &result.prefix,
        );
        assert_eq!(applied.lines[0], format!("{before}@README.md "));
    }
    assert_eq!(at_suggest(&provider, "foo(@REA"), None);
}

#[test]
fn fd_preserves_cjk_characters_and_embedded_at_in_attachment_paths() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[("文档/说明.md", "text"), ("文档@备份/说明.md", "backup")],
    );
    let provider = fd_provider(&sandbox, &fd);
    for before in ["", "查看，"] {
        for directory in ["文档", "文档@备份"] {
            let prefix = format!("@{directory}/说");
            let line = format!("{before}{prefix}");
            let result = at_suggest(&provider, &line);
            assert!(result.is_some(), "{line}");
            assert_eq!(result.as_ref().unwrap().prefix, prefix);
            assert_eq!(values(&result), [format!("@{directory}/说明.md")]);
        }
    }
}

#[test]
fn fd_completes_quoted_cjk_attachments_after_prose_without_losing_path_segments_or_quotes() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    let provider = fd_provider(&sandbox, &fd);
    for separator in [" ", "\u{3000}", "，", "。"] {
        let directory = format!("我的{separator}文档");
        setup_folder(
            &sandbox.base_dir,
            &[],
            &[
                (&format!("{directory}/说明.md"), "text"),
                ("文档/说明.md", "not the quoted path"),
            ],
        );
        let line = format!("查看：@\"{directory}/说\"后文");
        let cursor_col = units(&line[..line.find("\"后文").unwrap()]);
        let result = suggest(&provider, &line, cursor_col, false);
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.prefix, format!("@\"{directory}/说"));
        assert_eq!(
            values(&Some(result.clone())),
            [format!("@\"{directory}/说明.md\"")]
        );
        let applied = provider.apply_completion(
            std::slice::from_ref(&line),
            0,
            cursor_col,
            &result.items[0],
            &result.prefix,
        );
        assert_eq!(
            applied.lines[0],
            format!("查看：@\"{directory}/说明.md\" 后文")
        );
        assert_eq!(
            applied.cursor_col,
            units(&format!("查看：@\"{directory}/说明.md\" "))
        );
    }
}

#[test]
fn fd_does_not_interpret_email_addresses_or_at_after_letters_as_attachment_prefixes() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[("README.md", "readme"), ("example.com", "text")],
    );
    let provider = fd_provider(&sandbox, &fd);
    for before in [
        "user",
        "查看",
        "あ",
        "カ",
        "한",
        "ㄅ",
        "𠮷",
        "か\u{3099}",
        "禰\u{e0100}",
        "々",
        "Ａ",
    ] {
        for name in ["REA", "example.com"] {
            let line = format!("{before}@{name}");
            assert_eq!(at_suggest(&provider, &line), None, "{line}");
        }
    }
}

#[test]
fn fd_matches_file_with_extension_in_query() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("file.txt", "content")]);
    let provider = fd_provider(&sandbox, &fd);
    assert!(values(&at_suggest(&provider, "@file.txt")).contains(&"@file.txt".to_string()));
}

#[test]
fn fd_matches_regex_metacharacters_in_queries_literally() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[
            ("pages/[id].tsx", "x"),
            ("pages/index.tsx", "x"),
            ("pages/(group).ts", "x"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    for (line, expected) in [
        ("@pages/[", "@pages/[id].tsx"),
        ("@pages/(", "@pages/(group).ts"),
        ("@[id", "@pages/[id].tsx"),
    ] {
        assert_eq!(
            values(&at_suggest(&provider, line)),
            [expected.to_string()],
            "{line}"
        );
    }
}

#[test]
fn fd_matches_leading_hyphen_queries_literally_without_treating_them_as_fd_flags() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[".git"],
        &[
            (".gitignore", "ignored-u.txt\nignored--no-ignore.txt\n"),
            ("ignored-u.txt", "ignored"),
            ("ignored--no-ignore.txt", "ignored"),
            ("user-test.ts", "x"),
            ("src/-config.ts", "x"),
            ("-top.ts", "x"),
            ("flag-u.ts", "x"),
            ("flag--no-ignore.ts", "x"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    for (line, expected) in [
        ("@-test", "@user-test.ts"),
        ("@src/-config", "@src/-config.ts"),
        ("@-top", "@-top.ts"),
        ("@-u", "@flag-u.ts"),
        ("@--no-ignore", "@flag--no-ignore.ts"),
    ] {
        assert_eq!(
            values(&at_suggest(&provider, line)),
            [expected.to_string()],
            "{line}"
        );
    }
}

#[test]
fn fd_filters_are_case_insensitive() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &["src"], &[("README.md", "readme")]);
    let provider = fd_provider(&sandbox, &fd);
    assert_eq!(
        sorted(values(&at_suggest(&provider, "@re"))),
        strings(&["@README.md"])
    );
}

#[test]
fn fd_ranks_directories_before_files() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &["src"], &[("src.txt", "text")]);
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@src"));
    assert_eq!(found.first().map(String::as_str), Some("@src/"));
    assert!(found.contains(&"@src.txt".to_string()));
}

#[test]
fn fd_returns_nested_file_paths() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("src/index.ts", "export {};\n")]);
    let provider = fd_provider(&sandbox, &fd);
    assert!(values(&at_suggest(&provider, "@index")).contains(&"@src/index.ts".to_string()));
}

#[test]
fn fd_matches_deeply_nested_paths() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[
            ("packages/tui/src/autocomplete.ts", "export {};"),
            ("packages/ai/src/autocomplete.ts", "export {};"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@tui/src/auto"));
    assert!(found.contains(&"@packages/tui/src/autocomplete.ts".to_string()));
    assert!(!found.contains(&"@packages/ai/src/autocomplete.ts".to_string()));
}

#[test]
fn fd_matches_directory_in_middle_of_path_with_full_path() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[
            ("src/components/Button.tsx", "export {};"),
            ("src/utils/helpers.ts", "export {};"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@components/"));
    assert!(found.contains(&"@src/components/Button.tsx".to_string()));
    assert!(!found.contains(&"@src/utils/helpers.ts".to_string()));
}

#[test]
fn fd_scopes_fuzzy_search_to_relative_directories_and_searches_recursively() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.outside_dir,
        &[],
        &[
            ("nested/alpha.ts", "export {};"),
            ("nested/deeper/also-alpha.ts", "export {};"),
            ("nested/deeper/zzz.ts", "export {};"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@../outside/a"));
    assert!(found.contains(&"@../outside/nested/alpha.ts".to_string()));
    assert!(found.contains(&"@../outside/nested/deeper/also-alpha.ts".to_string()));
    assert!(!found.contains(&"@../outside/nested/deeper/zzz.ts".to_string()));
}

#[test]
fn fd_ranks_shallower_same_score_at_matches_before_deeper_matches() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[
            "scope/aaa/venv/lib/python3.12/site-packages/pkg/core/profile",
            "scope/projects",
        ],
        &[],
    );
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@scope/pro"));
    assert_eq!(found[0], "@scope/projects/");
    assert!(
        found.contains(
            &"@scope/aaa/venv/lib/python3.12/site-packages/pkg/core/profile/".to_string()
        )
    );
}

#[test]
fn fd_includes_scoped_direct_children_when_recursive_at_matches_are_flooded() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    let flooded: Vec<String> = (1..=250)
        .map(|index| {
            format!("scope/a{index:03}/venv/lib/python3.12/site-packages/pkg/core/profile")
        })
        .collect();
    let mut dirs: Vec<&str> = vec!["scope/projects"];
    dirs.extend(flooded.iter().map(String::as_str));
    setup_folder(&sandbox.base_dir, &dirs, &[]);
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@scope/pro"));
    assert_eq!(found[0], "@scope/projects/");
    assert!(
        found.iter().any(|value| value.contains("/profile/")),
        "Should keep deep fuzzy matches after direct children"
    );
}

#[test]
fn fd_quotes_paths_containing_whitespace_or_cjk_punctuation_for_at_suggestions() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    let provider = fd_provider(&sandbox, &fd);
    for separator in [" ", "\u{3000}", "，", "。"] {
        let directory = format!("my{separator}folder");
        setup_folder(
            &sandbox.base_dir,
            &[],
            &[(&format!("{directory}/test.txt"), "content")],
        );
        let result = at_suggest(&provider, "@my").unwrap();
        let item = find_item(&result, &format!("@\"{directory}/\"")).clone();
        let applied = provider.apply_completion(&["@my".to_string()], 0, 3, &item, &result.prefix);
        let continued = get_suggestions(&provider, &applied.lines, applied.cursor_col, false);
        assert_eq!(
            continued.as_ref().map(|result| result.prefix.clone()),
            Some(format!("@\"{directory}/"))
        );
        assert!(values(&continued).contains(&format!("@\"{directory}/test.txt\"")));
    }
}

#[test]
fn fd_includes_hidden_paths_but_excludes_git() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[".pi", ".github", ".git"],
        &[
            (".pi/config.json", "{}"),
            (".github/workflows/ci.yml", "name: ci"),
            (".git/config", "[core]"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@"));
    assert!(found.contains(&"@.pi/".to_string()));
    assert!(found.contains(&"@.github/".to_string()));
    assert!(
        !found
            .iter()
            .any(|value| value == "@.git" || value.starts_with("@.git/"))
    );
}

#[cfg(unix)]
#[test]
fn fd_follows_symlinked_directories_for_fuzzy_at_search() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("dir/some_file.txt", "real")]);
    setup_folder(&sandbox.outside_dir, &[], &[("some_file.txt", "symlinked")]);
    std::os::unix::fs::symlink("../outside", sandbox.base_dir.join("symlinked_dir")).unwrap();
    let provider = fd_provider(&sandbox, &fd);
    let found = values(&at_suggest(&provider, "@some"));
    assert!(found.contains(&"@dir/some_file.txt".to_string()));
    assert!(found.contains(&"@symlinked_dir/some_file.txt".to_string()));
}

#[cfg(unix)]
#[test]
fn fd_returns_symlinked_directories_when_matching_their_name() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.outside_dir,
        &[],
        &[("nested/file.txt", "symlinked")],
    );
    std::os::unix::fs::symlink("../outside", sandbox.base_dir.join("symlinked_dir")).unwrap();
    let provider = fd_provider(&sandbox, &fd);
    assert!(values(&at_suggest(&provider, "@symlinked")).contains(&"@symlinked_dir/".to_string()));
}

#[cfg(unix)]
#[test]
fn fd_returns_symlinked_files_without_requiring_type_l() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("original.txt", "content")]);
    std::os::unix::fs::symlink("original.txt", sandbox.base_dir.join("link.txt")).unwrap();
    let provider = fd_provider(&sandbox, &fd);
    assert!(values(&at_suggest(&provider, "@link")).contains(&"@link.txt".to_string()));
}

#[test]
fn fd_returns_the_same_at_suggestions_when_the_cwd_path_contains_the_query() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    let normal_base_dir = sandbox.base_dir.parent().unwrap().join("cwd-normal");
    let query_in_path_base_dir = sandbox.base_dir.parent().unwrap().join("cwd-plan-repro");
    fs::create_dir_all(&normal_base_dir).unwrap();
    fs::create_dir_all(&query_in_path_base_dir).unwrap();
    for dir in [&normal_base_dir, &query_in_path_base_dir] {
        setup_folder(
            dir,
            &["packages/coding-agent/examples/extensions/plan-mode"],
            &[
                (
                    "packages/coding-agent/examples/extensions/plan-mode/README.md",
                    "readme",
                ),
                ("packages/tui/docs/plan.md", "plan"),
            ],
        );
    }
    let normalize = |dir: &Path| {
        let provider = provider(dir, Some(&fd));
        let mut entries: Vec<String> = at_suggest(&provider, "@plan")
            .map(|result| {
                result
                    .items
                    .iter()
                    .map(|item| {
                        format!(
                            "{} :: {}",
                            item.label,
                            item.description.clone().unwrap_or_default()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        entries.sort();
        entries
    };
    let normal = normalize(&normal_base_dir);
    assert_eq!(normalize(&query_in_path_base_dir), normal);
    assert!(normal.contains(
        &"plan-mode/ :: packages/coding-agent/examples/extensions/plan-mode".to_string()
    ));
    assert!(normal.contains(&"plan.md :: packages/tui/docs/plan.md".to_string()));
}

#[test]
fn fd_continues_autocomplete_inside_quoted_at_paths() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(
        &sandbox.base_dir,
        &[],
        &[
            ("my folder/test.txt", "content"),
            ("my folder/other.txt", "content"),
        ],
    );
    let provider = fd_provider(&sandbox, &fd);
    let line = "@\"my folder/\"";
    let result = suggest(&provider, line, units(line) - 1, false);
    assert!(
        result.is_some(),
        "Should return suggestions for quoted folder path"
    );
    let found = values(&result);
    assert!(found.contains(&"@\"my folder/test.txt\"".to_string()));
    assert!(found.contains(&"@\"my folder/other.txt\"".to_string()));
}

#[test]
fn fd_applies_quoted_at_completion_without_duplicating_closing_quote() {
    let Some(fd) = resolve_fd_path() else { return };
    let sandbox = sandbox();
    setup_folder(&sandbox.base_dir, &[], &[("my folder/test.txt", "content")]);
    let provider = fd_provider(&sandbox, &fd);
    let line = "@\"my folder/te\"";
    let cursor_col = units(line) - 1;
    let result = suggest(&provider, line, cursor_col, false);
    assert!(
        result.is_some(),
        "Should return suggestions for quoted @ path"
    );
    let result = result.unwrap();
    let item = find_item(&result, "@\"my folder/test.txt\"");
    let applied =
        provider.apply_completion(&[line.to_string()], 0, cursor_col, item, &result.prefix);
    assert_eq!(applied.lines[0], "@\"my folder/test.txt\" ");
}
