use pixy_core::utils::syntax_highlight::{HighlightTheme, render_highlighted_html};

#[test]
fn renders_highlighted_spans_with_the_provided_theme() {
    let theme = HighlightTheme::new().with("keyword", |text| format!("[keyword:{text}]"));
    assert_eq!(
        render_highlighted_html("<span class=\"hljs-keyword\">const</span> value", &theme),
        "[keyword:const] value"
    );
}

#[test]
fn decodes_html_entities_emitted_by_highlight_js() {
    let rendered = render_highlighted_html(
        "&lt;tag attr=&quot;value&quot;&gt;&amp;#x41;&#65;&lt;/tag&gt;",
        &HighlightTheme::new(),
    );
    assert_eq!(rendered, "<tag attr=\"value\">&#x41;A</tag>");
}

#[test]
fn inherits_parent_formatting_for_unmapped_nested_scopes() {
    let interpolation = format!("${}", "{x}");
    let theme = HighlightTheme::new().with("string", |text| format!("[string:{text}]"));
    let html = format!(
        "<span class=\"hljs-string\">a<span class=\"hljs-subst\">{interpolation}</span>b</span>"
    );
    assert_eq!(
        render_highlighted_html(&html, &theme),
        format!("[string:a][string:{interpolation}][string:b]")
    );
}

#[test]
fn keeps_parent_formatting_across_unscoped_nested_spans() {
    let theme = HighlightTheme::new().with("string", |text| format!("[string:{text}]"));
    let html = "<span class=\"hljs-string\">a<span class=\"language-xml\">b</span>c</span>";
    assert_eq!(
        render_highlighted_html(html, &theme),
        "[string:a][string:b][string:c]"
    );
}

use std::{rc::Rc, sync::Arc};

use pixy_core::{
    modes::interactive::theme::{
        Theme, get_language_from_path, get_markdown_theme, get_theme_by_name, highlight_code,
    },
    utils::{
        highlight_js::HighlightJsEngine,
        syntax_highlight::{HighlightEngine, HighlightOptions, highlight},
    },
};
use pixy_tui::colors::TerminalColorMode;

use crate::host_support::environment_from;

const EAGER_LANGUAGES: [&str; 20] = [
    "python",
    "java",
    "go",
    "javascript",
    "cpp",
    "typescript",
    "php",
    "ruby",
    "c",
    "csharp",
    "nix",
    "bash",
    "rust",
    "scala",
    "kotlin",
    "swift",
    "dart",
    "groovy",
    "perl",
    "lua",
];

fn theme(name: &str) -> Arc<Theme> {
    let environment = environment_from(".", ".", Vec::new());
    Arc::new(get_theme_by_name(name, TerminalColorMode::Truecolor, &environment).unwrap())
}

fn loaded_engine() -> HighlightJsEngine {
    let engine = HighlightJsEngine::new().unwrap();
    engine.load_all_languages().unwrap();
    engine
}

#[test]
fn loads_the_twenty_most_common_languages_at_startup_and_defers_the_rest() {
    let engine = HighlightJsEngine::new().unwrap();
    assert!(
        EAGER_LANGUAGES
            .iter()
            .all(|name| engine.supports_language(name))
    );
    assert!(!engine.supports_language("ada"));
    engine.load_all_languages().unwrap();
    assert!(engine.supports_language("ada"));
}

#[test]
fn maps_file_extensions_of_eagerly_loaded_languages_to_their_language() {
    assert_eq!(get_language_from_path("lib/main.dart"), Some("dart"));
    assert_eq!(get_language_from_path("flake.nix"), Some("nix"));
    assert_eq!(get_language_from_path("script.groovy"), Some("groovy"));
    assert_eq!(get_language_from_path("build.gradle"), Some("groovy"));
    assert_eq!(get_language_from_path("src/Main.kt"), Some("kotlin"));
}

#[test]
fn highlights_code_through_highlight_js() {
    let engine = HighlightJsEngine::new().unwrap();
    assert!(engine.supports_language("typescript"));
    let options = HighlightOptions {
        language: Some("typescript".to_owned()),
        ignore_illegals: true,
        language_subset: None,
        theme: HighlightTheme::new()
            .with("keyword", |text| format!("[keyword:{text}]"))
            .with("number", |text| format!("[number:{text}]")),
    };
    let rendered = highlight(&engine, "const value = 1", &options).unwrap();
    assert!(rendered.contains("[keyword:const]"));
    assert!(rendered.contains("[number:1]"));
}

#[test]
fn colors_each_line_of_python_docstrings_independently() {
    let engine = loaded_engine();
    let theme = theme("dark");
    let code = "\"\"\"\nline one\n\nline two\n\"\"\"\nafter";
    let ansi = theme.get_fg_ansi("syntaxString").unwrap();
    let text = theme.get_fg_ansi("text").unwrap();
    let expected = vec![
        format!("{ansi}\"\"\"\x1b[39m"),
        format!("{ansi}line one\x1b[39m"),
        String::new(),
        format!("{ansi}line two\x1b[39m"),
        format!("{ansi}\"\"\"\x1b[39m"),
        format!("{text}after\x1b[39m"),
    ];
    assert_eq!(
        highlight_code(&engine, &theme, code, Some("python")),
        expected
    );
    let engine: Rc<dyn HighlightEngine> = Rc::new(engine);
    let markdown = get_markdown_theme(&theme, &engine);
    let highlighter = markdown.highlight_code.unwrap();
    assert_eq!(highlighter(code, Some("python")), expected);
}

#[test]
fn colors_unscoped_highlighted_code_with_the_theme_foreground() {
    let engine = loaded_engine();
    let theme = theme("light");
    let lines = highlight_code(
        &engine,
        &theme,
        "plainIdentifier\nconst answer = 42;",
        Some("typescript"),
    );
    let text = theme.get_fg_ansi("text").unwrap();
    assert_eq!(lines[0], format!("{text}plainIdentifier\x1b[39m"));
    assert!(lines[1].contains(&format!("{text} answer = \x1b[39m")));
}

#[test]
fn colors_diff_additions_and_deletions_in_fenced_diff_blocks() {
    let engine = loaded_engine();
    let theme = theme("dark");
    let lines = highlight_code(&engine, &theme, "-old\n+new\n", Some("diff"));
    assert_eq!(
        lines[0],
        format!(
            "{}-old\x1b[39m",
            theme.get_fg_ansi("toolDiffRemoved").unwrap()
        )
    );
    assert_eq!(
        lines[1],
        format!(
            "{}+new\x1b[39m",
            theme.get_fg_ansi("toolDiffAdded").unwrap()
        )
    );
}

#[test]
fn keeps_cli_highlight_default_styled_scopes_mapped_to_theme_styles() {
    let engine = loaded_engine();
    let theme = theme("dark");
    let fg = |name: &str, text: &str| format!("{}{text}\x1b[39m", theme.get_fg_ansi(name).unwrap());
    assert!(
        highlight_code(&engine, &theme, "const re = /foo+/gi;", Some("javascript"))[0]
            .contains(&fg("syntaxString", "/foo+/gi"))
    );
    assert_eq!(
        highlight_code(&engine, &theme, "@decorator", Some("python"))[0],
        fg("muted", "@decorator")
    );
    assert!(
        highlight_code(&engine, &theme, "<div></div>", Some("html"))[0]
            .contains(&fg("syntaxKeyword", "div"))
    );
}
