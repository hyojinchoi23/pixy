use std::rc::Rc;

pub use crate::layout::{allocate_stack_sizes, visible_stack_entries};
use crate::layout_node::{
    LayoutNode, LayoutViewport, StackAlign, StackBasis, StackKind, StackLayoutEntry,
    StackLayoutNode,
};
use crate::tui::{ComponentRef, Container, MouseResponse, TuiMouseEvent, same_component};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone, Default)]
pub struct StackEntryOptions {
    pub basis: Option<StackBasis>,
    pub grow: Option<i64>,
    pub shrink: Option<i64>,
    pub min_size: Option<i64>,
    pub max_size: Option<i64>,
    pub visible: Option<Rc<dyn Fn(LayoutViewport) -> bool>>,
}

#[derive(Clone)]
pub struct StackEntry {
    pub component: ComponentRef,
    pub options: StackEntryOptions,
}

#[derive(Clone)]
pub enum StackChild {
    Component(ComponentRef),
    Entry(StackEntry),
}

impl From<ComponentRef> for StackChild {
    fn from(component: ComponentRef) -> Self {
        Self::Component(component)
    }
}

impl From<StackEntry> for StackChild {
    fn from(entry: StackEntry) -> Self {
        Self::Entry(entry)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StackOptions {
    pub gap: Option<i64>,
    pub align: Option<StackAlign>,
}

fn normalize_size(value: Option<i64>, fallback: i64) -> i64 {
    value.map_or(fallback, |value| value.max(0))
}

pub(crate) struct Stack {
    container: Container,
    pub(crate) entries: Vec<StackLayoutEntry>,
    pub(crate) gap: i64,
    pub(crate) align: StackAlign,
    kind: StackKind,
}

impl Stack {
    pub(crate) fn new(kind: StackKind, children: Vec<StackChild>, options: StackOptions) -> Self {
        let mut stack = Self {
            container: Container::new(),
            entries: Vec::new(),
            gap: normalize_size(options.gap, 0),
            align: options.align.unwrap_or(StackAlign::Stretch),
            kind,
        };
        for child in children {
            match child {
                StackChild::Entry(entry) => stack.add_child(entry.component, entry.options),
                StackChild::Component(component) => {
                    stack.add_child(component, StackEntryOptions::default());
                }
            }
        }
        stack
    }

    pub(crate) fn add_child(&mut self, component: ComponentRef, options: StackEntryOptions) {
        self.container.add_child(Rc::clone(&component));
        self.entries.push(StackLayoutEntry {
            component,
            basis: options.basis,
            grow: options.grow.map(|grow| normalize_size(Some(grow), 0)),
            shrink: options.shrink.map(|shrink| normalize_size(Some(shrink), 1)),
            min_size: options
                .min_size
                .map(|min_size| normalize_size(Some(min_size), 0)),
            max_size: options
                .max_size
                .map(|max_size| normalize_size(Some(max_size), MAX_SAFE_INTEGER)),
            visible: options.visible,
        });
    }

    pub(crate) fn remove_child(&mut self, component: &ComponentRef) {
        self.container.remove_child(component);
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| same_component(&entry.component, component))
        {
            self.entries.remove(index);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.container.clear();
        self.entries.clear();
    }

    pub(crate) fn invalidate(&mut self) {
        self.container.invalidate_children();
    }

    pub(crate) fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.container
            .dispatch_mouse(event)
            .map(MouseResponse::Dispatched)
    }

    pub(crate) fn children(&self) -> Vec<ComponentRef> {
        self.container.children.clone()
    }

    pub(crate) fn layout_node(&self) -> LayoutNode {
        LayoutNode::Stack(StackLayoutNode {
            kind: self.kind,
            entries: self.entries.clone(),
            gap: self.gap,
            align: self.align,
        })
    }
}
