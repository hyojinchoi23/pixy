use std::{collections::HashMap, sync::LazyLock};

use regress::Regex;

use super::html::decode_html_entity_at;

pub type HighlightFormatter = Box<dyn Fn(&str) -> String + Send + Sync>;

/// Formatters by highlight scope; the `default` entry formats text outside any mapped scope.
#[derive(Default)]
pub struct HighlightTheme {
    formatters: HashMap<String, HighlightFormatter>,
}

impl HighlightTheme {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(
        mut self,
        scope: &str,
        formatter: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        self.formatters
            .insert(scope.to_owned(), Box::new(formatter));
        self
    }

    fn get(&self, scope: &str) -> Option<&HighlightFormatter> {
        self.formatters.get(scope)
    }
}

/// The highlighter that produces the HTML `render_highlighted_html` consumes (highlight.js in the original).
pub trait HighlightEngine {
    fn highlight(
        &self,
        code: &str,
        language: Option<&str>,
        ignore_illegals: bool,
        language_subset: Option<&[String]>,
    ) -> Result<String, String>;
    fn supports_language(&self, name: &str) -> bool;
    /// Number of registered grammars.
    fn language_count(&self) -> usize;
}

#[derive(Default)]
pub struct HighlightOptions {
    pub language: Option<String>,
    pub ignore_illegals: bool,
    pub language_subset: Option<Vec<String>>,
    pub theme: HighlightTheme,
}

const SPAN_CLOSE: &str = "</span>";
const HIGHLIGHT_CLASS_PREFIX: &str = "hljs-";

static CLASS_ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::new(r#"\sclass\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("valid class attribute regex")
});

fn get_scope_from_span_tag(tag: &str) -> Option<String> {
    let found = CLASS_ATTRIBUTE.find(tag)?;
    let class_value = found
        .group(1)
        .or_else(|| found.group(2))
        .map(|range| &tag[range])
        .filter(|value| !value.is_empty())?;
    class_value
        .split(super::text::is_js_whitespace)
        .find_map(|class_name| class_name.strip_prefix(HIGHLIGHT_CLASS_PREFIX))
        .map(str::to_owned)
}

fn get_scope_formatter<'a>(
    scope: &str,
    theme: &'a HighlightTheme,
) -> Option<&'a HighlightFormatter> {
    if let Some(exact) = theme.get(scope) {
        return Some(exact);
    }
    if let Some(dot) = scope.find('.')
        && let Some(prefix) = theme.get(&scope[..dot])
    {
        return Some(prefix);
    }
    if let Some(dash) = scope.find('-')
        && let Some(prefix) = theme.get(&scope[..dash])
    {
        return Some(prefix);
    }
    None
}

fn get_active_formatter<'a>(
    scopes: &[Option<String>],
    theme: &'a HighlightTheme,
) -> Option<&'a HighlightFormatter> {
    scopes
        .iter()
        .rev()
        .flatten()
        .find_map(|scope| get_scope_formatter(scope, theme))
        .or_else(|| theme.get("default"))
}

fn is_span_open_tag_start(html: &str, index: usize) -> bool {
    html[index..].starts_with("<span")
        && matches!(
            html.as_bytes().get(index + "<span".len()),
            Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')
        )
}

fn flush_text(
    text_buffer: &mut String,
    output: &mut String,
    scopes: &[Option<String>],
    theme: &HighlightTheme,
) {
    if text_buffer.is_empty() {
        return;
    }
    match get_active_formatter(scopes, theme) {
        Some(formatter) => {
            let lines: Vec<String> = text_buffer
                .split('\n')
                .map(|line| {
                    if line.is_empty() {
                        String::new()
                    } else {
                        formatter(line)
                    }
                })
                .collect();
            output.push_str(&lines.join("\n"));
        }
        None => output.push_str(text_buffer),
    }
    text_buffer.clear();
}

pub fn render_highlighted_html(html: &str, theme: &HighlightTheme) -> String {
    let mut output = String::new();
    let mut text_buffer = String::new();
    let mut scopes: Vec<Option<String>> = Vec::new();
    let mut index = 0;
    while index < html.len() {
        if is_span_open_tag_start(html, index)
            && let Some(relative_end) = html[index + 5..].find('>')
        {
            flush_text(&mut text_buffer, &mut output, &scopes, theme);
            let tag_end = index + 5 + relative_end;
            scopes.push(get_scope_from_span_tag(&html[index..=tag_end]));
            index = tag_end + 1;
            continue;
        }
        if html[index..].starts_with(SPAN_CLOSE) {
            flush_text(&mut text_buffer, &mut output, &scopes, theme);
            scopes.pop();
            index += SPAN_CLOSE.len();
            continue;
        }
        if html.as_bytes()[index] == b'&'
            && let Some(decoded) = decode_html_entity_at(html, index)
        {
            text_buffer.push_str(&decoded.text);
            index += decoded.length;
            continue;
        }
        let ch = html[index..].chars().next().unwrap_or('\u{fffd}');
        text_buffer.push(ch);
        index += ch.len_utf8();
    }
    flush_text(&mut text_buffer, &mut output, &scopes, theme);
    output
}

pub fn highlight(
    engine: &dyn HighlightEngine,
    code: &str,
    options: &HighlightOptions,
) -> Result<String, String> {
    let html = engine.highlight(
        code,
        options.language.as_deref(),
        options.ignore_illegals,
        options.language_subset.as_deref(),
    )?;
    Ok(render_highlighted_html(&html, &options.theme))
}
