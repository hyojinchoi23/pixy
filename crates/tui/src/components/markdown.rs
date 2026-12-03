mod cjk;
mod helpers;
mod inline;
mod latex_ext;
mod lexer;
mod rules;
mod rules_data;
mod token;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use self::helpers::{exec, trim};
use self::lexer::{Lexed, lex};
use self::token::{Kind, TokId};
use crate::js;
use crate::latex::{RenderLatexOptions, render_latex};
use crate::terminal_image::{hyperlink, is_image_line};
use crate::tui::{Component, RenderedLines, TuiEnv, rendered};
use crate::utils::{apply_background_to_line, visible_width, wrap_text_with_ansi};

pub type StyleFn = Rc<dyn Fn(&str) -> String>;
pub type HighlightFn = Rc<dyn Fn(&str, Option<&str>) -> Vec<String>>;
pub type TransformFn = Rc<dyn Fn(&str, usize) -> String>;

/// Default text styling for markdown content. Applied to all text unless overridden by markdown formatting.
#[derive(Clone, Default)]
pub struct DefaultTextStyle {
    pub color: Option<StyleFn>,
    pub bg_color: Option<StyleFn>,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub underline: bool,
}

/// Theme functions for markdown elements. Each function takes text and returns styled text with ANSI codes.
#[derive(Clone)]
pub struct MarkdownTheme {
    pub heading: StyleFn,
    pub link: StyleFn,
    pub link_url: StyleFn,
    pub code: StyleFn,
    pub code_block: StyleFn,
    pub code_block_border: StyleFn,
    pub quote: StyleFn,
    pub quote_border: StyleFn,
    pub hr: StyleFn,
    pub list_bullet: StyleFn,
    pub bold: StyleFn,
    pub italic: StyleFn,
    pub strikethrough: StyleFn,
    pub underline: StyleFn,
    /// Highlighted lines of a code block. A Markdown component reuses the result for the same code until `invalidate()`.
    pub highlight_code: Option<HighlightFn>,
    /// Prefix applied to each rendered code block line (default: two spaces).
    pub code_block_indent: Option<String>,
}

#[derive(Clone)]
pub struct MarkdownOptions {
    /// Preserve source list markers instead of normalizing them.
    pub preserve_ordered_list_markers: bool,
    /// Preserve source backslash escapes instead of normalizing escaped punctuation.
    pub preserve_backslash_escapes: bool,
    /// Transform source Markdown before parsing, with the exact width available for content.
    pub transform: Option<TransformFn>,
    /// Render supported LaTeX math expressions as Unicode text.
    pub render_latex: bool,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self {
            preserve_ordered_list_markers: false,
            preserve_backslash_escapes: false,
            transform: None,
            render_latex: true,
        }
    }
}

#[derive(Clone)]
struct InlineStyle {
    apply: StyleFn,
    prefix: String,
}

struct RenderedBlock {
    width: i64,
    next_token_kind: Option<Kind>,
    lines: Vec<String>,
    highlighted_code: HashMap<String, Vec<String>>,
}

type SharedBlock = Rc<RefCell<RenderedBlock>>;

pub struct Markdown {
    env: TuiEnv,
    text: String,
    padding_x: usize,
    padding_y: usize,
    default_text_style: Option<DefaultTextStyle>,
    theme: MarkdownTheme,
    options: MarkdownOptions,
    default_style: RefCell<Option<InlineStyle>>,
    cached_text: Option<String>,
    cached_width: Option<i64>,
    cached_lines: Option<RenderedLines>,
    cached_tokens: Option<(String, Rc<Lexed>)>,
    blocks: Option<HashMap<String, SharedBlock>>,
    block_highlighted_code: RefCell<Option<HashMap<String, Vec<String>>>>,
}

fn strip_html_comments(html: &str) -> String {
    js::regex!(r"<!--[\s\S]*?(?:-->|$)", "").replace_all(html, "")
}

fn trim_partial_closing_fences(lexed: &mut Lexed) {
    let mut tokens = lexed.tokens.clone();
    loop {
        let Some(&last) = tokens.last() else {
            return;
        };
        match lexed.arena[last].kind {
            Kind::List => {
                let Some(&item) = lexed.arena[last].items.last() else {
                    return;
                };
                tokens = lexed.arena[item].tokens.clone();
            }
            Kind::Blockquote => tokens = lexed.arena[last].tokens.clone(),
            Kind::Code => break,
            _ => return,
        }
    }
    let Some(&last) = tokens.last() else {
        return;
    };
    let token = &mut lexed.arena[last];
    let Some(marker) =
        exec(js::regex!(r"^(`{3,}|~{3,})", ""), &token.raw).map(|found| found.str(1).to_owned())
    else {
        return;
    };
    let last_line = token.raw.rsplit('\n').next().unwrap_or("").to_owned();
    let marker_char = marker.chars().next().unwrap_or('`');
    if last_line.is_empty()
        || last_line.chars().count() >= marker.chars().count()
        || last_line != marker_char.to_string().repeat(last_line.chars().count())
    {
        return;
    }
    let cut = token.text.len().saturating_sub(last_line.len());
    let mut text = token.text[..cut].to_owned();
    if text.ends_with('\n') {
        text.pop();
    }
    token.text = text;
}

fn remove_html_comment_blocks(arena: &mut [self::token::Token], tokens: &mut Vec<TokId>) {
    let mut i = tokens.len();
    while i > 0 {
        i -= 1;
        let id = tokens[i];
        match arena[id].kind {
            Kind::List => {
                for item in arena[id].items.clone() {
                    let mut item_tokens = std::mem::take(&mut arena[item].tokens);
                    remove_html_comment_blocks(arena, &mut item_tokens);
                    arena[item].tokens = item_tokens;
                }
            }
            Kind::Blockquote => {
                let mut children = std::mem::take(&mut arena[id].tokens);
                remove_html_comment_blocks(arena, &mut children);
                arena[id].tokens = children;
            }
            Kind::Html if trim(&strip_html_comments(&arena[id].raw)).is_empty() => {
                tokens.remove(i);
                let at = |index: usize| tokens.get(index).map(|token| arena[*token].kind);
                if at(i) == Some(Kind::Space) && (i == 0 || at(i - 1) == Some(Kind::Space)) {
                    tokens.remove(i);
                } else if i == tokens.len() && i > 0 && at(i - 1) == Some(Kind::Space) {
                    i -= 1;
                    tokens.remove(i);
                }
            }
            _ => {}
        }
    }
}

fn parse(source: &str) -> Lexed {
    let mut lexed = lex(source);
    trim_partial_closing_fences(&mut lexed);
    let mut tokens = std::mem::take(&mut lexed.tokens);
    remove_html_comment_blocks(&mut lexed.arena, &mut tokens);
    lexed.tokens = tokens;
    lexed
}

fn style_prefix(style: &dyn Fn(&str) -> String) -> String {
    let styled = style("\u{0}");
    match styled.find('\u{0}') {
        Some(index) => styled[..index].to_owned(),
        None => String::new(),
    }
}

fn has_following_block(next: Option<Kind>) -> bool {
    next.is_some_and(|kind| kind != Kind::Space)
}

fn spaces(count: usize) -> String {
    " ".repeat(count)
}

impl Markdown {
    pub fn new(
        env: TuiEnv,
        text: &str,
        padding_x: usize,
        padding_y: usize,
        theme: MarkdownTheme,
        default_text_style: Option<DefaultTextStyle>,
        options: Option<MarkdownOptions>,
    ) -> Self {
        Self {
            env,
            text: text.to_owned(),
            padding_x,
            padding_y,
            default_text_style,
            theme,
            options: options.unwrap_or_default(),
            default_style: RefCell::new(None),
            cached_text: None,
            cached_width: None,
            cached_lines: None,
            cached_tokens: None,
            blocks: None,
            block_highlighted_code: RefCell::new(None),
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_owned();
        self.clear_render_cache();
    }

    fn clear_render_cache(&mut self) {
        self.cached_text = None;
        self.cached_width = None;
        self.cached_lines = None;
    }

    fn apply_default_style(&self, text: &str) -> String {
        Self::style_with(&self.default_text_style, &self.theme, text)
    }

    fn default_inline_style(&self) -> InlineStyle {
        if let Some(style) = self.default_style.borrow().as_ref() {
            return style.clone();
        }
        let (style, theme) = (self.default_text_style.clone(), self.theme.clone());
        let prefix = if style.is_some() {
            style_prefix(&|text: &str| Markdown::style_with(&style, &theme, text))
        } else {
            String::new()
        };
        let apply: StyleFn = Rc::new(move |text: &str| Markdown::style_with(&style, &theme, text));
        let inline = InlineStyle { apply, prefix };
        *self.default_style.borrow_mut() = Some(inline.clone());
        inline
    }

    fn style_with(style: &Option<DefaultTextStyle>, theme: &MarkdownTheme, text: &str) -> String {
        let Some(style) = style else {
            return text.to_owned();
        };
        let mut styled = text.to_owned();
        if let Some(color) = &style.color {
            styled = color(&styled);
        }
        if style.bold {
            styled = (theme.bold)(&styled);
        }
        if style.italic {
            styled = (theme.italic)(&styled);
        }
        if style.strikethrough {
            styled = (theme.strikethrough)(&styled);
        }
        if style.underline {
            styled = (theme.underline)(&styled);
        }
        styled
    }

    fn apply_block_text_style(&self, text: &str, style: Option<&InlineStyle>) -> String {
        match style {
            Some(style) => (style.apply)(text),
            None => self.apply_default_style(text),
        }
    }

    fn hyperlinks_enabled(&self) -> bool {
        self.env
            .images
            .borrow_mut()
            .get_capabilities(&*self.env.host)
            .hyperlinks
    }

    fn render_block(
        &self,
        lexed: &Lexed,
        block: &SharedBlock,
        token: TokId,
        next_kind: Option<Kind>,
        width: i64,
        content_width: i64,
    ) {
        {
            let mut block = block.borrow_mut();
            *self.block_highlighted_code.borrow_mut() =
                Some(std::mem::take(&mut block.highlighted_code));
        }
        let left_margin = spaces(self.padding_x);
        let right_margin = spaces(self.padding_x);
        let bg = self
            .default_text_style
            .as_ref()
            .and_then(|style| style.bg_color.clone());
        let mut lines: Vec<String> = Vec::new();
        let token_lines: Vec<String> = self
            .render_token(lexed, token, content_width, next_kind, None)
            .into_iter()
            .flat_map(|line| {
                if is_image_line(&line) {
                    line.split('\n').map(str::to_owned).collect::<Vec<_>>()
                } else {
                    vec![line]
                }
            })
            .collect();
        for line in token_lines {
            if is_image_line(&line) {
                lines.push(line);
                continue;
            }
            for wrapped in wrap_text_with_ansi(&line, content_width as f64) {
                let with_margins = format!("{left_margin}{wrapped}{right_margin}");
                if let Some(bg) = &bg {
                    lines.push(
                        apply_background_to_line(&with_margins, width as f64, |text| bg(text))
                            .unwrap_or(with_margins),
                    );
                } else {
                    let padding = (width as f64 - visible_width(&with_margins)).max(0.0) as usize;
                    lines.push(format!("{with_margins}{}", spaces(padding)));
                }
            }
        }
        let highlighted = self
            .block_highlighted_code
            .borrow_mut()
            .take()
            .unwrap_or_default();
        let mut block = block.borrow_mut();
        block.highlighted_code = highlighted;
        block.lines = lines;
        block.width = width;
        block.next_token_kind = next_kind;
    }

    fn render_token(
        &self,
        lexed: &Lexed,
        id: TokId,
        width: i64,
        next: Option<Kind>,
        style: Option<&InlineStyle>,
    ) -> Vec<String> {
        let token = &lexed.arena[id];
        let mut lines: Vec<String> = Vec::new();
        match token.kind {
            Kind::Heading => {
                let level = token.depth;
                let prefix = format!("{} ", "#".repeat(level));
                let theme = self.theme.clone();
                let heading_style: StyleFn = if level == 1 {
                    Rc::new(move |text: &str| {
                        (theme.heading)(&(theme.bold)(&(theme.underline)(text)))
                    })
                } else {
                    Rc::new(move |text: &str| (theme.heading)(&(theme.bold)(text)))
                };
                let heading_context = InlineStyle {
                    prefix: style_prefix(&*heading_style),
                    apply: heading_style.clone(),
                };
                let heading_text =
                    self.render_inline_tokens(lexed, &token.tokens, Some(&heading_context));
                let styled = if level >= 3 {
                    format!("{}{heading_text}", heading_style(&prefix))
                } else {
                    heading_text
                };
                lines.push(styled);
                if has_following_block(next) {
                    lines.push(String::new());
                }
            }
            Kind::Paragraph => {
                lines.push(self.render_inline_tokens(lexed, &token.tokens, style));
                if next.is_some_and(|kind| kind != Kind::List && kind != Kind::Space) {
                    lines.push(String::new());
                }
            }
            Kind::Text => lines.push(self.render_inline_tokens(lexed, &[id], style)),
            Kind::LatexBlock => {
                let mut rendered_text = if !token.pending && self.options.render_latex {
                    render_latex(&token.text, RenderLatexOptions { display: true })
                } else {
                    None
                };
                if rendered_text.as_ref().is_none_or(|text| {
                    text.split('\n')
                        .any(|line| visible_width(line) > width as f64)
                }) {
                    rendered_text = Some(trim(&token.raw).to_owned());
                }
                for line in rendered_text.unwrap_or_default().split('\n') {
                    lines.push(self.apply_block_text_style(line, style));
                }
                if has_following_block(next) {
                    lines.push(String::new());
                }
            }
            Kind::Code => {
                let indent = self
                    .theme
                    .code_block_indent
                    .clone()
                    .unwrap_or_else(|| "  ".to_owned());
                let lang = token.lang.as_deref();
                lines.push((self.theme.code_block_border)(&format!(
                    "```{}",
                    lang.unwrap_or("")
                )));
                if let Some(highlight) = &self.theme.highlight_code {
                    let key = format!("{}\0{}", lang.unwrap_or(""), token.text);
                    let cached = self
                        .block_highlighted_code
                        .borrow()
                        .as_ref()
                        .and_then(|map| map.get(&key).cloned());
                    let highlighted = match cached {
                        Some(lines) => lines,
                        None => {
                            let computed = highlight(&token.text, lang);
                            if let Some(map) = self.block_highlighted_code.borrow_mut().as_mut() {
                                map.insert(key, computed.clone());
                            }
                            computed
                        }
                    };
                    for line in highlighted {
                        lines.push(format!("{indent}{line}"));
                    }
                } else {
                    for code_line in token.text.split('\n') {
                        lines.push(format!("{indent}{}", (self.theme.code_block)(code_line)));
                    }
                }
                lines.push((self.theme.code_block_border)("```"));
                if has_following_block(next) {
                    lines.push(String::new());
                }
            }
            Kind::List => lines.extend(self.render_list(lexed, id, 0, width, style)),
            Kind::Table => lines.extend(self.render_table(lexed, id, width, next, style)),
            Kind::Blockquote => self.render_blockquote(lexed, id, width, next, style, &mut lines),
            Kind::Hr => {
                lines.push((self.theme.hr)(&"─".repeat(width.clamp(0, 80) as usize)));
                if has_following_block(next) {
                    lines.push(String::new());
                }
            }
            Kind::Html => lines
                .push(self.apply_block_text_style(trim(&strip_html_comments(&token.raw)), style)),
            Kind::Space => lines.push(String::new()),
            Kind::Def | Kind::Checkbox | Kind::Br | Kind::ListItem | Kind::TableCell => {}
            _ => lines.push(token.text.clone()),
        }
        lines
    }

    fn render_blockquote(
        &self,
        lexed: &Lexed,
        id: TokId,
        width: i64,
        next: Option<Kind>,
        style: Option<&InlineStyle>,
        lines: &mut Vec<String>,
    ) {
        let token = &lexed.arena[id];
        let theme = self.theme.clone();
        let quote_style: StyleFn = Rc::new(move |text: &str| (theme.quote)(&(theme.italic)(text)));
        let quote_prefix = style_prefix(&*quote_style);
        let apply_quote_style = |line: &str| -> String {
            if quote_prefix.is_empty() {
                return quote_style(line);
            }
            let reapplied = line.replace("\x1b[0m", &format!("\x1b[0m{quote_prefix}"));
            quote_style(&reapplied)
        };

        if width < 3 {
            for (index, child) in token.tokens.iter().enumerate() {
                let next_child = token.tokens.get(index + 1).map(|id| lexed.arena[*id].kind);
                lines.extend(self.render_token(lexed, *child, width, next_child, style));
            }
            return;
        }

        let quote_content_width = width - 2;
        let quote_inline = InlineStyle {
            apply: Rc::new(|text: &str| text.to_owned()),
            prefix: quote_prefix.clone(),
        };
        let mut quote_lines: Vec<String> = Vec::new();
        for (index, child) in token.tokens.iter().enumerate() {
            let next_child = token.tokens.get(index + 1).map(|id| lexed.arena[*id].kind);
            quote_lines.extend(self.render_token(
                lexed,
                *child,
                quote_content_width,
                next_child,
                Some(&quote_inline),
            ));
        }
        while quote_lines.last().is_some_and(String::is_empty) {
            quote_lines.pop();
        }
        for quote_line in quote_lines {
            let styled = apply_quote_style(&quote_line);
            for wrapped in wrap_text_with_ansi(&styled, quote_content_width as f64) {
                lines.push(format!("{}{wrapped}", (self.theme.quote_border)("│ ")));
            }
        }
        if has_following_block(next) {
            lines.push(String::new());
        }
    }

    fn render_inline_tokens(
        &self,
        lexed: &Lexed,
        ids: &[TokId],
        style: Option<&InlineStyle>,
    ) -> String {
        let default_style;
        let resolved = match style {
            Some(style) => style,
            None => {
                default_style = self.default_inline_style();
                &default_style
            }
        };
        let apply_text_with_newlines = |text: &str| -> String {
            text.split('\n')
                .map(|segment| (resolved.apply)(segment))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut result = String::new();
        let mut drop_leading_space = false;
        for (index, id) in ids.iter().enumerate() {
            let token = &lexed.arena[*id];
            let mut text_override: Option<String> = None;
            if drop_leading_space
                && token.kind == Kind::Text
                && token.tokens.is_empty()
                && token.text.starts_with([' ', '\t'])
            {
                text_override = Some(token.text.trim_start_matches([' ', '\t']).to_owned());
            }
            drop_leading_space = false;
            match token.kind {
                Kind::Latex => {
                    let rendered_text = if !token.pending && self.options.render_latex {
                        render_latex(&token.text, RenderLatexOptions::default())
                            .unwrap_or_else(|| token.raw.clone())
                    } else {
                        token.raw.clone()
                    };
                    result.push_str(&apply_text_with_newlines(&rendered_text));
                }
                Kind::Escape => {
                    let text = if self.options.preserve_backslash_escapes {
                        &token.raw
                    } else {
                        &token.text
                    };
                    result.push_str(&apply_text_with_newlines(text));
                }
                Kind::Text => {
                    if !token.tokens.is_empty() {
                        result.push_str(&self.render_inline_tokens(
                            lexed,
                            &token.tokens,
                            Some(resolved),
                        ));
                    } else {
                        let text = text_override.as_deref().unwrap_or(&token.text);
                        result.push_str(&apply_text_with_newlines(text));
                    }
                }
                Kind::Paragraph => {
                    result.push_str(&self.render_inline_tokens(
                        lexed,
                        &token.tokens,
                        Some(resolved),
                    ));
                }
                Kind::Strong => {
                    let content = self.render_inline_tokens(lexed, &token.tokens, Some(resolved));
                    result.push_str(&(self.theme.bold)(&content));
                    result.push_str(&resolved.prefix);
                }
                Kind::Em => {
                    let content = self.render_inline_tokens(lexed, &token.tokens, Some(resolved));
                    result.push_str(&(self.theme.italic)(&content));
                    result.push_str(&resolved.prefix);
                }
                Kind::Codespan => {
                    result.push_str(&(self.theme.code)(&token.text));
                    result.push_str(&resolved.prefix);
                }
                Kind::Link => {
                    let link_text = self.render_inline_tokens(lexed, &token.tokens, Some(resolved));
                    let styled_link = (self.theme.link)(&(self.theme.underline)(&link_text));
                    if self.hyperlinks_enabled() {
                        result.push_str(&hyperlink(&styled_link, &token.href));
                        result.push_str(&resolved.prefix);
                    } else {
                        let href_for_comparison =
                            token.href.strip_prefix("mailto:").unwrap_or(&token.href);
                        if token.text == token.href || token.text == href_for_comparison {
                            result.push_str(&styled_link);
                            result.push_str(&resolved.prefix);
                        } else {
                            result.push_str(&styled_link);
                            result.push_str(&(self.theme.link_url)(&format!(" ({})", token.href)));
                            result.push_str(&resolved.prefix);
                        }
                    }
                }
                Kind::Br => result.push('\n'),
                Kind::Del => {
                    let content = self.render_inline_tokens(lexed, &token.tokens, Some(resolved));
                    result.push_str(&(self.theme.strikethrough)(&content));
                    result.push_str(&resolved.prefix);
                }
                Kind::Html => {
                    if token.raw.starts_with("<!--") {
                        drop_leading_space =
                            index == 0 || lexed.arena[ids[index - 1]].raw.ends_with([' ', '\t']);
                    } else {
                        result.push_str(&apply_text_with_newlines(&token.raw));
                    }
                }
                Kind::Image => result.push_str(&apply_text_with_newlines(&token.text)),
                _ => {}
            }
        }
        while !resolved.prefix.is_empty() && result.ends_with(&resolved.prefix) {
            result.truncate(result.len() - resolved.prefix.len());
        }
        result
    }

    fn ordered_list_marker(&self, raw: &str) -> Option<String> {
        exec(js::regex!(r"^(?: {0,3})(\d{1,9}[.)])[ \t]+", ""), raw)
            .map(|found| format!("{} ", found.str(1)))
    }

    fn unordered_list_marker(&self, raw: &str) -> Option<String> {
        exec(
            js::regex!(r"^(?: {0,3})([-+*])(?:[ \t]+|(?=\r?\n|$))", ""),
            raw,
        )
        .map(|found| format!("{} ", found.str(1)))
    }

    fn render_list(
        &self,
        lexed: &Lexed,
        id: TokId,
        depth: usize,
        width: i64,
        style: Option<&InlineStyle>,
    ) -> Vec<String> {
        let token = &lexed.arena[id];
        let mut lines: Vec<String> = Vec::new();
        let indent = "    ".repeat(depth);
        let start_number = if token.ordered { token.start } else { 1 };
        for (index, item_id) in token.items.iter().enumerate() {
            let item = &lexed.arena[*item_id];
            let is_last = index == token.items.len() - 1;
            let number = start_number + index as i64;
            let bullet = if token.ordered {
                if self.options.preserve_ordered_list_markers {
                    self.ordered_list_marker(&item.raw)
                        .unwrap_or_else(|| format!("{number}. "))
                } else {
                    format!("{number}. ")
                }
            } else if self.options.preserve_ordered_list_markers {
                self.unordered_list_marker(&item.raw)
                    .unwrap_or_else(|| "- ".to_owned())
            } else {
                "- ".to_owned()
            };
            let task_marker = if item.task {
                format!("[{}] ", if item.checked { "x" } else { " " })
            } else {
                String::new()
            };
            let marker = format!("{bullet}{task_marker}");
            let first_prefix = format!(
                "{indent}{}{}",
                (self.theme.list_bullet)(&marker),
                style.map_or("", |style| style.prefix.as_str())
            );
            let continuation_prefix =
                format!("{indent}{}", spaces(visible_width(&marker) as usize));
            let item_width = (width - visible_width(&first_prefix) as i64).max(1);
            let mut rendered_any_line = false;

            for item_token in &item.tokens {
                if lexed.arena[*item_token].kind == Kind::List {
                    lines.extend(self.render_list(lexed, *item_token, depth + 1, width, style));
                    rendered_any_line = true;
                    continue;
                }
                for line in self.render_token(lexed, *item_token, item_width, None, style) {
                    for wrapped in wrap_text_with_ansi(&line, item_width as f64) {
                        let line_prefix = if rendered_any_line {
                            &continuation_prefix
                        } else {
                            &first_prefix
                        };
                        lines.push(format!("{line_prefix}{wrapped}"));
                        rendered_any_line = true;
                    }
                }
            }

            if !rendered_any_line {
                lines.push(first_prefix);
            }
            if token.loose && !is_last {
                lines.push(String::new());
            }
        }
        lines
    }

    fn longest_word_width(&self, text: &str, max_width: Option<i64>) -> i64 {
        static_split_whitespace(text)
            .map(|word| visible_width(word) as i64)
            .max()
            .map_or(0, |longest| {
                max_width.map_or(longest, |max| longest.min(max))
            })
    }

    fn wrap_cell_text(&self, text: &str, max_width: i64, style_prefix: &str) -> Vec<String> {
        let lines = wrap_text_with_ansi(text, max_width.max(1) as f64);
        let count = lines.len();
        lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let style_reset = if index + 1 < count {
                    "\x1b[22;23;24;25;27;28;29;39m"
                } else {
                    ""
                };
                format!("{line}{style_reset}{style_prefix}")
            })
            .collect()
    }

    fn render_table(
        &self,
        lexed: &Lexed,
        id: TokId,
        available_width: i64,
        next: Option<Kind>,
        style: Option<&InlineStyle>,
    ) -> Vec<String> {
        let token = &lexed.arena[id];
        let mut lines: Vec<String> = Vec::new();
        let num_cols = token.header.len();
        if num_cols == 0 {
            return lines;
        }
        let num_cols_i = num_cols as i64;
        let border_overhead = 3 * num_cols_i + 1;
        let available_for_cells = available_width - border_overhead;
        if available_for_cells < num_cols_i {
            let mut fallback = if token.raw.is_empty() {
                Vec::new()
            } else {
                wrap_text_with_ansi(&token.raw, available_width as f64)
            };
            if has_following_block(next) {
                fallback.push(String::new());
            }
            return fallback;
        }

        let max_unbroken_word_width = 30;
        let cell_text =
            |cell: TokId| self.render_inline_tokens(lexed, &lexed.arena[cell].tokens, style);

        let mut natural_widths: Vec<i64> = vec![0; num_cols];
        let mut min_word_widths: Vec<i64> = vec![0; num_cols];
        for (index, cell) in token.header.iter().enumerate() {
            let header_text = cell_text(*cell);
            natural_widths[index] = visible_width(&header_text) as i64;
            min_word_widths[index] = self
                .longest_word_width(&header_text, Some(max_unbroken_word_width))
                .max(1);
        }
        for row in &token.rows {
            for (index, cell) in row.iter().enumerate() {
                let text = cell_text(*cell);
                natural_widths[index] = natural_widths[index].max(visible_width(&text) as i64);
                min_word_widths[index] = min_word_widths[index]
                    .max(self.longest_word_width(&text, Some(max_unbroken_word_width)));
            }
        }

        let mut min_column_widths = min_word_widths.clone();
        let mut min_cells_width: i64 = min_column_widths.iter().sum();

        if min_cells_width > available_for_cells {
            min_column_widths = vec![1; num_cols];
            let remaining = available_for_cells - num_cols_i;
            if remaining > 0 {
                let total_weight: i64 =
                    min_word_widths.iter().map(|width| (width - 1).max(0)).sum();
                let growth: Vec<i64> = min_word_widths
                    .iter()
                    .map(|width| {
                        let weight = (width - 1).max(0);
                        if total_weight > 0 {
                            ((weight as f64 / total_weight as f64) * remaining as f64).floor()
                                as i64
                        } else {
                            0
                        }
                    })
                    .collect();
                for index in 0..num_cols {
                    min_column_widths[index] += growth[index];
                }
                let allocated: i64 = growth.iter().sum();
                let mut leftover = remaining - allocated;
                let mut index = 0;
                while leftover > 0 && index < num_cols {
                    min_column_widths[index] += 1;
                    leftover -= 1;
                    index += 1;
                }
            }
            min_cells_width = min_column_widths.iter().sum();
        }

        let total_natural_width: i64 = natural_widths.iter().sum::<i64>() + border_overhead;
        let mut column_widths: Vec<i64>;
        if total_natural_width <= available_width {
            column_widths = natural_widths
                .iter()
                .zip(&min_column_widths)
                .map(|(natural, min)| *natural.max(min))
                .collect();
        } else {
            let total_grow_potential: i64 = natural_widths
                .iter()
                .zip(&min_column_widths)
                .map(|(natural, min)| (natural - min).max(0))
                .sum();
            let extra_width = (available_for_cells - min_cells_width).max(0);
            column_widths = min_column_widths
                .iter()
                .enumerate()
                .map(|(index, min_width)| {
                    let natural = natural_widths[index];
                    let delta = (natural - min_width).max(0);
                    let grow = if total_grow_potential > 0 {
                        ((delta as f64 / total_grow_potential as f64) * extra_width as f64).floor()
                            as i64
                    } else {
                        0
                    };
                    min_width + grow
                })
                .collect();
            let allocated: i64 = column_widths.iter().sum();
            let mut remaining = available_for_cells - allocated;
            while remaining > 0 {
                let mut grew = false;
                let mut index = 0;
                while index < num_cols && remaining > 0 {
                    if column_widths[index] < natural_widths[index] {
                        column_widths[index] += 1;
                        remaining -= 1;
                        grew = true;
                    }
                    index += 1;
                }
                if !grew {
                    break;
                }
            }
        }

        let border = |widths: &[i64]| -> Vec<String> {
            widths
                .iter()
                .map(|width| "─".repeat((*width).max(0) as usize))
                .collect()
        };
        lines.push(format!("┌─{}─┐", border(&column_widths).join("─┬─")));

        let prefix = style.map_or("", |style| style.prefix.as_str());
        let header_cell_lines: Vec<Vec<String>> = token
            .header
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                self.wrap_cell_text(&cell_text(*cell), column_widths[index], prefix)
            })
            .collect();
        let header_line_count = header_cell_lines.iter().map(Vec::len).max().unwrap_or(0);
        for line_index in 0..header_line_count {
            let parts: Vec<String> = header_cell_lines
                .iter()
                .enumerate()
                .map(|(column, cell_lines)| {
                    let text = cell_lines.get(line_index).map_or("", String::as_str);
                    let padding =
                        (column_widths[column] - visible_width(text) as i64).max(0) as usize;
                    (self.theme.bold)(&format!("{text}{}", spaces(padding)))
                })
                .collect();
            lines.push(format!("│ {} │", parts.join(" │ ")));
        }

        let separator_line = format!("├─{}─┤", border(&column_widths).join("─┼─"));
        lines.push(separator_line.clone());

        for (row_index, row) in token.rows.iter().enumerate() {
            let row_cell_lines: Vec<Vec<String>> = row
                .iter()
                .enumerate()
                .map(|(index, cell)| {
                    self.wrap_cell_text(&cell_text(*cell), column_widths[index], prefix)
                })
                .collect();
            let row_line_count = row_cell_lines.iter().map(Vec::len).max().unwrap_or(0);
            for line_index in 0..row_line_count {
                let parts: Vec<String> = row_cell_lines
                    .iter()
                    .enumerate()
                    .map(|(column, cell_lines)| {
                        let text = cell_lines.get(line_index).map_or("", String::as_str);
                        let padding =
                            (column_widths[column] - visible_width(text) as i64).max(0) as usize;
                        format!("{text}{}", spaces(padding))
                    })
                    .collect();
                lines.push(format!("│ {} │", parts.join(" │ ")));
            }
            if row_index < token.rows.len() - 1 {
                lines.push(separator_line.clone());
            }
        }

        lines.push(format!("└─{}─┘", border(&column_widths).join("─┴─")));
        if has_following_block(next) {
            lines.push(String::new());
        }
        lines
    }
}

fn static_split_whitespace(text: &str) -> impl Iterator<Item = &str> {
    text.split(js::whitespace).filter(|word| !word.is_empty())
}

impl Component for Markdown {
    fn render(&mut self, width: i64) -> RenderedLines {
        if let (Some(lines), Some(cached_text), Some(cached_width)) =
            (&self.cached_lines, &self.cached_text, self.cached_width)
            && *cached_text == self.text
            && cached_width == width
        {
            return lines.clone();
        }

        let content_width = (width - self.padding_x as i64 * 2).max(1);
        let text = match &self.options.transform {
            Some(transform) => transform(&self.text, content_width as usize),
            None => self.text.clone(),
        };

        if trim(&text).is_empty() {
            self.blocks = None;
            let result = rendered(Vec::new());
            self.cached_text = Some(self.text.clone());
            self.cached_width = Some(width);
            self.cached_lines = Some(result.clone());
            return result;
        }

        let normalized = text.replace('\t', "   ");
        let lexed = match &self.cached_tokens {
            Some((source, lexed)) if *source == normalized => lexed.clone(),
            _ => {
                let lexed = Rc::new(parse(&normalized));
                self.cached_tokens = Some((normalized, lexed.clone()));
                lexed
            }
        };

        let reuse_blocks = !lexed.has_links;
        let previous_blocks = self.blocks.take();
        let mut blocks: HashMap<String, SharedBlock> = HashMap::new();
        let mut content_lines: Vec<String> = Vec::new();
        for (index, token) in lexed.tokens.iter().enumerate() {
            let next_kind = lexed.tokens.get(index + 1).map(|id| lexed.arena[*id].kind);
            let raw = &lexed.arena[*token].raw;
            let reused = if reuse_blocks {
                blocks.get(raw).cloned().or_else(|| {
                    previous_blocks
                        .as_ref()
                        .and_then(|previous| previous.get(raw).cloned())
                })
            } else {
                None
            };
            let block = reused.unwrap_or_else(|| {
                Rc::new(RefCell::new(RenderedBlock {
                    width: -1,
                    next_token_kind: next_kind,
                    lines: Vec::new(),
                    highlighted_code: HashMap::new(),
                }))
            });
            let stale = {
                let block = block.borrow();
                block.width != width || block.next_token_kind != next_kind
            };
            if stale {
                self.render_block(&lexed, &block, *token, next_kind, width, content_width);
            }
            if reuse_blocks {
                blocks.insert(raw.clone(), block.clone());
            }
            content_lines.extend(block.borrow().lines.iter().cloned());
        }
        self.blocks = Some(blocks);

        let bg = self
            .default_text_style
            .as_ref()
            .and_then(|style| style.bg_color.clone());
        let empty_line = spaces(width.max(0) as usize);
        let empty_lines: Vec<String> = (0..self.padding_y)
            .map(|_| match &bg {
                Some(bg) => apply_background_to_line(&empty_line, width as f64, |text| bg(text))
                    .unwrap_or_else(|_| empty_line.clone()),
                None => empty_line.clone(),
            })
            .collect();

        let mut result = empty_lines.clone();
        result.extend(content_lines);
        result.extend(empty_lines);

        let shared = rendered(result);
        self.cached_text = Some(self.text.clone());
        self.cached_width = Some(width);
        self.cached_lines = Some(shared.clone());
        if shared.is_empty() {
            return rendered(vec![String::new()]);
        }
        shared
    }

    fn invalidate(&mut self) {
        self.clear_render_cache();
        self.blocks = None;
        *self.default_style.borrow_mut() = None;
    }
}
