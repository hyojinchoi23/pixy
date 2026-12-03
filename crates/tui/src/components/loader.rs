use crate::clock::Clock;
use crate::layout_node::RenderCallback;
use crate::tui::{Component, RenderedLines, rendered};

use super::text::{StyleFn, Text};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoaderIndicatorOptions {
    /// Animation frames. Use an empty list to hide the indicator.
    pub frames: Option<Vec<String>>,
    /// Frame interval in milliseconds for animated indicators.
    pub interval_ms: Option<f64>,
}

const DEFAULT_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const DEFAULT_INTERVAL_MS: f64 = 80.0;

fn default_frames() -> Vec<String> {
    DEFAULT_FRAMES
        .iter()
        .map(|frame| (*frame).to_string())
        .collect()
}

/// Loader component that updates with an optional spinning animation.
pub struct Loader {
    text: Text,
    frames: Vec<String>,
    interval_ms: f64,
    current_frame: usize,
    next_frame_at: Option<f64>,
    request_render: Option<RenderCallback>,
    clock: Clock,
    render_indicator_verbatim: bool,
    spinner_color_fn: StyleFn,
    message_color_fn: StyleFn,
    message: String,
}

impl Loader {
    pub fn new(
        request_render: Option<RenderCallback>,
        clock: Clock,
        spinner_color_fn: StyleFn,
        message_color_fn: StyleFn,
        message: &str,
        indicator: Option<LoaderIndicatorOptions>,
    ) -> Self {
        let mut loader = Self {
            text: Text::new("", 1, 0, None),
            frames: default_frames(),
            interval_ms: DEFAULT_INTERVAL_MS,
            current_frame: 0,
            next_frame_at: None,
            request_render,
            clock,
            render_indicator_verbatim: false,
            spinner_color_fn,
            message_color_fn,
            message: message.to_string(),
        };
        loader.set_indicator(indicator);
        loader
    }

    pub fn start(&mut self) {
        self.update_display();
        self.restart_animation();
    }

    pub fn stop(&mut self) {
        self.next_frame_at = None;
    }

    pub fn set_message(&mut self, message: &str) {
        self.message = message.to_string();
        self.update_display();
    }

    pub fn set_indicator(&mut self, indicator: Option<LoaderIndicatorOptions>) {
        self.render_indicator_verbatim = indicator.is_some();
        self.frames = indicator
            .as_ref()
            .and_then(|indicator| indicator.frames.clone())
            .unwrap_or_else(default_frames);
        self.interval_ms = indicator
            .and_then(|indicator| indicator.interval_ms)
            .filter(|interval| *interval > 0.0)
            .unwrap_or(DEFAULT_INTERVAL_MS);
        self.current_frame = 0;
        self.start();
    }

    pub fn next_deadline(&self) -> Option<f64> {
        self.next_frame_at
    }

    pub fn poll(&mut self, now: f64) {
        if self.next_frame_at.is_some_and(|deadline| deadline <= now) {
            self.current_frame = (self.current_frame + 1) % self.frames.len();
            self.next_frame_at = Some(now + self.interval_ms);
            self.update_display();
        }
    }

    fn restart_animation(&mut self) {
        self.stop();
        if self.frames.len() <= 1 {
            return;
        }
        self.next_frame_at = Some((self.clock)() + self.interval_ms);
    }

    fn rendered_indicator(&self) -> String {
        let frame = self
            .frames
            .get(self.current_frame)
            .map_or("", String::as_str);
        if self.render_indicator_verbatim {
            frame.to_string()
        } else {
            (self.spinner_color_fn)(frame)
        }
    }

    fn update_display(&mut self) {
        let rendered_frame = self.rendered_indicator();
        let indicator = if rendered_frame.is_empty() {
            String::new()
        } else {
            format!("{rendered_frame} ")
        };
        let text = format!("{indicator}{}", (self.message_color_fn)(&self.message));
        self.text.set_text(&text);
        if let Some(request_render) = &self.request_render {
            request_render();
        }
    }
}

impl Component for Loader {
    fn render(&mut self, width: i64) -> RenderedLines {
        let mut lines = vec![String::new()];
        lines.extend(self.text.render(width).iter().cloned());
        rendered(lines)
    }

    fn invalidate(&mut self) {
        self.text.invalidate();
        self.update_display();
    }

    fn timer_deadline(&self) -> Option<f64> {
        self.next_deadline()
    }

    fn poll_timers(&mut self, now: f64) {
        self.poll(now);
    }
}
