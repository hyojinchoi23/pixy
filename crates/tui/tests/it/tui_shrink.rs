use crate::virtual_terminal::{Harness, TestComponent, comp};

#[test]
fn clears_all_rendered_lines_when_content_shrinks_to_zero() {
    let mut h = Harness::new(40.0, 10.0);
    let content = TestComponent::lines(&["first", "second", "third"]);
    h.tui.add_child(comp(&content));
    h.tui.start();
    h.wait_for_render();

    let viewport = h.viewport();
    assert!(viewport.iter().any(|line| line.contains("first")));
    assert!(viewport.iter().any(|line| line.contains("second")));
    assert!(viewport.iter().any(|line| line.contains("third")));

    h.tui.clear();
    h.tui.request_render(false);
    h.wait_for_render();

    let viewport = h.viewport();
    assert!(!viewport.iter().any(|line| line.contains("first")));
    assert!(!viewport.iter().any(|line| line.contains("second")));
    assert!(!viewport.iter().any(|line| line.contains("third")));

    h.tui.stop();
}
