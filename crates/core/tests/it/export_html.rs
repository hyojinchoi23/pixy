use std::{
    fs,
    path::{Path, PathBuf},
};

use base64::Engine;
use indexmap::IndexMap;
use pixy_core::core::{
    export_html::{
        ExportOptions, ExportTheme, ThemeExportColors,
        ansi_to_html::{ansi_lines_to_html, ansi_to_html},
        export_from_file,
        tool_renderer::{
            ToolHtmlRenderer, ToolHtmlRendererDeps, ToolRenderContext, ToolRenderResult,
            ToolRendererSource, ToolRenderers, ToolResultRenderOptions, create_tool_html_renderer,
        },
    },
    session_environment::SessionEnvironment,
    session_manager::CURRENT_SESSION_VERSION,
};
use regex::Regex;
use serde_json::{Value, json};

fn template_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/src/core/export-html")
}

fn read_template_file(path: &str) -> String {
    fs::read_to_string(template_dir().join(path)).unwrap()
}

fn assert_match(text: &str, pattern: &str) {
    assert!(
        Regex::new(pattern).unwrap().is_match(text),
        "pattern not found: {pattern}"
    );
}

fn assert_no_match(text: &str, pattern: &str) {
    assert!(
        !Regex::new(pattern).unwrap().is_match(text),
        "unexpected pattern: {pattern}"
    );
}

fn link(url: &str, text: &str, end: &str) -> String {
    format!("\x1b]8;;{url}{end}{text}\x1b]8;;{end}")
}

#[test]
fn converts_osc_8_hyperlinks_to_anchors() {
    let input = format!(
        "see {}.",
        link(
            "https://example.com/a?b=1&c=2",
            "\x1b[4mdocs\x1b[24m",
            "\x1b\\"
        )
    );
    assert_eq!(
        ansi_to_html(&input),
        "see <a href=\"https://example.com/a?b=1&amp;c=2\"><span style=\"text-decoration:underline\">docs</span></a>."
    );
    assert_eq!(
        ansi_to_html(&link("mailto:me@example.com", "mail", "\x07")),
        "<a href=\"mailto:me@example.com\">mail</a>"
    );
}

#[test]
fn keeps_styled_text_nested_inside_the_anchor_and_closes_an_unterminated_link() {
    assert_eq!(
        ansi_to_html("\x1b[31mred \x1b]8;;https://example.com\x1b\\link"),
        "<span style=\"color:#800000\">red </span><a href=\"https://example.com\"><span style=\"color:#800000\">link</span></a>"
    );
}

#[test]
fn drops_links_with_unsafe_schemes_and_other_escape_sequences() {
    assert_eq!(
        ansi_to_html(&link("javascript:alert(1)", "x", "\x1b\\")),
        "x"
    );
    assert_eq!(
        ansi_to_html(&link("java\x01script:alert(1)", "x", "\x1b\\")),
        "x"
    );
    assert_eq!(
        ansi_to_html("\x1b]0;title\x07a\x1b[2Kb\x1b]133;A\x1b\\c\x1b_pi:c\x07d\x1be"),
        "abcde"
    );
}

#[test]
fn converts_color_codes_to_inline_styles() {
    assert_eq!(
        ansi_to_html("\x1b[1;38;5;196mhot\x1b[0m \x1b[48;2;1;2;3mrgb\x1b[49m"),
        "<span style=\"color:#ff0000;font-weight:bold\">hot</span> <span style=\"background-color:rgb(1,2,3)\">rgb</span>"
    );
}

#[test]
fn preserves_whitespace_for_plain_text_tool_output_lines_without_preserving_template_whitespace() {
    let css = read_template_file("template.css");
    assert_match(
        &css,
        r"\.output-preview > div:not\(\.expand-hint\),\s*\.output-full > div:not\(\.expand-hint\) \{[\s\S]*?white-space:\s*pre-wrap;",
    );
    assert_match(&css, r"\.ansi-line\s*\{[\s\S]*?white-space:\s*pre;");
    assert_no_match(
        &css,
        r"\.output-preview,\s*\.output-full\s*\{[\s\S]*?white-space:\s*pre-wrap;",
    );
}

#[test]
fn does_not_insert_source_whitespace_between_ansi_rendered_lines() {
    assert_eq!(
        ansi_lines_to_html(&["one", "two"]),
        "<div class=\"ansi-line\">one</div><div class=\"ansi-line\">two</div>"
    );
}

struct CustomTool;

impl ToolRenderers for CustomTool {
    fn render_call(
        &self,
        _args: &Value,
        _context: &mut ToolRenderContext<'_>,
        _width: usize,
    ) -> Option<Vec<String>> {
        None
    }

    fn render_result(
        &self,
        _result: &ToolRenderResult<'_>,
        _options: ToolResultRenderOptions,
        _context: &mut ToolRenderContext<'_>,
        _width: usize,
    ) -> Option<Vec<String>> {
        Some(
            [
                "",
                "\u{1b}[31mone\u{1b}[0m",
                "two",
                "\u{1b}[0m\u{1b}]8;;\u{7}",
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    }
}

struct Source;

impl ToolRendererSource for Source {
    fn get_tool_renderers(&self, _name: &str) -> Option<&dyn ToolRenderers> {
        Some(&CustomTool)
    }
}

#[test]
fn trims_tui_spacing_lines_from_custom_tool_result_html() {
    let mut renderer = create_tool_html_renderer(ToolHtmlRendererDeps::new(&Source, "/tmp".into()));
    let rendered = renderer
        .render_result("id", "custom", &[], &Value::Null, false)
        .unwrap();
    assert_eq!(
        rendered.expanded.as_deref(),
        Some(
            "<div class=\"ansi-line\"><span style=\"color:#800000\">one</span></div><div class=\"ansi-line\">two</div>"
        )
    );
    assert_eq!(rendered.collapsed, None);
}

fn template_js() -> String {
    read_template_file("template.js")
}

#[test]
fn strips_skill_wrapper_xml_from_user_message_rendering() {
    let js = template_js();
    assert_match(&js, "parseSkillBlock");
    assert_match(&js, r"skillBlock\.userMessage");
}

#[test]
fn renders_skill_invocation_and_user_message_as_separate_sibling_blocks() {
    let js = template_js();
    assert_match(&js, "skill-invocation");
    assert_match(&js, "hasUserContent");
}

#[test]
fn renders_skill_content_as_markdown_not_raw_text() {
    assert_match(&template_js(), r"safeMarkedParse\(skillBlock\.content\)");
}

#[test]
fn shows_skill_name_and_user_message_in_the_sidebar_tree() {
    assert_match(&template_js(), "tree-role-skill");
}

#[test]
fn overrides_the_marked_link_renderer_to_use_scheme_allow_list_sanitization() {
    let js = template_js();
    assert_match(&js, r"link\s*\(\s*token\s*\)");
    assert_match(&js, r"sanitizeMarkdownUrl\(token\.href\)");
    assert_match(&js, r"\^\(https\?\|mailto\|tel\|ftp\)");
}

#[test]
fn overrides_the_marked_image_renderer_to_use_scheme_allow_list_sanitization() {
    let js = template_js();
    assert_match(&js, r"image\s*\(\s*token\s*\)");
    assert_match(&js, r"sanitizeMarkdownUrl\(token\.href\)");
}

#[test]
fn strips_c0_controls_before_checking_and_emitting_markdown_urls() {
    let js = template_js();
    assert!(js.contains("replace(/[\\x00-\\x1f\\x7f]/g, '')"));
    assert_no_match(&js, r"(?i)\^\\s\*\(javascript\|vbscript\|data\):");
}

#[test]
fn escapes_href_attributes_in_the_custom_link_renderer() {
    assert_match(&template_js(), r"escapeHtml\(href\)");
}

#[test]
fn escapes_image_mime_type_attributes() {
    let js = template_js();
    assert_no_match(&js, r"\$\{img\.mimeType\}");
    assert_match(&js, r"escapeHtml\(img\.mimeType");
}

#[test]
fn escapes_image_data_attributes() {
    let js = template_js();
    assert_no_match(&js, r#";base64,\$\{img\.data\}""#);
    assert_match(
        &js,
        r##";base64,\$\{escapeHtml\(img\.data \|\| (?:''|"")\)\}""##,
    );
}

#[test]
fn escapes_entry_ids_before_inserting_them_into_attributes() {
    let js = template_js();
    assert_no_match(&js, r#"id="\$\{entryId\}""#);
    assert_no_match(&js, r#"data-entry-id="\$\{entryId\}""#);
    assert_match(&js, r"entry-\$\{escapeHtml\(entry\.id\)\}");
    assert_match(&js, r#"data-entry-id="\$\{escapeHtml\(entryId\)\}""#);
}

#[test]
fn escapes_tree_metadata_rendered_from_session_fields() {
    let js = template_js();
    for pattern in [
        r"\[\$\{msg\.toolName \|\| 'tool'\}\]",
        r"\[\$\{msg\.role\}\]",
        r"\[model: \$\{entry\.modelId\}\]",
        r"\[thinking: \$\{entry\.thinkingLevel\}\]",
        r"\[\$\{entry\.type\}\]",
    ] {
        assert_no_match(&js, pattern);
    }
    for pattern in [
        r"\$\{escapeHtml\(msg\.toolName \|\| 'tool'\)\}",
        r"\$\{escapeHtml\(msg\.role\)\}",
        r"\$\{escapeHtml\(entry\.modelId\)\}",
        r"\$\{escapeHtml\(entry\.thinkingLevel\)\}",
        r"\$\{escapeHtml\(entry\.type\)\}",
    ] {
        assert_match(&js, pattern);
    }
}

#[test]
fn escapes_model_names_in_the_exported_header() {
    let js = template_js();
    assert_no_match(
        &js,
        r"\$\{globalStats\.models\.join\(', '\) \|\| 'unknown'\}",
    );
    assert_match(
        &js,
        r"\$\{escapeHtml\(globalStats\.models\.join\(', '\) \|\| 'unknown'\)\}",
    );
}

#[test]
fn renders_system_entries_in_the_transcript() {
    let js = template_js();
    assert_match(&js, r"if \(msg\.role === 'system'\) \{\s*let html = '';");
    assert!(js.contains("renderSystemPromptBlock('System Prompt', text)"));
    assert!(js.contains("renderToolsList('Available Tools', msg.toolsAdded)"));
}

fn dark_theme() -> ExportTheme {
    ExportTheme {
        colors: IndexMap::from([
            ("text".to_owned(), "#e5e5e7".to_owned()),
            ("userMessageBg".to_owned(), "#343541".to_owned()),
        ]),
        export: ThemeExportColors::default(),
    }
}

async fn export_empty_session(theme: &ExportTheme) -> String {
    let directory = tempfile::tempdir().unwrap();
    let environment = SessionEnvironment::new(directory.path(), directory.path(), |_| None);
    let header = json!({
        "type": "session", "version": CURRENT_SESSION_VERSION, "id": "embedded-scripts-test",
        "timestamp": "1970-01-01T00:00:00.000Z", "cwd": directory.path(),
    });
    let session_path = directory.path().join("session.jsonl");
    fs::write(&session_path, format!("{header}\n")).unwrap();
    let mut options = ExportOptions::new(theme);
    options.output_path = Some(directory.path().join("out.html"));
    let output = export_from_file(&environment, &session_path, options)
        .await
        .unwrap();
    fs::read_to_string(output).unwrap()
}

#[tokio::test]
async fn keeps_the_dollar_sign_in_the_header_cost() {
    let html = export_empty_session(&dark_theme()).await;
    assert!(html.contains("$${totalCost.toFixed(3)}"));
}

async fn assert_embeds_unchanged(path: &str) {
    let html = export_empty_session(&dark_theme()).await;
    assert!(html.contains(&read_template_file(path)));
}

#[tokio::test]
async fn embeds_template_js_unchanged() {
    let template = include_str!("../../src/core/export_html/template.js").replace(
        "{{SIDEBAR_WIDTH_STORAGE_KEY}}",
        pixy_identity::EXPORT_SIDEBAR_WIDTH_STORAGE_KEY,
    );
    let html = export_empty_session(&dark_theme()).await;
    assert!(html.contains(&template));
}

#[tokio::test]
async fn embeds_vendor_marked_min_js_unchanged() {
    assert_embeds_unchanged("vendor/marked.min.js").await;
}

#[tokio::test]
async fn embeds_vendor_marked_cjk_friendly_min_js_unchanged() {
    assert_embeds_unchanged("vendor/marked-cjk-friendly.min.js").await;
}

#[tokio::test]
async fn embeds_vendor_highlight_min_js_unchanged() {
    assert_embeds_unchanged("vendor/highlight.min.js").await;
}

#[tokio::test]
async fn embeds_the_session_as_base64_json_and_derives_export_colors() {
    let html = export_empty_session(&dark_theme()).await;
    let encoded =
        Regex::new(r#"<script id="session-data" type="application/json">([^<]+)</script>"#)
            .unwrap()
            .captures(&html)
            .unwrap()[1]
            .to_owned();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap();
    let data: Value = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(data["header"]["id"], "embedded-scripts-test");
    assert_eq!(data["entries"], json!([]));
    assert_eq!(data["leafId"], Value::Null);
    assert!(html.contains("--text: #e5e5e7;"));
    assert!(html.contains("--exportCardBg: rgb(44, 45, 55);"));
    assert!(html.contains("--exportInfoBg: rgb(72, 68, 65);"));
}

#[tokio::test]
async fn explicit_theme_export_colors_override_the_derived_ones() {
    let mut theme = dark_theme();
    theme.export.page_bg = Some("#111111".to_owned());
    let html = export_empty_session(&theme).await;
    assert!(html.contains("--exportPageBg: #111111;"));
    assert!(html.contains("--exportCardBg: rgb(44, 45, 55);"));
}
