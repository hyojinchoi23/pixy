use std::{fs, path::Path};

use pixy_core::{
    config::AppConfig,
    core::{
        diagnostics::DiagnosticKind,
        prompt_templates::{
            LoadPromptTemplatesOptions, PromptTemplate, expand_prompt_template,
            load_prompt_templates, parse_command_args, substitute_args,
        },
        session_environment::SessionEnvironment,
        source_info::{SourceInfo, SourceOrigin, SourceScope},
    },
};
use tempfile::TempDir;

fn sub(template: &str, args: &[&str]) -> String {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    substitute_args(template, &args)
}

fn parse(input: &str) -> Vec<String> {
    parse_command_args(input)
}

fn environment(dir: &Path) -> SessionEnvironment {
    SessionEnvironment::new(dir, dir, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

fn template(name: &str, content: &str) -> PromptTemplate {
    let path = format!("/tmp/{name}.md");
    PromptTemplate {
        name: name.to_owned(),
        description: "test".to_owned(),
        argument_hint: None,
        content: content.to_owned(),
        source_info: SourceInfo {
            path: path.clone().into(),
            source: "local".to_owned(),
            scope: SourceScope::Temporary,
            origin: SourceOrigin::TopLevel,
            base_dir: None,
            changelog_path: None,
        },
        file_path: path.into(),
    }
}

fn load_dir(dir: &Path) -> pixy_core::core::prompt_templates::LoadPromptTemplatesResult {
    load_prompt_templates(
        &environment(dir),
        &LoadPromptTemplatesOptions {
            cwd: dir.to_owned(),
            agent_dir: dir.join("agent"),
            prompt_paths: vec![dir.join("prompts").to_string_lossy().into_owned()],
            include_defaults: false,
        },
    )
}

fn write_template(dir: &Path, name: &str, content: &str) {
    let prompts = dir.join("prompts");
    fs::create_dir_all(&prompts).unwrap();
    fs::write(prompts.join(format!("{name}.md")), content).unwrap();
}

#[test]
fn should_replace_arguments_with_all_args_joined() {
    assert_eq!(sub("Test: $ARGUMENTS", &["a", "b", "c"]), "Test: a b c");
}

#[test]
fn should_replace_with_all_args_joined() {
    assert_eq!(sub("Test: $@", &["a", "b", "c"]), "Test: a b c");
}

#[test]
fn should_not_recursively_substitute_patterns_in_argument_values() {
    assert_eq!(sub("$ARGUMENTS", &["$1", "$ARGUMENTS"]), "$1 $ARGUMENTS");
    assert_eq!(sub("$@", &["$100", "$1"]), "$100 $1");
    assert_eq!(sub("$ARGUMENTS", &["$100", "$1"]), "$100 $1");
}

#[test]
fn should_support_mixed_1_2_and_arguments() {
    assert_eq!(
        sub("$1: $ARGUMENTS", &["prefix", "a", "b"]),
        "prefix: prefix a b"
    );
}

#[test]
fn should_support_mixed_1_2_and() {
    assert_eq!(sub("$1: $@", &["prefix", "a", "b"]), "prefix: prefix a b");
}

#[test]
fn should_handle_empty_arguments_array_with_arguments() {
    assert_eq!(sub("Test: $ARGUMENTS", &[]), "Test: ");
}

#[test]
fn should_handle_empty_arguments_array_with() {
    assert_eq!(sub("Test: $@", &[]), "Test: ");
}

#[test]
fn should_handle_empty_arguments_array_with_1() {
    assert_eq!(sub("Test: $1", &[]), "Test: ");
}

#[test]
fn should_handle_multiple_occurrences_of_arguments() {
    assert_eq!(sub("$ARGUMENTS and $ARGUMENTS", &["a", "b"]), "a b and a b");
}

#[test]
fn should_handle_multiple_occurrences_of() {
    assert_eq!(sub("$@ and $@", &["a", "b"]), "a b and a b");
}

#[test]
fn should_handle_mixed_occurrences_of_and_arguments() {
    assert_eq!(sub("$@ and $ARGUMENTS", &["a", "b"]), "a b and a b");
}

#[test]
fn should_handle_special_characters_in_arguments() {
    assert_eq!(
        sub("$1 $2: $ARGUMENTS", &["arg100", "@user"]),
        "arg100 @user: arg100 @user"
    );
}

#[test]
fn should_handle_out_of_range_numbered_placeholders() {
    assert_eq!(sub("$1 $2 $3 $4 $5", &["a", "b"]), "a b   ");
}

#[test]
fn should_handle_unicode_characters() {
    assert_eq!(
        sub("$ARGUMENTS", &["日本語", "🎉", "café"]),
        "日本語 🎉 café"
    );
}

#[test]
fn should_preserve_newlines_and_tabs_in_argument_values() {
    assert_eq!(
        sub("$1 $2", &["line1\nline2", "tab\tthere"]),
        "line1\nline2 tab\tthere"
    );
}

#[test]
fn should_handle_consecutive_dollar_patterns() {
    assert_eq!(sub("$1$2", &["a", "b"]), "ab");
}

#[test]
fn should_handle_quoted_arguments_with_spaces() {
    assert_eq!(
        sub("$ARGUMENTS", &["first arg", "second arg"]),
        "first arg second arg"
    );
}

#[test]
fn should_handle_single_argument_with_arguments() {
    assert_eq!(sub("Test: $ARGUMENTS", &["only"]), "Test: only");
}

#[test]
fn should_handle_single_argument_with() {
    assert_eq!(sub("Test: $@", &["only"]), "Test: only");
}

#[test]
fn should_handle_0_zero_index() {
    assert_eq!(sub("$0", &["a", "b"]), "");
}

#[test]
fn should_handle_decimal_number_in_pattern_only_integer_part_matches() {
    assert_eq!(sub("$1.5", &["a"]), "a.5");
}

#[test]
fn should_handle_arguments_as_part_of_word() {
    assert_eq!(sub("pre$ARGUMENTS", &["a", "b"]), "prea b");
}

#[test]
fn should_handle_as_part_of_word() {
    assert_eq!(sub("pre$@", &["a", "b"]), "prea b");
}

#[test]
fn should_handle_empty_arguments_in_middle_of_list() {
    assert_eq!(sub("$ARGUMENTS", &["a", "", "c"]), "a  c");
}

#[test]
fn should_handle_trailing_and_leading_spaces_in_arguments() {
    assert_eq!(
        sub("$ARGUMENTS", &["  leading  ", "trailing  "]),
        "  leading   trailing  "
    );
}

#[test]
fn should_handle_argument_containing_pattern_partially() {
    assert_eq!(
        sub("Prefix $ARGUMENTS suffix", &["ARGUMENTS"]),
        "Prefix ARGUMENTS suffix"
    );
}

#[test]
fn should_handle_non_matching_patterns() {
    assert_eq!(sub("$A $$ $ $ARGS", &["a"]), "$A $$ $ $ARGS");
}

#[test]
fn should_handle_case_variations_case_sensitive() {
    assert_eq!(
        sub("$arguments $Arguments $ARGUMENTS", &["a", "b"]),
        "$arguments $Arguments a b"
    );
}

#[test]
fn should_handle_numbered_placeholders_with_single_digit() {
    assert_eq!(sub("$1 $2 $3", &["a", "b", "c"]), "a b c");
}

#[test]
fn should_handle_escaped_dollar_signs_literal_backslash_preserved() {
    assert_eq!(sub("Price: \\$100", &[]), "Price: \\");
}

#[test]
fn should_handle_command_with_no_placeholders() {
    assert_eq!(sub("Just plain text", &["a", "b"]), "Just plain text");
}

#[test]
fn should_handle_command_with_only_placeholders() {
    assert_eq!(sub("$1 $2 $@", &["a", "b", "c"]), "a b a b c");
}

#[test]
fn should_use_default_when_positional_arg_is_missing() {
    assert_eq!(
        sub("List exactly ${1:-7} next steps", &[]),
        "List exactly 7 next steps"
    );
}

#[test]
fn should_use_positional_arg_when_present() {
    assert_eq!(
        sub("List exactly ${1:-7} next steps", &["3"]),
        "List exactly 3 next steps"
    );
}

#[test]
fn should_use_default_when_positional_arg_is_empty() {
    assert_eq!(sub("Mode: ${1:-brief}", &[""]), "Mode: brief");
}

#[test]
fn should_support_multiple_positional_defaults() {
    assert_eq!(sub("${1:-7} ${2:-brief}", &[]), "7 brief");
    assert_eq!(sub("${1:-7} ${2:-brief}", &["3"]), "3 brief");
    assert_eq!(sub("${1:-7} ${2:-brief}", &["3", "verbose"]), "3 verbose");
}

#[test]
fn should_not_recursively_substitute_patterns_in_arg_values() {
    assert_eq!(sub("${1:-7}", &["$ARGUMENTS"]), "$ARGUMENTS");
    assert_eq!(sub("${1:-7}", &["$1"]), "$1");
}

#[test]
fn should_not_recursively_substitute_patterns_in_default_values() {
    assert_eq!(sub("${1:-$ARGUMENTS}", &["a", "b"]), "a");
    assert_eq!(sub("${3:-$ARGUMENTS}", &["a", "b"]), "$ARGUMENTS");
}

#[test]
fn should_support_defaults_with_spaces() {
    assert_eq!(sub("${1:-seven steps}", &[]), "seven steps");
}

#[test]
fn should_support_out_of_range_positional_defaults() {
    assert_eq!(sub("${3:-fallback}", &["a", "b"]), "fallback");
}

#[test]
fn should_mix_positional_defaults_with_existing_placeholders() {
    assert_eq!(sub("$1 ${2:-x} $ARGUMENTS", &["a"]), "a x a");
}

#[test]
fn should_slice_from_index_n() {
    assert_eq!(sub("${@:2}", &["a", "b", "c", "d"]), "b c d");
    assert_eq!(sub("${@:1}", &["a", "b", "c"]), "a b c");
    assert_eq!(sub("${@:3}", &["a", "b", "c", "d"]), "c d");
}

#[test]
fn should_slice_with_length_n_l() {
    assert_eq!(sub("${@:2:2}", &["a", "b", "c", "d"]), "b c");
    assert_eq!(sub("${@:1:1}", &["a", "b", "c"]), "a");
    assert_eq!(sub("${@:3:1}", &["a", "b", "c", "d"]), "c");
    assert_eq!(sub("${@:2:3}", &["a", "b", "c", "d", "e"]), "b c d");
}

#[test]
fn should_handle_out_of_range_slices() {
    assert_eq!(sub("${@:99}", &["a", "b"]), "");
    assert_eq!(sub("${@:5}", &["a", "b"]), "");
    assert_eq!(sub("${@:10:5}", &["a", "b"]), "");
}

#[test]
fn should_handle_zero_length_slices() {
    assert_eq!(sub("${@:2:0}", &["a", "b", "c"]), "");
    assert_eq!(sub("${@:1:0}", &["a", "b"]), "");
}

#[test]
fn should_handle_length_exceeding_array() {
    assert_eq!(sub("${@:2:99}", &["a", "b", "c"]), "b c");
    assert_eq!(sub("${@:1:10}", &["a", "b"]), "a b");
}

#[test]
fn should_process_slice_before_simple() {
    assert_eq!(sub("${@:2} vs $@", &["a", "b", "c"]), "b c vs a b c");
    assert_eq!(
        sub("First: ${@:1:1}, All: $@", &["x", "y", "z"]),
        "First: x, All: x y z"
    );
}

#[test]
fn should_not_recursively_substitute_slice_patterns_in_args() {
    assert_eq!(sub("${@:1}", &["${@:2}", "test"]), "${@:2} test");
    assert_eq!(sub("${@:2}", &["a", "${@:3}", "c"]), "${@:3} c");
}

#[test]
fn should_handle_mixed_usage_with_positional_args() {
    assert_eq!(
        sub("$1: ${@:2}", &["cmd", "arg1", "arg2"]),
        "cmd: arg1 arg2"
    );
    assert_eq!(sub("$1 $2 ${@:3}", &["a", "b", "c", "d"]), "a b c d");
}

#[test]
fn should_treat_0_as_all_args() {
    assert_eq!(sub("${@:0}", &["a", "b", "c"]), "a b c");
}

#[test]
fn should_handle_empty_args_array() {
    assert_eq!(sub("${@:2}", &[]), "");
    assert_eq!(sub("${@:1}", &[]), "");
}

#[test]
fn should_handle_single_arg_array() {
    assert_eq!(sub("${@:1}", &["only"]), "only");
    assert_eq!(sub("${@:2}", &["only"]), "");
}

#[test]
fn should_handle_multiple_slices_in_one_template() {
    assert_eq!(sub("${@:1:1} and ${@:2}", &["a", "b", "c"]), "a and b c");
    assert_eq!(
        sub("${@:1:2} vs ${@:3:2}", &["a", "b", "c", "d", "e"]),
        "a b vs c d"
    );
}

#[test]
fn should_handle_quoted_arguments_in_slices() {
    assert_eq!(
        sub("${@:2}", &["cmd", "first arg", "second arg"]),
        "first arg second arg"
    );
}

#[test]
fn should_handle_special_characters_in_sliced_args() {
    assert_eq!(
        sub("${@:2}", &["cmd", "$100", "@user", "#tag"]),
        "$100 @user #tag"
    );
}

#[test]
fn should_handle_unicode_in_sliced_args() {
    assert_eq!(sub("${@:1}", &["日本語", "🎉", "café"]), "日本語 🎉 café");
}

#[test]
fn should_handle_slice_with_no_spacing() {
    assert_eq!(
        sub("prefix${@:2}suffix", &["a", "b", "c"]),
        "prefixb csuffix"
    );
}

#[test]
fn should_parse_simple_space_separated_arguments() {
    assert_eq!(parse("a b c"), vec!["a", "b", "c"]);
}

#[test]
fn should_parse_quoted_arguments_with_spaces() {
    assert_eq!(parse("\"first arg\" second"), vec!["first arg", "second"]);
}

#[test]
fn should_parse_single_quoted_arguments() {
    assert_eq!(parse("'first arg' second"), vec!["first arg", "second"]);
}

#[test]
fn should_parse_mixed_quote_styles() {
    assert_eq!(
        parse("\"double\" 'single' \"double again\""),
        vec!["double", "single", "double again"]
    );
}

#[test]
fn should_handle_empty_string() {
    assert_eq!(parse(""), Vec::<String>::new());
}

#[test]
fn should_handle_extra_spaces() {
    assert_eq!(parse("a  b   c"), vec!["a", "b", "c"]);
}

#[test]
fn should_handle_tabs_as_separators() {
    assert_eq!(parse("a\tb\tc"), vec!["a", "b", "c"]);
}

#[test]
fn should_handle_quoted_empty_string() {
    assert_eq!(parse("\"\" \" \""), vec!["", " "]);
    assert_eq!(parse("a '' c"), vec!["a", "", "c"]);
    assert_eq!(parse("a \"\""), vec!["a", ""]);
}

#[test]
fn should_handle_arguments_with_special_characters() {
    assert_eq!(parse("$100 @user #tag"), vec!["$100", "@user", "#tag"]);
}

#[test]
fn should_handle_unicode_characters_2() {
    assert_eq!(parse("日本語 🎉 café"), vec!["日本語", "🎉", "café"]);
}

#[test]
fn should_handle_newlines_in_quoted_arguments() {
    assert_eq!(
        parse("\"line1\nline2\" second"),
        vec!["line1\nline2", "second"]
    );
}

#[test]
fn should_treat_unquoted_newlines_as_separators() {
    assert_eq!(
        parse("label-2\n\nHere is some description #2."),
        vec!["label-2", "Here", "is", "some", "description", "#2."]
    );
}

#[test]
fn should_collapse_mixed_unquoted_whitespace() {
    assert_eq!(parse("a\n\n\tb  c"), vec!["a", "b", "c"]);
}

#[test]
fn should_handle_escaped_quotes_inside_quoted_strings() {
    assert_eq!(parse("\"quoted \\\"text\\\"\""), vec!["quoted \"text\""]);
    assert_eq!(parse("'it\\'s here' next"), vec!["it's here", "next"]);
    assert_eq!(
        parse("\"C:\\dir\\file\" '\\\\server\\share'"),
        vec!["C:\\dir\\file", "\\\\server\\share"]
    );
    assert_eq!(parse("\"it's\" 'a\\\"b'"), vec!["it's", "a\\\"b"]);
    assert_eq!(parse("say \\\"hi"), vec!["say", "\\\"hi"]);
}

#[test]
fn should_keep_apostrophes_inside_words() {
    assert_eq!(
        parse("why doesn't the user's cache work"),
        vec!["why", "doesn't", "the", "user's", "cache", "work"]
    );
    assert_eq!(
        parse("why doesn't this work"),
        vec!["why", "doesn't", "this", "work"]
    );
}

#[test]
fn should_treat_an_unclosed_quote_as_literal_text() {
    assert_eq!(parse("'tis the season"), vec!["'tis", "the", "season"]);
    assert_eq!(parse("say \"hello world"), vec!["say", "\"hello", "world"]);
    assert_eq!(parse("a '"), vec!["a", "'"]);
    assert_eq!(parse("\"abc\\\""), vec!["\"abc\\\""]);
    assert_eq!(parse("\"it's\" 'x"), vec!["it's", "'x"]);
}

#[test]
fn should_handle_trailing_spaces() {
    assert_eq!(parse("a b c   "), vec!["a", "b", "c"]);
}

#[test]
fn should_handle_leading_spaces() {
    assert_eq!(parse("   a b c"), vec!["a", "b", "c"]);
}

#[test]
fn should_replace_and_arguments_identically() {
    let args = ["foo", "bar", "baz"];
    assert_eq!(sub("Test: $@", &args), sub("Test: $ARGUMENTS", &args));
}

#[test]
fn should_handle_both_syntaxes_in_same_command_with_same_result() {
    let args = ["x", "y", "z"];
    let result1 = sub("$@ and $ARGUMENTS", &args);
    let result2 = sub("$ARGUMENTS and $@", &args);
    assert_eq!(result1, result2);
    assert_eq!(result1, "x y z and x y z");
}

#[test]
fn should_handle_very_long_argument_lists() {
    let args: Vec<String> = (0..100).map(|index| format!("arg{index}")).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    assert_eq!(sub("$ARGUMENTS", &refs), args.join(" "));
}

#[test]
fn should_handle_numbered_placeholders_with_multiple_digits() {
    let args: Vec<String> = (0..15).map(|index| format!("val{index}")).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    assert_eq!(sub("$10 $12 $15", &refs), "val9 val11 val14");
}

#[test]
fn should_handle_mixed_numbered_and_wildcard_placeholders() {
    assert_eq!(
        sub("$1: $@ ($ARGUMENTS)", &["first", "second", "third"]),
        "first: first second third (first second third)"
    );
}

#[test]
fn should_support_defaults_for_all_arguments() {
    let template = "${@:-default}\n${ARGUMENTS:-default}";
    assert_eq!(sub(template, &[]), "default\ndefault");
    assert_eq!(
        sub(template, &["This", "would", "be", "the", "arguments"]),
        "This would be the arguments\nThis would be the arguments"
    );
}

#[test]
fn should_handle_slice_in_middle_of_text() {
    assert_eq!(
        sub("Process ${@:2} with $1", &["tool", "file1", "file2"]),
        "Process file1 file2 with tool"
    );
}

#[test]
fn should_combine_positional_slice_and_wildcard_placeholders() {
    let args = ["eslint", "file1.ts", "file2.ts", "file3.ts"];
    assert_eq!(
        sub("Run $1 on ${@:2:2}, then process $@", &args),
        "Run eslint on file1.ts file2.ts, then process eslint file1.ts file2.ts file3.ts"
    );
}

#[test]
fn should_handle_large_slice_lengths_gracefully() {
    let args: Vec<String> = (1..=10).map(|index| format!("arg{index}")).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    assert_eq!(sub("${@:5:100}", &refs), "arg5 arg6 arg7 arg8 arg9 arg10");
}

#[test]
fn should_use_positional_default_for_empty_quoted_argument_without_shifting_later_args() {
    let templates = [template("review", "Review $2. Focus: ${1:-correctness}.")];
    assert_eq!(
        expand_prompt_template("/review \"\" src/index.ts", &templates),
        "Review src/index.ts. Focus: correctness."
    );
    assert_eq!(
        expand_prompt_template("/review '' src/index.ts", &templates),
        "Review src/index.ts. Focus: correctness."
    );
}

#[test]
fn should_split_template_arguments_on_unquoted_newlines() {
    let templates = [template("arg-test", "- arg1: $1\n- rest: ${@:2}")];
    assert_eq!(
        expand_prompt_template(
            "/arg-test label-2\n\nHere is some description #2.",
            &templates
        ),
        "- arg1: label-2\n- rest: Here is some description #2."
    );
}

#[test]
fn should_support_template_command_separated_from_args_by_newline() {
    let templates = [template("arg-test", "arg1: $1")];
    assert_eq!(
        expand_prompt_template("/arg-test\nlabel-2", &templates),
        "arg1: label-2"
    );
}

#[test]
fn should_parse_and_substitute_together_correctly() {
    let args = parse("Button \"onClick handler\" \"disabled support\"");
    assert_eq!(
        substitute_args("Create component $1 with features: $ARGUMENTS", &args),
        "Create component Button with features: Button onClick handler disabled support"
    );
}

#[test]
fn should_handle_the_example_from_readme() {
    let args = parse("Button \"onClick handler\" \"disabled support\"");
    assert_eq!(
        substitute_args(
            "Create a React component named $1 with features: $ARGUMENTS",
            &args
        ),
        "Create a React component named Button with features: Button onClick handler disabled support"
    );
}

#[test]
fn should_produce_same_result_with_and_arguments() {
    let args = parse("feature1 feature2 feature3");
    assert_eq!(
        substitute_args("Implement: $@", &args),
        substitute_args("Implement: $ARGUMENTS", &args)
    );
}

fn argument_hint_of(dir: &Path, name: &str) -> (Option<String>, String) {
    let loaded = load_dir(dir);
    let found = loaded
        .templates
        .into_iter()
        .find(|template| template.name == name)
        .unwrap();
    (found.argument_hint, found.description)
}

#[test]
fn should_parse_required_argument_hint_from_frontmatter() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "pr",
        "---\ndescription: Review PRs from URLs with structured issue and code analysis\nargument-hint: \"<PR-URL>\"\n---\nYou are given one or more GitHub PR URLs: $@",
    );
    let (hint, description) = argument_hint_of(dir.path(), "pr");
    assert_eq!(hint.as_deref(), Some("<PR-URL>"));
    assert_eq!(
        description,
        "Review PRs from URLs with structured issue and code analysis"
    );
}

#[test]
fn should_parse_optional_argument_hint_from_frontmatter() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "wr",
        "---\ndescription: Finish the current task end-to-end with changelog, commit, and push\nargument-hint: \"[instructions]\"\n---\nWrap it. Additional instructions: $ARGUMENTS",
    );
    let (hint, description) = argument_hint_of(dir.path(), "wr");
    assert_eq!(hint.as_deref(), Some("[instructions]"));
    assert_eq!(
        description,
        "Finish the current task end-to-end with changelog, commit, and push"
    );
}

#[test]
fn should_leave_argument_hint_undefined_when_not_specified() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "cl",
        "---\ndescription: Audit changelog entries before release\n---\nAudit changelog entries for all commits since the last release.",
    );
    assert_eq!(argument_hint_of(dir.path(), "cl").0, None);
}

#[test]
fn should_ignore_empty_argument_hint() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "empty-hint",
        "---\ndescription: A command with empty hint\nargument-hint: \"\"\n---\nDo something",
    );
    assert_eq!(argument_hint_of(dir.path(), "empty-hint").0, None);
}

#[test]
fn should_preserve_argument_hint_with_special_characters() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "is",
        "---\ndescription: Analyze GitHub issues (bugs or feature requests)\nargument-hint: \"<issue>\"\n---\nAnalyze GitHub issue(s): $ARGUMENTS",
    );
    assert_eq!(
        argument_hint_of(dir.path(), "is").0.as_deref(),
        Some("<issue>")
    );
}

#[test]
fn reports_invalid_yaml_frontmatter_and_keeps_valid_siblings() {
    let dir = TempDir::new().unwrap();
    write_template(
        dir.path(),
        "invalid",
        "---\ndescription: Broken: unquoted colon\n---\nDo something.\n",
    );
    write_template(dir.path(), "valid", "Valid prompt content.");
    let loaded = load_dir(dir.path());
    let names: Vec<_> = loaded.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["valid"]);
    assert_eq!(loaded.diagnostics.len(), 1);
    let diagnostic = &loaded.diagnostics[0];
    assert_eq!(diagnostic.kind, DiagnosticKind::Warning);
    assert_eq!(
        diagnostic.path.as_deref(),
        Some(dir.path().join("prompts").join("invalid.md").as_path())
    );
    assert!(
        diagnostic.message.contains("line 1"),
        "{}",
        diagnostic.message
    );
}
