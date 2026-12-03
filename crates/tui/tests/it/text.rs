use std::rc::Rc;

use pixy_tui::components::text::Text;
use pixy_tui::tui::Component;

#[test]
fn keeps_its_wrapped_lines_when_the_same_text_is_set_again() {
    let mut text = Text::new("hello world", 0, 0, None);
    let lines = text.render(5);
    text.set_text("hello world");
    assert!(Rc::ptr_eq(&text.render(5), &lines));
}
