use crate::virtual_terminal::{Harness, TestComponent, comp};

#[test]
fn should_render_overlay_when_content_is_shorter_than_terminal_height() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui
        .add_child(comp(&TestComponent::lines(&["Line 1", "Line 2", "Line 3"])));
    let overlay = TestComponent::lines(&["OVERLAY_TOP", "OVERLAY_MID", "OVERLAY_BOT"]);
    h.tui.show_overlay(comp(&overlay), None);

    h.tui.start();
    h.wait_for_render();

    assert!(h.viewport().iter().any(|line| line.contains("OVERLAY")));
    h.tui.stop();
}
