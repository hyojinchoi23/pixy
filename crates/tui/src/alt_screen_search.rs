//! Transcript search for the fullscreen renderer: match finding and the search box component.

use std::cell::RefCell;
use std::rc::Rc;

use crate::js;
use crate::keybindings::KeybindingsManager;
use crate::native_platform::Platform;
use crate::tui::{Component, RenderedLines, cell_width, rendered};
use crate::utils::{graphemes, strip_terminal_sequences, truncate_to_width, visible_width};

struct SearchSourceSpan {
    text_start: usize,
    text_end: usize,
    row: usize,
    start_col: i64,
    end_col: i64,
    linear_columns: bool,
}

struct SearchCorpus {
    text: String,
    spans: Vec<SearchSourceSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltScreenSearchSegment {
    pub row: usize,
    pub start_col: i64,
    pub end_col: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AltScreenSearchMatch {
    pub segments: Vec<AltScreenSearchSegment>,
}

fn is_printable_ascii(line: &str) -> bool {
    line.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

fn is_js_whitespace(text: &str) -> bool {
    !text.is_empty() && text.chars().all(js::whitespace)
}

fn build_search_corpus(lines: &[String]) -> SearchCorpus {
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut pending_separator = false;

    for (row, source) in lines.iter().enumerate() {
        let line = strip_terminal_sequences(source);
        let mut column: i64 = 0;

        if is_printable_ascii(&line) {
            let bytes = line.as_bytes();
            let mut index = 0;
            while index < bytes.len() {
                if bytes[index] == 0x20 {
                    if !text.is_empty() {
                        pending_separator = true;
                    }
                    column += 1;
                    index += 1;
                    continue;
                }
                let mut end = index + 1;
                while end < bytes.len() && bytes[end] != 0x20 {
                    end += 1;
                }
                if pending_separator {
                    text.push(' ');
                    pending_separator = false;
                }
                let piece = &line[index..end];
                spans.push(SearchSourceSpan {
                    text_start: text.len(),
                    text_end: text.len() + piece.len(),
                    row,
                    start_col: column,
                    end_col: column + piece.len() as i64,
                    linear_columns: true,
                });
                text.push_str(piece);
                column += piece.len() as i64;
                index = end;
            }
        } else {
            for grapheme in graphemes(&line) {
                let width = visible_width(grapheme) as i64;
                if is_js_whitespace(grapheme) {
                    if !text.is_empty() {
                        pending_separator = true;
                    }
                    column += width;
                    continue;
                }
                if pending_separator {
                    text.push(' ');
                    pending_separator = false;
                }
                spans.push(SearchSourceSpan {
                    text_start: text.len(),
                    text_end: text.len() + grapheme.len(),
                    row,
                    start_col: column,
                    end_col: column + width,
                    linear_columns: false,
                });
                text.push_str(grapheme);
                column += width;
            }
        }
        if !text.is_empty() {
            pending_separator = true;
        }
    }

    SearchCorpus { text, spans }
}

fn normalize_query(query: &str) -> String {
    let mut collapsed = String::new();
    let mut in_whitespace = false;
    for ch in query.chars() {
        if js::whitespace(ch) {
            if !in_whitespace {
                collapsed.push(' ');
            }
            in_whitespace = true;
        } else {
            collapsed.push(ch);
            in_whitespace = false;
        }
    }
    collapsed.trim_matches(js::whitespace).to_string()
}

fn escape_reg_exp(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if ".*+?^${}()|[]\\".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn find_search_corpus_matches(
    corpus: &SearchCorpus,
    normalized_query: &str,
) -> Vec<AltScreenSearchMatch> {
    if normalized_query.is_empty() {
        return Vec::new();
    }
    let Ok(expression) = regress::Regex::with_flags(&escape_reg_exp(normalized_query), "iu") else {
        return Vec::new();
    };
    let mut matches = Vec::new();
    let mut span_index = 0;

    for found in expression.find_iter(&corpus.text) {
        let range = found.range();
        let (start, end) = (range.start, range.end);
        while span_index < corpus.spans.len() && corpus.spans[span_index].text_end <= start {
            span_index += 1;
        }

        let mut segments: Vec<AltScreenSearchSegment> = Vec::new();
        for span in &corpus.spans[span_index..] {
            if span.text_start >= end {
                break;
            }
            if span.text_end <= start {
                continue;
            }
            let start_col = if span.linear_columns {
                span.start_col + (start.max(span.text_start) - span.text_start) as i64
            } else {
                span.start_col
            };
            let end_col = if span.linear_columns {
                span.start_col + (end.min(span.text_end) - span.text_start) as i64
            } else {
                span.end_col
            };
            match segments.last_mut() {
                Some(previous) if previous.row == span.row && start_col <= previous.end_col => {
                    previous.end_col = previous.end_col.max(end_col);
                }
                _ => segments.push(AltScreenSearchSegment {
                    row: span.row,
                    start_col,
                    end_col,
                }),
            }
        }
        while span_index < corpus.spans.len() && corpus.spans[span_index].text_end <= end {
            span_index += 1;
        }
        if !segments.is_empty() {
            matches.push(AltScreenSearchMatch { segments });
        }
    }

    matches
}

pub struct AltScreenSearchResult<'a> {
    pub matches: &'a [AltScreenSearchMatch],
    pub changed: bool,
}

/// Cache the searchable corpus and matches while rendered transcript lines remain unchanged.
#[derive(Default)]
pub struct AltScreenSearchIndex {
    source_lines: Option<Vec<String>>,
    corpus: Option<SearchCorpus>,
    normalized_query: Option<String>,
    matches: Vec<AltScreenSearchMatch>,
}

impl AltScreenSearchIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn search(&mut self, lines: &[String], query: &str) -> AltScreenSearchResult<'_> {
        let source_changed = self.source_lines.as_deref() != Some(lines);
        if source_changed || self.corpus.is_none() {
            self.source_lines = Some(lines.to_vec());
            self.corpus = Some(build_search_corpus(lines));
        }

        let normalized_query = normalize_query(query);
        let changed = source_changed || self.normalized_query.as_deref() != Some(&normalized_query);
        if changed {
            if let Some(corpus) = &self.corpus {
                self.matches = find_search_corpus_matches(corpus, &normalized_query);
            }
            self.normalized_query = Some(normalized_query);
        }
        AltScreenSearchResult {
            matches: &self.matches,
            changed,
        }
    }
}

pub fn find_alt_screen_search_matches(lines: &[String], query: &str) -> Vec<AltScreenSearchMatch> {
    let normalized_query = normalize_query(query);
    if normalized_query.is_empty() {
        return Vec::new();
    }
    find_search_corpus_matches(&build_search_corpus(lines), &normalized_query)
}

pub fn get_alt_screen_search_match_key(search_match: &AltScreenSearchMatch) -> String {
    match (search_match.segments.first(), search_match.segments.last()) {
        (Some(first), Some(last)) => format!(
            "{}:{}:{}:{}",
            first.row, first.start_col, last.row, last.end_col
        ),
        _ => String::new(),
    }
}

/// The single-line text input the search box wraps, configured by the caller with its prompt and placeholder.
pub trait SearchInput {
    fn get_value(&self) -> String;

    fn handle_input(&mut self, data: &str);

    fn render(&mut self, width: i64) -> Vec<String>;

    fn invalidate(&mut self);

    fn set_focused(&mut self, focused: bool);
}

pub type NavigationButtonStyle = Box<dyn Fn(&str, bool) -> String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationDirection {
    Previous,
    Next,
}

pub struct AltScreenSearchComponent {
    input: Box<dyn SearchInput>,
    on_query_change: Box<dyn FnMut(&str)>,
    navigation_button_style: NavigationButtonStyle,
    keybindings: Rc<RefCell<KeybindingsManager>>,
    platform: Platform,
    result_count: i64,
    result_index: i64,
    previous_button_start: i64,
    previous_button_end: i64,
    next_button_start: i64,
    next_button_end: i64,
    hovered_navigation_direction: Option<NavigationDirection>,
    focused: bool,
}

impl AltScreenSearchComponent {
    pub fn new(
        input: Box<dyn SearchInput>,
        on_query_change: Box<dyn FnMut(&str)>,
        navigation_button_style: Option<NavigationButtonStyle>,
        keybindings: Rc<RefCell<KeybindingsManager>>,
        platform: Platform,
    ) -> Self {
        Self {
            input,
            on_query_change,
            navigation_button_style: navigation_button_style
                .unwrap_or_else(|| Box::new(|text, _| text.to_string())),
            keybindings,
            platform,
            result_count: 0,
            result_index: -1,
            previous_button_start: -1,
            previous_button_end: -1,
            next_button_start: -1,
            next_button_end: -1,
            hovered_navigation_direction: None,
            focused: false,
        }
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn set_result(&mut self, index: i64, count: i64) {
        self.result_index = index;
        self.result_count = count;
    }

    pub fn get_navigation_direction_at(
        &self,
        row: i64,
        column: i64,
    ) -> Option<NavigationDirection> {
        if row != 2 {
            return None;
        }
        if column >= self.previous_button_start && column < self.previous_button_end {
            return Some(NavigationDirection::Previous);
        }
        if column >= self.next_button_start && column < self.next_button_end {
            return Some(NavigationDirection::Next);
        }
        None
    }

    pub fn set_hovered_navigation_direction(
        &mut self,
        direction: Option<NavigationDirection>,
    ) -> bool {
        if direction == self.hovered_navigation_direction {
            return false;
        }
        self.hovered_navigation_direction = direction;
        true
    }

    fn format_key(&self, key: Option<&String>) -> String {
        let Some(key) = key else {
            return "Unbound".to_string();
        };
        key.split('+')
            .map(|part| {
                if self.platform == Platform::Darwin && part.to_lowercase() == "alt" {
                    return "Option".to_string();
                }
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("+")
    }
}

fn truncate(text: &str, max_width: i64) -> String {
    truncate_to_width(text, max_width as f64, "", false).unwrap_or_default()
}

impl Component for AltScreenSearchComponent {
    fn handle_input(&mut self, data: &str) {
        let previous = self.input.get_value();
        self.input.handle_input(data);
        let query = self.input.get_value();
        if query != previous {
            (self.on_query_change)(&query);
        }
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn invalidate(&mut self) {
        self.input.invalidate();
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        self.input.set_focused(focused);
    }

    fn render(&mut self, width: i64) -> RenderedLines {
        let safe_width = width.max(1);
        let inner_width = (safe_width - 2).max(0);
        let (previous_key, next_key) = {
            let keybindings = self.keybindings.borrow();
            (
                self.format_key(keybindings.get_keys("tui.altScreen.searchPrevious").first()),
                self.format_key(keybindings.get_keys("tui.altScreen.searchNext").first()),
            )
        };
        let query = self.input.get_value();
        let result = if query.is_empty() {
            String::new()
        } else if self.result_count == 0 {
            "No matches".to_string()
        } else {
            format!("{}/{}", self.result_index + 1, self.result_count)
        };
        let result_space = (inner_width - 3).max(0);
        let visible_result = truncate(&result, result_space);
        let result_text = if visible_result.is_empty() {
            String::new()
        } else {
            format!("\x1b[2m {visible_result} \x1b[22m")
        };
        let input_width = (inner_width - cell_width(&result_text)).max(0);
        let first_input_line = self
            .input
            .render(input_width.max(1))
            .into_iter()
            .next()
            .unwrap_or_default();
        let input_line = truncate(&first_input_line, input_width);
        let input_padding = " ".repeat((input_width - cell_width(&input_line)).max(0) as usize);
        let content = format!("{input_line}{input_padding}{result_text}");

        let mut previous_button = format!("↑ {previous_key}");
        let mut next_button = format!("↓ {next_key}");
        let mut separator = " · ".to_string();
        let outer_gap_width = 1;
        let available_controls_width = (inner_width - outer_gap_width * 2 - 1).max(0);
        let mut controls_width =
            cell_width(&previous_button) + cell_width(&separator) + cell_width(&next_button);
        if controls_width > available_controls_width {
            previous_button = "↑".to_string();
            next_button = "↓".to_string();
            separator = " ".to_string();
            controls_width =
                cell_width(&previous_button) + cell_width(&separator) + cell_width(&next_button);
        }
        let show_buttons = controls_width <= available_controls_width;
        let rendered_buttons = if show_buttons {
            format!(
                "{}{}{}",
                (self.navigation_button_style)(
                    &previous_button,
                    self.hovered_navigation_direction == Some(NavigationDirection::Previous)
                ),
                separator,
                (self.navigation_button_style)(
                    &next_button,
                    self.hovered_navigation_direction == Some(NavigationDirection::Next)
                ),
            )
        } else {
            String::new()
        };
        let outer_gaps_width = if show_buttons { outer_gap_width * 2 } else { 0 };
        let right_rule_width =
            if !rendered_buttons.is_empty() && inner_width > controls_width + outer_gaps_width {
                1
            } else {
                0
            };
        let left_rule_width = (inner_width
            - if show_buttons { controls_width } else { 0 }
            - outer_gaps_width
            - right_rule_width)
            .max(0);
        let previous_start = 1 + left_rule_width + outer_gap_width;
        self.previous_button_start = if show_buttons { previous_start } else { -1 };
        self.previous_button_end = if show_buttons {
            previous_start + cell_width(&previous_button)
        } else {
            -1
        };
        self.next_button_start = if show_buttons {
            self.previous_button_end + cell_width(&separator)
        } else {
            -1
        };
        self.next_button_end = if show_buttons {
            self.next_button_start + cell_width(&next_button)
        } else {
            -1
        };

        if safe_width == 1 {
            return rendered(vec!["┌".to_string(), "│".to_string(), "└".to_string()]);
        }
        let gap = if rendered_buttons.is_empty() { "" } else { " " };
        rendered(vec![
            format!("┌{}┐", "─".repeat(inner_width as usize)),
            format!("│{content}│"),
            format!(
                "└{}{gap}{rendered_buttons}{gap}{}┘",
                "─".repeat(left_rule_width as usize),
                "─".repeat(right_rule_width as usize),
            ),
        ])
    }
}
