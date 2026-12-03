use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::layout::{allocate_stack_sizes, render_layout_frame};
use pixy_tui::layout_node::{
    LayoutNode, Overscroll, RenderCallback, ScrollLayoutNode, ScrollLayoutState, ScrollbarMode,
    StackAlign, StackBasis, StackKind, StackLayoutEntry, StackLayoutNode,
};
use pixy_tui::terminal_image::TerminalImages;
use pixy_tui::tui::{Component, ComponentRef, Container, RenderedLines, rendered};
use pixy_tui::utils::strip_terminal_sequences;

use crate::virtual_terminal::{TestComponent, comp, from_fn};

struct StackStub(StackLayoutNode);

impl Component for StackStub {
    fn render(&mut self, _width: i64) -> RenderedLines {
        rendered(Vec::new())
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        Some(LayoutNode::Stack(self.0.clone()))
    }
}

struct ScrollStateStub {
    scroll_top: i64,
}

impl ScrollLayoutState for ScrollStateStub {
    fn scroll_top(&self) -> i64 {
        self.scroll_top
    }

    fn primary(&self) -> bool {
        false
    }

    fn overscroll(&self) -> Overscroll {
        Overscroll::Chain
    }

    fn viewport_height(&self) -> i64 {
        0
    }

    fn content_width(&self, width: i64) -> i64 {
        width
    }

    fn update_layout(
        &mut self,
        content_height: i64,
        viewport_height: i64,
        _request: RenderCallback,
    ) {
        let max = (content_height - viewport_height).max(0);
        self.scroll_top = self.scroll_top.min(max);
    }

    fn scrollbar(&self) -> ScrollbarMode {
        ScrollbarMode::Hidden
    }

    fn is_scrollbar_visible(&self) -> bool {
        false
    }

    fn is_scrollbar_active(&self) -> bool {
        false
    }

    fn scrollbar_track_style(&self, text: &str) -> String {
        text.to_string()
    }

    fn scrollbar_thumb_style(&self, text: &str) -> String {
        text.to_string()
    }

    fn follow_end(&self) -> bool {
        false
    }

    fn is_following_end(&self) -> bool {
        false
    }

    fn scroll_to(&mut self, scroll_top: i64, _disable_follow: bool) {
        self.scroll_top = scroll_top;
    }

    fn scroll_by(&mut self, lines: i64) -> i64 {
        lines
    }

    fn scroll_to_start(&mut self) {
        self.scroll_top = 0;
    }

    fn scroll_to_end(&mut self) {}

    fn set_scrollbar_active(&mut self, _active: bool) {}

    fn timer_deadline(&self) -> Option<f64> {
        None
    }

    fn poll_timers(&mut self, _now: f64) {}
}

struct ScrollStub {
    child: ComponentRef,
    state: Rc<RefCell<ScrollStateStub>>,
}

impl Component for ScrollStub {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.child.borrow_mut().render(width)
    }

    fn layout_node(&self) -> Option<LayoutNode> {
        Some(LayoutNode::Scroll(ScrollLayoutNode {
            component: Rc::clone(&self.child),
            state: self.state.clone(),
        }))
    }
}

fn entry(component: ComponentRef, basis: StackBasis, grow: i64, shrink: i64) -> StackLayoutEntry {
    StackLayoutEntry {
        basis: Some(basis),
        grow: Some(grow),
        shrink: Some(shrink),
        ..StackLayoutEntry::new(component)
    }
}

fn vstack(entries: Vec<StackLayoutEntry>) -> ComponentRef {
    Rc::new(RefCell::new(StackStub(StackLayoutNode {
        kind: StackKind::VStack,
        entries,
        gap: 0,
        align: StackAlign::Stretch,
    })))
}

fn visible(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| strip_terminal_sequences(line).trim_end().to_string())
        .collect()
}

fn no_render() -> RenderCallback {
    Rc::new(|| {})
}

#[test]
fn allocates_vertical_grow_space_deterministically() {
    let top = comp(&TestComponent::lines(&["top"]));
    let body = comp(&TestComponent::lines(&["body"]));
    let root = vstack(vec![
        entry(top, StackBasis::Fixed(1), 0, 0),
        entry(body, StackBasis::Fixed(0), 1, 1),
    ]);
    let images = TerminalImages::new();
    let frame = render_layout_frame(&images, &root, 10, 4, no_render(), None);

    let heights: Vec<i64> = frame
        .root
        .children
        .iter()
        .map(|child| child.rect.height)
        .collect();
    assert_eq!(heights, vec![1, 3]);
    assert_eq!(visible(&frame.lines), vec!["top", "body", "", ""]);
}

#[test]
fn reuses_earlier_frame_output_without_accumulating_widths() {
    let widths = Rc::new(RefCell::new(Vec::new()));
    let recorded = widths.clone();
    let component = from_fn(move |width| {
        recorded.borrow_mut().push(width);
        vec!["line".to_string()]
    });
    let images = TerminalImages::new();
    let first = render_layout_frame(&images, &component, 10, 2, no_render(), None);
    let reused = render_layout_frame(
        &images,
        &component,
        10,
        2,
        no_render(),
        Some(&first.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10]);

    let narrower = render_layout_frame(
        &images,
        &component,
        8,
        2,
        no_render(),
        Some(&reused.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10, 8]);
    assert_eq!(narrower.render_cache.widths(&component), vec![8]);

    render_layout_frame(
        &images,
        &component,
        10,
        2,
        no_render(),
        Some(&narrower.render_cache),
    );
    assert_eq!(*widths.borrow(), vec![10, 8, 10]);
}

#[test]
fn shrinks_entries_to_their_minimum_sizes() {
    let first = StackLayoutEntry {
        min_size: Some(2),
        ..entry(comp(&TestComponent::empty()), StackBasis::Fixed(5), 0, 1)
    };
    let second = StackLayoutEntry {
        min_size: Some(1),
        ..entry(comp(&TestComponent::empty()), StackBasis::Fixed(5), 0, 1)
    };
    assert_eq!(
        allocate_stack_sizes(&[first, second], &[5, 5], Some(4), 0),
        vec![2, 2]
    );
}

#[test]
fn paints_a_scroll_node_from_its_scroll_position() {
    let content = comp(&TestComponent::lines(&["one", "two", "three", "four"]));
    let scroll: ComponentRef = Rc::new(RefCell::new(ScrollStub {
        child: content,
        state: Rc::new(RefCell::new(ScrollStateStub { scroll_top: 1 })),
    }));
    let images = TerminalImages::new();
    let frame = render_layout_frame(&images, &scroll, 10, 2, no_render(), None);
    assert_eq!(visible(&frame.lines), vec!["two", "three"]);
    assert!(frame.primary_scroll_view.is_some());
}

#[test]
fn container_returns_the_same_lines_while_children_are_unchanged() {
    let text = TestComponent::lines(&["hello"]);
    let inner = Rc::new(RefCell::new(Container::new()));
    inner.borrow_mut().add_child(comp(&text));
    let mut outer = Container::new();
    outer.add_child(inner.clone());

    let first = outer.render_lines(20);
    assert!(Rc::ptr_eq(&outer.render_lines(20), &first));

    text.borrow_mut().set_lines(vec!["changed".to_string()]);
    let changed = outer.render_lines(20);
    assert!(!Rc::ptr_eq(&changed, &first));
    assert_eq!(*changed, vec!["changed".to_string()]);
    assert_eq!(*first, vec!["hello".to_string()]);
}
