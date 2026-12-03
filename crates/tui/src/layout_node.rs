//! Layout tree description a component can expose to the viewport layout.

use std::cell::RefCell;
use std::rc::Rc;

use crate::tui::ComponentRef;

pub type RenderCallback = Rc<dyn Fn()>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutViewport {
    pub width: i64,
    pub height: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackBasis {
    Fixed(i64),
    Auto,
}

#[derive(Clone)]
pub struct StackLayoutEntry {
    pub component: ComponentRef,
    pub basis: Option<StackBasis>,
    pub grow: Option<i64>,
    pub shrink: Option<i64>,
    pub min_size: Option<i64>,
    pub max_size: Option<i64>,
    pub visible: Option<Rc<dyn Fn(LayoutViewport) -> bool>>,
}

impl StackLayoutEntry {
    pub fn new(component: ComponentRef) -> Self {
        Self {
            component,
            basis: None,
            grow: None,
            shrink: None,
            min_size: None,
            max_size: None,
            visible: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackKind {
    VStack,
    HStack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackAlign {
    Stretch,
    Start,
    Center,
    End,
}

#[derive(Clone)]
pub struct StackLayoutNode {
    pub kind: StackKind,
    pub entries: Vec<StackLayoutEntry>,
    pub gap: i64,
    pub align: StackAlign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overscroll {
    Chain,
    Contain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbarMode {
    Hidden,
    Auto,
    Always,
}

/// State of a scroll container, shared between the component that owns it and the layout.
pub trait ScrollLayoutState {
    fn scroll_top(&self) -> i64;
    fn primary(&self) -> bool;
    fn overscroll(&self) -> Overscroll;
    fn viewport_height(&self) -> i64;
    fn content_width(&self, width: i64) -> i64;
    fn update_layout(
        &mut self,
        content_height: i64,
        viewport_height: i64,
        request_render: RenderCallback,
    );
    fn scrollbar(&self) -> ScrollbarMode;
    fn is_scrollbar_visible(&self) -> bool;
    fn is_scrollbar_active(&self) -> bool;
    fn scrollbar_track_style(&self, text: &str) -> String;
    fn scrollbar_thumb_style(&self, text: &str) -> String;
    fn follow_end(&self) -> bool;
    fn is_following_end(&self) -> bool;
    fn scroll_to(&mut self, scroll_top: i64, disable_follow: bool);
    fn scroll_by(&mut self, lines: i64) -> i64;
    fn scroll_to_start(&mut self);
    fn scroll_to_end(&mut self);
    fn set_scrollbar_active(&mut self, active: bool);
    fn timer_deadline(&self) -> Option<f64>;
    fn poll_timers(&mut self, now: f64);
}

pub type ScrollViewRef = Rc<RefCell<dyn ScrollLayoutState>>;

#[derive(Clone)]
pub struct ScrollLayoutNode {
    pub component: ComponentRef,
    pub state: ScrollViewRef,
}

#[derive(Clone)]
pub enum LayoutNode {
    Stack(StackLayoutNode),
    Scroll(ScrollLayoutNode),
}
