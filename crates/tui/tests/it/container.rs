use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::r#box::Box as BoxComponent;
use pixy_tui::components::spacer::Spacer;
use pixy_tui::components::text::Text;
use pixy_tui::tui::{
    Component, ComponentRef, Container, MouseResponse, RenderedLines, TuiMouseButton,
    TuiMouseEvent, TuiMouseEventResult, TuiMouseEventType, rendered,
};

use crate::components_support::shared;

fn wheel_at(y: i64, width: i64, height: i64) -> TuiMouseEvent {
    TuiMouseEvent {
        kind: TuiMouseEventType::Wheel,
        button: TuiMouseButton::None,
        x: 0,
        y,
        screen_x: 0,
        screen_y: y,
        width,
        height,
        shift: false,
        alt: false,
        ctrl: false,
        wheel_delta: Some(1.0),
        click_count: None,
    }
}

fn trimmed(lines: &RenderedLines) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.trim_end().to_string())
        .collect()
}

struct Target {
    name: &'static str,
    lines: usize,
    hits: Rc<RefCell<Vec<String>>>,
}

impl Component for Target {
    fn render(&mut self, _width: i64) -> RenderedLines {
        rendered(vec![self.name.to_string(); self.lines])
    }

    fn handle_mouse(&mut self, _event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.hits.borrow_mut().push(self.name.to_string());
        Some(MouseResponse::Result(TuiMouseEventResult {
            handled: true,
            ..TuiMouseEventResult::default()
        }))
    }
}

#[test]
fn returns_the_same_lines_while_children_are_unchanged() {
    let (text, text_ref) = shared(Text::new("hello", 0, 0, None));
    let mut inner = Container::new();
    inner.add_child(text_ref);
    inner.add_child(shared(Spacer::new(1)).1);
    let mut outer = Container::new();
    outer.add_child(shared(inner).1);

    let first = outer.render(20);
    assert!(Rc::ptr_eq(&outer.render(20), &first));

    text.borrow_mut().set_text("changed");
    let changed = outer.render(20);
    assert!(!Rc::ptr_eq(&changed, &first));
    assert_eq!(trimmed(&changed), vec!["changed", ""]);
    assert_eq!(trimmed(&first), vec!["hello", ""]);
}

#[test]
fn re_renders_when_children_are_added_or_the_width_changes() {
    let mut container = Container::new();
    container.add_child(shared(Text::new("a", 0, 0, None)).1);
    let first = container.render(20);
    container.add_child(shared(Text::new("b", 0, 0, None)).1);
    assert_eq!(trimmed(&container.render(20)), vec!["a", "b"]);
    assert!(!Rc::ptr_eq(&container.render(10), &first));
}

#[test]
fn reuses_box_output_while_its_children_are_unchanged() {
    let (text, text_ref) = shared(Text::new("boxed", 0, 0, None));
    let mut component = BoxComponent::new(1, 0, None);
    component.add_child(text_ref);
    let first = component.render(20);
    assert!(Rc::ptr_eq(&component.render(20), &first));
    text.borrow_mut().set_text("next");
    assert!(!Rc::ptr_eq(&component.render(20), &first));
}

#[test]
fn dispatches_mouse_events_by_the_rendered_child_heights() {
    let hits = Rc::new(RefCell::new(Vec::new()));
    let target = |name: &'static str, lines: usize| -> ComponentRef {
        shared(Target {
            name,
            lines,
            hits: Rc::clone(&hits),
        })
        .1
    };
    let mut container = Container::new();
    container.add_child(target("first", 2));
    container.add_child(target("second", 1));
    container.render(20);
    container.handle_mouse(&wheel_at(2, 20, 3));
    container.handle_mouse(&wheel_at(1, 20, 3));
    assert_eq!(
        *hits.borrow(),
        vec!["second".to_string(), "first".to_string()]
    );
}
