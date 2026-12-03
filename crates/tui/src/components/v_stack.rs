use crate::layout_node::{LayoutNode, LayoutViewport, StackKind};
use crate::tui::{Component, ComponentRef, MouseResponse, RenderedLines, TuiMouseEvent, rendered};

use super::stack::{
    Stack, StackChild, StackEntryOptions, allocate_stack_sizes, visible_stack_entries,
};

pub use super::stack::{StackEntry, StackOptions};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub struct VStack {
    stack: Stack,
}

impl VStack {
    pub fn new(children: Vec<StackChild>, options: StackOptions) -> Self {
        Self {
            stack: Stack::new(StackKind::VStack, children, options),
        }
    }

    pub fn add_child(&mut self, component: ComponentRef, options: StackEntryOptions) {
        self.stack.add_child(component, options);
    }

    pub fn remove_child(&mut self, component: &ComponentRef) {
        self.stack.remove_child(component);
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }
}

impl Component for VStack {
    fn render(&mut self, width: i64) -> RenderedLines {
        let viewport = LayoutViewport {
            width: width.max(1),
            height: MAX_SAFE_INTEGER,
        };
        let entries = visible_stack_entries(&self.stack.entries, viewport);
        let rendered_children: Vec<RenderedLines> = entries
            .iter()
            .map(|entry| entry.component.borrow_mut().render(viewport.width))
            .collect();
        let heights: Vec<i64> = rendered_children
            .iter()
            .map(|lines| lines.len() as i64)
            .collect();
        let sizes = allocate_stack_sizes(&entries, &heights, None, self.stack.gap);
        let mut lines = Vec::new();
        for (index, child_lines) in rendered_children.iter().enumerate() {
            if index > 0 {
                for _ in 0..self.stack.gap {
                    lines.push(String::new());
                }
            }
            let size = sizes[index].max(0) as usize;
            let taken = child_lines.len().min(size);
            lines.extend(child_lines[..taken].iter().cloned());
            for _ in taken..size {
                lines.push(String::new());
            }
        }
        rendered(lines)
    }

    fn invalidate(&mut self) {
        self.stack.invalidate();
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.stack.handle_mouse(event)
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.stack.children()
    }

    fn uses_container_mouse_dispatch(&self) -> bool {
        true
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        Some(self.stack.layout_node())
    }
}
