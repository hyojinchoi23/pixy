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
