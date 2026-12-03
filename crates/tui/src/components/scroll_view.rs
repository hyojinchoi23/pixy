use std::cell::RefCell;
use std::rc::Rc;

use crate::clock::{Clock, zero_clock};
use crate::layout_node::{
    LayoutNode, Overscroll, RenderCallback, ScrollLayoutNode, ScrollLayoutState, ScrollViewRef,
    ScrollbarMode,
};
use crate::tui::{
    Component, ComponentRef, Container, MouseResponse, RenderedLines, TuiMouseEvent, rendered,
};

use super::text::StyleFn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollViewFollow {
    None,
    End,
}

#[derive(Clone, Default)]
pub struct ScrollViewOptions {
    pub follow: Option<ScrollViewFollow>,
    pub primary: Option<bool>,
    pub overscroll: Option<Overscroll>,
    pub scrollbar: Option<ScrollbarMode>,
    pub scrollbar_track_style: Option<StyleFn>,
    pub scrollbar_thumb_style: Option<StyleFn>,
    pub scrollbar_hide_delay_ms: Option<f64>,
    pub clock: Option<Clock>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollViewScrollToOptions {
    /// Keep follow-end disabled even when the target is the current content end.
    pub disable_follow: bool,
}

/// Scroll position and scrollbar state shared between a [`ScrollView`] and the viewport layout.
pub struct ScrollViewState {
    follow_end: bool,
    primary: bool,
    overscroll: Overscroll,
    scrollbar_track_style: StyleFn,
    scrollbar_thumb_style: StyleFn,
    current_scrollbar: ScrollbarMode,
    scrollbar_hide_delay_ms: f64,
    current_scroll_top: i64,
    content_height: i64,
    current_viewport_height: i64,
    following_end: bool,
    follow_suppressed_at_end: bool,
    request_render: Option<RenderCallback>,
    transient_scrollbar_visible: bool,
    scrollbar_active: bool,
    scrollbar_hide_deadline: Option<f64>,
    clock: Clock,
}

impl ScrollViewState {
    pub fn new(options: ScrollViewOptions) -> Self {
        let follow_end = options.follow.unwrap_or(ScrollViewFollow::None) == ScrollViewFollow::End;
        Self {
            follow_end,
            primary: options.primary.unwrap_or(false),
            overscroll: options.overscroll.unwrap_or(Overscroll::Chain),
            scrollbar_track_style: options
                .scrollbar_track_style
                .unwrap_or_else(|| Rc::new(|text| format!("\x1b[90m{text}\x1b[39m"))),
            scrollbar_thumb_style: options
                .scrollbar_thumb_style
                .unwrap_or_else(|| Rc::new(|text| format!("\x1b[37m{text}\x1b[39m"))),
            current_scrollbar: options.scrollbar.unwrap_or(ScrollbarMode::Hidden),
            scrollbar_hide_delay_ms: options
                .scrollbar_hide_delay_ms
                .map_or(1000.0, |delay| delay.floor().max(0.0)),
            current_scroll_top: 0,
            content_height: 0,
            current_viewport_height: 0,
            following_end: follow_end,
            follow_suppressed_at_end: false,
            request_render: None,
            transient_scrollbar_visible: false,
            scrollbar_active: false,
            scrollbar_hide_deadline: None,
            clock: options.clock.unwrap_or_else(zero_clock),
        }
    }

    pub fn follow_end(&self) -> bool {
        self.follow_end
    }

    pub fn scroll_top(&self) -> i64 {
        self.current_scroll_top
    }

    pub fn is_following_end(&self) -> bool {
        self.following_end
    }

    pub fn viewport_height(&self) -> i64 {
        self.current_viewport_height
    }

    pub fn scrollbar(&self) -> ScrollbarMode {
        self.current_scrollbar
    }

    pub fn is_scrollbar_visible(&self) -> bool {
        match self.current_scrollbar {
            ScrollbarMode::Always => self.current_viewport_height > 0,
            ScrollbarMode::Auto => {
                self.content_height > self.current_viewport_height
                    && self.transient_scrollbar_visible
            }
            ScrollbarMode::Hidden => false,
        }
    }

    pub fn is_scrollbar_active(&self) -> bool {
        self.scrollbar_active
    }

    pub fn set_scrollbar(&mut self, scrollbar: ScrollbarMode) {
        if scrollbar == self.current_scrollbar {
            return;
        }
        self.current_scrollbar = scrollbar;
        if scrollbar != ScrollbarMode::Auto {
            self.hide_transient_scrollbar();
        } else if self.scrollbar_active {
            self.mark_scrollbar_activity();
        }
        self.request_render();
    }

    pub fn get_content_width(&self, width: i64) -> i64 {
        if self.current_scrollbar == ScrollbarMode::Always && width > 1 {
            width - 1
        } else {
            width
        }
    }

    pub fn set_scrollbar_active(&mut self, active: bool) {
        if active == self.scrollbar_active {
            return;
        }
        self.scrollbar_active = active;
        self.mark_scrollbar_activity();
        self.request_render();
    }

    pub fn scroll_to(&mut self, scroll_top: i64, options: ScrollViewScrollToOptions) {
        let max_scroll_top = 0.max(self.content_height - self.current_viewport_height);
        let next = 0.max(max_scroll_top.min(scroll_top));
        let next_follow_suppressed_at_end = options.disable_follow && next == max_scroll_top;
        let next_following_end =
            !next_follow_suppressed_at_end && self.follow_end && next == max_scroll_top;
        if next == self.current_scroll_top
            && next_following_end == self.following_end
            && next_follow_suppressed_at_end == self.follow_suppressed_at_end
        {
            return;
        }
        let moved = next != self.current_scroll_top;
        self.current_scroll_top = next;
        self.following_end = next_following_end;
        self.follow_suppressed_at_end = next_follow_suppressed_at_end;
        if moved {
            self.mark_scrollbar_activity();
        }
        self.request_render();
    }

    pub fn scroll_by(&mut self, lines: i64) -> i64 {
        if lines == 0 {
            return 0;
        }
        let max_scroll_top = 0.max(self.content_height - self.current_viewport_height);
        let start = if self.following_end {
            max_scroll_top
        } else {
            self.current_scroll_top
        };
        let next = 0.max(max_scroll_top.min(start + lines));
        let moved = next - start;
        let was_following_end = self.following_end;
        self.current_scroll_top = next;
        self.following_end = self.follow_end && next == max_scroll_top;
        self.follow_suppressed_at_end = false;
        if moved != 0 {
            self.mark_scrollbar_activity();
        }
        if moved != 0 || self.following_end != was_following_end {
            self.request_render();
        }
        lines - moved
    }

    pub fn scroll_to_start(&mut self) {
        let fits = self.content_height <= self.current_viewport_height;
        let changed =
            self.current_scroll_top != 0 || self.following_end != (self.follow_end && fits);
        self.current_scroll_top = 0;
        self.following_end = self.follow_end && fits;
        self.follow_suppressed_at_end = false;
        if changed {
            self.mark_scrollbar_activity();
            self.request_render();
        }
    }

    pub fn scroll_to_end(&mut self) {
        let next = 0.max(self.content_height - self.current_viewport_height);
        let changed = self.current_scroll_top != next || self.following_end != self.follow_end;
        self.current_scroll_top = next;
        self.following_end = self.follow_end;
        self.follow_suppressed_at_end = false;
        if changed {
            self.mark_scrollbar_activity();
            self.request_render();
        }
    }

    pub fn next_deadline(&self) -> Option<f64> {
        self.scrollbar_hide_deadline
    }

    pub fn poll(&mut self, now: f64) {
        if self
            .scrollbar_hide_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.scrollbar_hide_deadline = None;
            self.transient_scrollbar_visible = false;
            self.request_render();
        }
    }

    fn request_render(&self) {
        if let Some(request_render) = &self.request_render {
            request_render();
        }
    }

    fn mark_scrollbar_activity(&mut self) {
        if self.current_scrollbar != ScrollbarMode::Auto
            || self.content_height <= self.current_viewport_height
        {
            return;
        }
        self.transient_scrollbar_visible = true;
        self.scrollbar_hide_deadline = None;
        if self.scrollbar_active {
            return;
        }
        self.scrollbar_hide_deadline = Some((self.clock)() + self.scrollbar_hide_delay_ms);
    }

    fn hide_transient_scrollbar(&mut self) {
        self.transient_scrollbar_visible = false;
        self.scrollbar_hide_deadline = None;
    }
}

impl ScrollLayoutState for ScrollViewState {
    fn scroll_top(&self) -> i64 {
        ScrollViewState::scroll_top(self)
    }

    fn primary(&self) -> bool {
        self.primary
    }

    fn overscroll(&self) -> Overscroll {
        self.overscroll
    }

    fn viewport_height(&self) -> i64 {
        ScrollViewState::viewport_height(self)
    }

    fn content_width(&self, width: i64) -> i64 {
        self.get_content_width(width)
    }

    fn update_layout(
        &mut self,
        content_height: i64,
        viewport_height: i64,
        request_render: RenderCallback,
    ) {
        self.content_height = content_height.max(0);
        self.current_viewport_height = viewport_height.max(0);
        self.request_render = Some(request_render);
        let max_scroll_top = 0.max(self.content_height - self.current_viewport_height);
        if self.following_end {
            self.current_scroll_top = max_scroll_top;
        } else {
            self.current_scroll_top = 0.max(self.current_scroll_top.min(max_scroll_top));
        }
        if self.current_scroll_top < max_scroll_top {
            self.follow_suppressed_at_end = false;
        }
        if self.follow_end
            && self.current_scroll_top == max_scroll_top
            && !self.follow_suppressed_at_end
        {
            self.following_end = true;
        }
        if self.content_height <= self.current_viewport_height {
            self.hide_transient_scrollbar();
        }
    }

    fn scrollbar(&self) -> ScrollbarMode {
        ScrollViewState::scrollbar(self)
    }

    fn is_scrollbar_visible(&self) -> bool {
        ScrollViewState::is_scrollbar_visible(self)
    }

    fn is_scrollbar_active(&self) -> bool {
        ScrollViewState::is_scrollbar_active(self)
    }

    fn scrollbar_track_style(&self, text: &str) -> String {
        (self.scrollbar_track_style)(text)
    }

    fn scrollbar_thumb_style(&self, text: &str) -> String {
        (self.scrollbar_thumb_style)(text)
    }

    fn follow_end(&self) -> bool {
        ScrollViewState::follow_end(self)
    }

    fn is_following_end(&self) -> bool {
        ScrollViewState::is_following_end(self)
    }

    fn scroll_to(&mut self, scroll_top: i64, disable_follow: bool) {
        ScrollViewState::scroll_to(
            self,
            scroll_top,
            ScrollViewScrollToOptions { disable_follow },
        );
    }

    fn scroll_by(&mut self, lines: i64) -> i64 {
        ScrollViewState::scroll_by(self, lines)
    }

    fn scroll_to_start(&mut self) {
        ScrollViewState::scroll_to_start(self);
    }

    fn scroll_to_end(&mut self) {
        ScrollViewState::scroll_to_end(self);
    }

    fn set_scrollbar_active(&mut self, active: bool) {
        ScrollViewState::set_scrollbar_active(self, active);
    }

    fn timer_deadline(&self) -> Option<f64> {
        ScrollViewState::next_deadline(self)
    }

    fn poll_timers(&mut self, now: f64) {
        ScrollViewState::poll(self, now);
    }
}

/// A viewport onto one child, with scroll state the viewport layout drives.
pub struct ScrollView {
    container: Container,
    child: ComponentRef,
    state: Rc<RefCell<ScrollViewState>>,
}

impl ScrollView {
    pub fn new(component: ComponentRef, options: ScrollViewOptions) -> Self {
        let mut container = Container::new();
        container.add_child(Rc::clone(&component));
        Self {
            container,
            child: component,
            state: Rc::new(RefCell::new(ScrollViewState::new(options))),
        }
    }

    pub fn state(&self) -> Rc<RefCell<ScrollViewState>> {
        Rc::clone(&self.state)
    }

    pub fn scroll_top(&self) -> i64 {
        self.state.borrow().scroll_top()
    }

    pub fn is_following_end(&self) -> bool {
        self.state.borrow().is_following_end()
    }

    pub fn viewport_height(&self) -> i64 {
        self.state.borrow().viewport_height()
    }

    pub fn scrollbar(&self) -> ScrollbarMode {
        self.state.borrow().scrollbar()
    }

    pub fn is_scrollbar_visible(&self) -> bool {
        self.state.borrow().is_scrollbar_visible()
    }

    pub fn is_scrollbar_active(&self) -> bool {
        self.state.borrow().is_scrollbar_active()
    }

    pub fn set_scrollbar(&self, scrollbar: ScrollbarMode) {
        self.state.borrow_mut().set_scrollbar(scrollbar);
    }

    pub fn set_scrollbar_active(&self, active: bool) {
        self.state.borrow_mut().set_scrollbar_active(active);
    }

    pub fn get_content_width(&self, width: i64) -> i64 {
        self.state.borrow().get_content_width(width)
    }

    pub fn scroll_to(&self, scroll_top: i64, options: ScrollViewScrollToOptions) {
        self.state.borrow_mut().scroll_to(scroll_top, options);
    }

    pub fn scroll_by(&self, lines: i64) -> i64 {
        self.state.borrow_mut().scroll_by(lines)
    }

    pub fn scroll_to_start(&self) {
        self.state.borrow_mut().scroll_to_start();
    }

    pub fn scroll_to_end(&self) {
        self.state.borrow_mut().scroll_to_end();
    }

    pub fn next_deadline(&self) -> Option<f64> {
        self.state.borrow().next_deadline()
    }

    pub fn poll(&self, now: f64) {
        self.state.borrow_mut().poll(now);
    }
}

impl Component for ScrollView {
    fn render(&mut self, width: i64) -> RenderedLines {
        let content_width = self.get_content_width(width);
        let lines = self.child.borrow_mut().render(content_width);
        if content_width == width {
            lines
        } else {
            rendered(lines.iter().map(|line| format!("{line} ")).collect())
        }
    }

    fn invalidate(&mut self) {
        self.container.invalidate_children();
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.container
            .dispatch_mouse(event)
            .map(MouseResponse::Dispatched)
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.container.children.clone()
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        let state: ScrollViewRef = self.state.clone();
        Some(LayoutNode::Scroll(ScrollLayoutNode {
            component: Rc::clone(&self.child),
            state,
        }))
    }

    fn uses_container_mouse_dispatch(&self) -> bool {
        true
    }

    fn timer_deadline(&self) -> Option<f64> {
        self.next_deadline()
    }

    fn poll_timers(&mut self, now: f64) {
        self.poll(now);
    }
}
