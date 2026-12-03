use pixy_tui::tui::{OverlayOptions, SizeValue};

use crate::virtual_terminal::{Harness, TestComponent, comp};

#[test]
fn should_not_leak_styles_when_a_trailing_reset_sits_beyond_the_last_visible_column_no_overlay() {
    let width = 20;
    let base_line = format!("\x1b[3m{}\x1b[23m", "X".repeat(width));

    let mut h = Harness::new(width as f64, 6.0);
    h.tui
        .add_child(comp(&TestComponent::lines(&[&base_line, "INPUT"])));
    h.tui.start();
    h.render_and_flush();
    assert!(!h.terminal.borrow().is_italic(1, 0));
    h.tui.stop();
}

#[test]
fn should_not_leak_styles_when_overlay_slicing_drops_trailing_sgr_resets() {
    let width = 20;
    let base_line = format!("\x1b[3m{}\x1b[23m", "X".repeat(width));

    let mut h = Harness::new(width as f64, 6.0);
    h.tui
        .add_child(comp(&TestComponent::lines(&[&base_line, "INPUT"])));

    h.tui.show_overlay(
        comp(&TestComponent::lines(&["OVR"])),
        Some(OverlayOptions {
            row: Some(SizeValue::Abs(0)),
            col: Some(SizeValue::Abs(5)),
            width: Some(SizeValue::Abs(3)),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();

    assert!(!h.terminal.borrow().is_italic(1, 0));
    h.tui.stop();
}
