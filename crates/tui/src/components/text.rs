use std::rc::Rc;

use crate::js;
use crate::tui::{Component, RenderedLines, rendered};
use crate::utils::{apply_background_to_line, visible_width, wrap_text_with_ansi};

pub type StyleFn = Rc<dyn Fn(&str) -> String>;

/// Text component - displays multi-line text with word wrapping
pub struct Text {
    text: String,
    padding_x: i64,
    padding_y: i64,
    custom_bg_fn: Option<StyleFn>,
    cached_text: Option<String>,
    cached_width: Option<i64>,
    cached_lines: Option<RenderedLines>,
}

impl Text {
    pub fn new(text: &str, padding_x: i64, padding_y: i64, custom_bg_fn: Option<StyleFn>) -> Self {
        Self {
            text: text.to_string(),
            padding_x,
            padding_y,
            custom_bg_fn,
            cached_text: None,
            cached_width: None,
            cached_lines: None,
        }
    }

    pub fn set_text(&mut self, text: &str) {
        if text == self.text {
            return;
        }
        self.text = text.to_string();
        self.invalidate_cache();
    }

    pub fn set_custom_bg_fn(&mut self, custom_bg_fn: Option<StyleFn>) {
        self.custom_bg_fn = custom_bg_fn;
        self.invalidate_cache();
    }

    pub fn set_padding_x(&mut self, padding_x: i64) {
        self.padding_x = padding_x;
        self.invalidate_cache();
    }

    fn invalidate_cache(&mut self) {
        self.cached_text = None;
        self.cached_width = None;
        self.cached_lines = None;
    }

    fn background_line(&self, line: &str, width: i64) -> String {
        match &self.custom_bg_fn {
            Some(background) => {
                apply_background_to_line(line, width as f64, |padded| background(padded))
                    .unwrap_or_default()
            }
            None => {
                let padding_needed = (width as f64 - visible_width(line)).max(0.0);
                format!("{line}{}", " ".repeat(padding_needed as usize))
            }
        }
    }
}

impl Component for Text {
    fn render(&mut self, width: i64) -> RenderedLines {
        if let Some(lines) = &self.cached_lines
            && self.cached_text.as_deref() == Some(self.text.as_str())
            && self.cached_width == Some(width)
        {
            return Rc::clone(lines);
        }

        if self.text.chars().all(js::whitespace) {
            let result = rendered(Vec::new());
            self.cached_text = Some(self.text.clone());
            self.cached_width = Some(width);
            self.cached_lines = Some(Rc::clone(&result));
            return result;
        }

        let normalized_text = self.text.replace('\t', "   ");
        let padding_x = self.padding_x.min(0.max((width - 1).div_euclid(2)));
        let content_width = 1.max(width - padding_x * 2);
        let wrapped_lines = wrap_text_with_ansi(&normalized_text, content_width as f64);

        let margin = " ".repeat(padding_x.max(0) as usize);
        let content_lines: Vec<String> = wrapped_lines
            .iter()
            .map(|line| self.background_line(&format!("{margin}{line}{margin}"), width))
            .collect();

        let empty_line = " ".repeat(width.max(0) as usize);
        let empty_lines: Vec<String> = (0..self.padding_y.max(0))
            .map(|_| match &self.custom_bg_fn {
                Some(_) => self.background_line(&empty_line, width),
                None => empty_line.clone(),
            })
            .collect();

        let mut result = empty_lines.clone();
        result.extend(content_lines);
        result.extend(empty_lines);
        let result = rendered(result);

        self.cached_text = Some(self.text.clone());
        self.cached_width = Some(width);
        self.cached_lines = Some(Rc::clone(&result));

        if result.is_empty() {
            rendered(vec![String::new()])
        } else {
            result
        }
    }

    fn invalidate(&mut self) {
        self.invalidate_cache();
    }
}
