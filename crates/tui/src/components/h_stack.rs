use crate::layout_node::{LayoutNode, LayoutViewport, StackAlign, StackKind};
use crate::tui::{
    Component, ComponentRef, MouseResponse, RenderedLines, TuiMouseEvent, composite_tui_line,
    rendered,
};
use crate::utils::visible_width;

use super::stack::{
    Stack, StackChild, StackEntryOptions, allocate_stack_sizes, visible_stack_entries,
};

pub use super::stack::{StackEntry, StackOptions};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub struct HStack {
    stack: Stack,
}

impl HStack {
    pub fn new(children: Vec<StackChild>, options: StackOptions) -> Self {
        Self {
            stack: Stack::new(StackKind::HStack, children, options),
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

impl Component for HStack {
    fn render(&mut self, width: i64) -> RenderedLines {
        let safe_width = width.max(1);
        let viewport = LayoutViewport {
            width: safe_width,
            height: MAX_SAFE_INTEGER,
        };
        let entries = visible_stack_entries(&self.stack.entries, viewport);
        if entries.is_empty() {
            return rendered(Vec::new());
        }

        let intrinsic_widths: Vec<i64> = entries
            .iter()
            .map(|entry| {
                let lines = entry.component.borrow_mut().render(safe_width);
                lines
                    .iter()
                    .fold(0.0_f64, |max, line| max.max(visible_width(line))) as i64
            })
            .collect();
        let widths = allocate_stack_sizes(
            &entries,
            &intrinsic_widths,
            Some(safe_width),
            self.stack.gap,
        );
        let rendered_children: Vec<RenderedLines> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if widths[index] == 0 {
                    rendered(Vec::new())
                } else {
                    entry.component.borrow_mut().render(widths[index])
                }
            })
            .collect();
        let height = rendered_children
            .iter()
            .fold(0_i64, |max, lines| max.max(lines.len() as i64));
        let mut result = vec![String::new(); height as usize];
        let mut x = 0;
        for (index, lines) in rendered_children.iter().enumerate() {
            let child_width = widths[index];
            let line_count = lines.len() as i64;
            let offset = match self.stack.align {
                StackAlign::Center => (height - line_count).div_euclid(2),
                StackAlign::End => height - line_count,
                StackAlign::Stretch | StackAlign::Start => 0,
            };
            for (row, line) in lines.iter().enumerate() {
                let target = row as i64 + offset;
                if target < 0 || target >= result.len() as i64 {
                    continue;
                }
                let target = target as usize;
                result[target] =
                    composite_tui_line(&result[target], line, x, child_width, safe_width);
            }
            x += child_width + self.stack.gap;
        }
        rendered(result)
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
