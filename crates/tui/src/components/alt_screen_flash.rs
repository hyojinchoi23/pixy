use crate::clock::Clock;
use crate::layout_node::RenderCallback;
use crate::tui::{Component, RenderedLines, rendered};
use crate::utils::truncate_to_width;

const DEFAULT_DURATION_MS: f64 = 1000.0;

struct FlashEntry {
    id: u64,
    message: String,
    deadline: f64,
}

/// Transient messages composited by the alternate-screen renderer.
pub struct AltScreenFlashContainer {
    entries: Vec<FlashEntry>,
    next_id: u64,
    request_render: RenderCallback,
    clock: Clock,
}

impl AltScreenFlashContainer {
    pub fn new(request_render: RenderCallback, clock: Clock) -> Self {
        Self {
            entries: Vec::new(),
            next_id: 0,
            request_render,
            clock,
        }
    }

    pub fn flash(&mut self, message: &str, duration_ms: Option<f64>) {
        let id = self.next_id;
        self.next_id += 1;
        let duration = duration_ms.unwrap_or(DEFAULT_DURATION_MS).max(0.0);
        self.entries.push(FlashEntry {
            id,
            message: message.to_string(),
            deadline: (self.clock)() + duration,
        });
        (self.request_render)();
    }

    pub fn next_deadline(&self) -> Option<f64> {
        self.entries
            .iter()
            .map(|entry| entry.deadline)
            .min_by(f64::total_cmp)
    }

    pub fn poll(&mut self, now: f64) {
        let mut due: Vec<u64> = self
            .entries
            .iter()
            .filter(|entry| entry.deadline <= now)
            .map(|entry| entry.id)
            .collect();
        due.sort_unstable();
        for id in due {
            if let Some(index) = self.entries.iter().position(|entry| entry.id == id) {
                self.entries.remove(index);
                (self.request_render)();
            }
        }
    }

    pub fn dispose(&mut self) {
        self.entries.clear();
    }
}

impl Component for AltScreenFlashContainer {
    fn render(&mut self, width: i64) -> RenderedLines {
        rendered(
            self.entries
                .iter()
                .map(|entry| {
                    let message =
                        truncate_to_width(&format!(" {} ", entry.message), width as f64, "", false)
                            .unwrap_or_default();
                    format!("\x1b[7m{message}\x1b[27m")
                })
                .collect(),
        )
    }
}
