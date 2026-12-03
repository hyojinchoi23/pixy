use crate::tui::{
    Component, ComponentRef, MouseResponse, RenderedLines, TuiMouseEvent, TuiMouseEventResult,
    dispatch_mouse_event,
};

pub type MouseRegionHandler = Box<dyn FnMut(&TuiMouseEvent) -> Option<TuiMouseEventResult>>;

/// Adds mouse handling to an existing component without changing its rendering.
pub struct MouseRegion {
    child: ComponentRef,
    on_mouse: MouseRegionHandler,
}

impl MouseRegion {
    pub fn new(child: ComponentRef, on_mouse: MouseRegionHandler) -> Self {
        Self { child, on_mouse }
    }
}

impl Component for MouseRegion {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.child.borrow_mut().render(width)
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        match dispatch_mouse_event(&self.child, event) {
            Some(forwarded) => Some(MouseResponse::Dispatched(forwarded)),
            None => (self.on_mouse)(event).map(MouseResponse::Result),
        }
    }

    fn invalidate(&mut self) {
        self.child.borrow_mut().invalidate();
    }
}
