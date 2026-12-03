use std::rc::Rc;

use crate::tui::{
    ChildLines, Component, ComponentRef, MouseResponse, RenderedLines, TuiMouseEvent,
    dispatch_mouse_to_child_lines, render_child_lines, rendered, same_component,
};
use crate::utils::visible_width;

use super::text::StyleFn;

struct RenderCache {
    child_lines: RenderedLines,
    width: i64,
    bg_sample: Option<String>,
    lines: RenderedLines,
}

/// Box component - a container that applies padding and background to all children
pub struct Box {
    children: Vec<ComponentRef>,
    padding_x: i64,
    padding_y: i64,
    bg_fn: Option<StyleFn>,
    cache: Option<RenderCache>,
    child_lines: Option<Rc<ChildLines>>,
}

impl Box {
    pub fn new(padding_x: i64, padding_y: i64, bg_fn: Option<StyleFn>) -> Self {
        Self {
            children: Vec::new(),
            padding_x,
            padding_y,
            bg_fn,
            cache: None,
            child_lines: None,
        }
    }

    pub fn add_child(&mut self, component: ComponentRef) {
        self.children.push(component);
        self.invalidate_cache();
    }

    pub fn remove_child(&mut self, component: &ComponentRef) {
        if let Some(index) = self
            .children
            .iter()
            .position(|child| same_component(child, component))
        {
            self.children.remove(index);
            self.invalidate_cache();
        }
    }

    pub fn clear(&mut self) {
        self.children = Vec::new();
        self.invalidate_cache();
    }

    pub fn set_bg_fn(&mut self, bg_fn: Option<StyleFn>) {
        self.bg_fn = bg_fn;
    }

    pub fn set_padding_x(&mut self, padding_x: i64) {
        self.padding_x = padding_x;
        self.invalidate_cache();
    }

    fn invalidate_cache(&mut self) {
        self.cache = None;
        self.child_lines = None;
    }

    fn apply_bg(&self, line: &str, width: i64) -> String {
        let padding_needed = (width as f64 - visible_width(line)).max(0.0);
        let padded = format!("{line}{}", " ".repeat(padding_needed as usize));
        match &self.bg_fn {
            Some(bg_fn) => bg_fn(&padded),
            None => padded,
        }
    }
}

impl Component for Box {
    fn render(&mut self, width: i64) -> RenderedLines {
        if self.children.is_empty() {
            return rendered(Vec::new());
        }

        let content_width = 1.max(width - self.padding_x * 2);
        let left_pad = " ".repeat(self.padding_x.max(0) as usize);

        let child_lines =
            render_child_lines(&self.children, content_width, self.child_lines.as_ref());
        self.child_lines = Some(Rc::clone(&child_lines));
        let child_lines = Rc::clone(&child_lines.lines);

        if child_lines.is_empty() {
            return rendered(Vec::new());
        }

        let bg_sample = self.bg_fn.as_ref().map(|bg_fn| bg_fn("test"));

        if let Some(cache) = &self.cache
            && Rc::ptr_eq(&cache.child_lines, &child_lines)
            && cache.width == width
            && cache.bg_sample == bg_sample
        {
            return Rc::clone(&cache.lines);
        }

        let mut result = Vec::new();
        for _ in 0..self.padding_y.max(0) {
            result.push(self.apply_bg("", width));
        }
        for line in child_lines.iter() {
            result.push(self.apply_bg(&format!("{left_pad}{line}"), width));
        }
        for _ in 0..self.padding_y.max(0) {
            result.push(self.apply_bg("", width));
        }

        let result = rendered(result);
        self.cache = Some(RenderCache {
            child_lines,
            width,
            bg_sample,
            lines: Rc::clone(&result),
        });
        result
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        let content_width = 1.max(event.width - self.padding_x * 2);
        let content_y = event.y - self.padding_y;
        let content_x = event.x - self.padding_x;
        if content_y < 0 || content_x < 0 || content_x >= content_width {
            return None;
        }

        let layout = match &self.child_lines {
            Some(lines) if lines.width == content_width => Rc::clone(lines),
            _ => render_child_lines(&self.children, content_width, None),
        };
        dispatch_mouse_to_child_lines(
            &layout,
            &TuiMouseEvent {
                x: content_x,
                y: content_y,
                width: content_width,
                ..event.clone()
            },
        )
        .map(MouseResponse::Dispatched)
    }

    fn invalidate(&mut self) {
        self.invalidate_cache();
        for child in &self.children {
            child.borrow_mut().invalidate();
        }
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.children.clone()
    }
}
