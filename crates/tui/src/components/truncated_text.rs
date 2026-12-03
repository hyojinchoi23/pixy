use crate::tui::{Component, RenderedLines, rendered};
use crate::utils::{truncate_to_width, visible_width};

/// Text component that truncates to fit viewport width
pub struct TruncatedText {
    text: String,
    padding_x: i64,
    padding_y: i64,
}

impl TruncatedText {
    pub fn new(text: &str, padding_x: i64, padding_y: i64) -> Self {
        Self {
            text: text.to_string(),
            padding_x,
            padding_y,
        }
    }
}

impl Component for TruncatedText {
    fn render(&mut self, width: i64) -> RenderedLines {
        let mut result = Vec::new();
        let empty_line = " ".repeat(width.max(0) as usize);
        for _ in 0..self.padding_y.max(0) {
            result.push(empty_line.clone());
        }

        let available_width = 1.max(width - self.padding_x * 2);
        let single_line_text = match self.text.find('\n') {
            Some(index) => &self.text[..index],
            None => self.text.as_str(),
        };
        let display_text =
            truncate_to_width(single_line_text, available_width as f64, "...", false)
                .unwrap_or_default();

        let padding = " ".repeat(self.padding_x.max(0) as usize);
        let line_with_padding = format!("{padding}{display_text}{padding}");
        let padding_needed = (width as f64 - visible_width(&line_with_padding)).max(0.0);
        result.push(format!(
            "{line_with_padding}{}",
            " ".repeat(padding_needed as usize)
        ));

        for _ in 0..self.padding_y.max(0) {
            result.push(empty_line.clone());
        }
        rendered(result)
    }
}
