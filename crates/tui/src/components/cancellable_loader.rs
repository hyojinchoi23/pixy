use std::cell::Cell;
use std::rc::Rc;

use crate::clock::Clock;
use crate::key_context::SharedKeyContext;
use crate::layout_node::RenderCallback;
use crate::tui::{Component, RenderedLines};

use super::loader::{Loader, LoaderIndicatorOptions};
use super::text::StyleFn;

/// Reports whether the loader was aborted. Clones observe the same flag.
#[derive(Clone, Debug, Default)]
pub struct AbortSignal(Rc<Cell<bool>>);

impl AbortSignal {
    pub fn aborted(&self) -> bool {
        self.0.get()
    }
}

/// Loader that can be cancelled with Escape.
/// Extends Loader with an [`AbortSignal`] for cancelling async operations.
pub struct CancellableLoader {
    loader: Loader,
    signal: AbortSignal,
    keys: SharedKeyContext,
    /// Called when user presses Escape
    pub on_abort: Option<Box<dyn FnMut()>>,
}

impl CancellableLoader {
    pub fn new(
        keys: SharedKeyContext,
        request_render: Option<RenderCallback>,
        clock: Clock,
        spinner_color_fn: StyleFn,
        message_color_fn: StyleFn,
        message: &str,
        indicator: Option<LoaderIndicatorOptions>,
    ) -> Self {
        Self {
            loader: Loader::new(
                request_render,
                clock,
                spinner_color_fn,
                message_color_fn,
                message,
                indicator,
            ),
            signal: AbortSignal::default(),
            keys,
            on_abort: None,
        }
    }

    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }

    pub fn aborted(&self) -> bool {
        self.signal.aborted()
    }

    pub fn loader(&mut self) -> &mut Loader {
        &mut self.loader
    }

    pub fn dispose(&mut self) {
        self.loader.stop();
    }
}

impl Component for CancellableLoader {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.loader.render(width)
    }

    fn handle_input(&mut self, data: &str) {
        if self.keys.matches(data, "tui.select.cancel") {
            self.signal.0.set(true);
            if let Some(on_abort) = &mut self.on_abort {
                on_abort();
            }
        }
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn invalidate(&mut self) {
        self.loader.invalidate();
    }

    fn timer_deadline(&self) -> Option<f64> {
        self.loader.next_deadline()
    }

    fn poll_timers(&mut self, now: f64) {
        self.loader.poll(now);
    }
}
