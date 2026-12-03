use crate::tui::{Component, RenderedLines, rendered};

pub struct Spacer {
    lines: i64,
}

impl Spacer {
    pub fn new(lines: i64) -> Self {
        Self { lines }
    }

    pub fn set_lines(&mut self, lines: i64) {
        self.lines = lines;
    }
}

impl Default for Spacer {
    fn default() -> Self {
        Self::new(1)
    }
}

impl Component for Spacer {
    fn render(&mut self, _width: i64) -> RenderedLines {
        rendered(vec![String::new(); self.lines.max(0) as usize])
    }
}
