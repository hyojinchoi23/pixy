use pixy_tui::terminal_image::CellDimensions;

use crate::virtual_terminal::{Harness, TestComponent, comp};

fn with_image_terminal() -> Harness {
    let h = Harness::new(80.0, 24.0);
    h.host.set_env("TERM_PROGRAM", Some("ghostty"));
    h.host.set_env("TERM", None);
    h.host.set_env("GHOSTTY_RESOURCES_DIR", None);
    h.images.borrow_mut().reset_capabilities_cache();
    h
}

#[test]
fn forwards_bare_escape_even_when_a_cell_size_query_was_sent_at_startup() {
    let mut h = with_image_terminal();
    let recorder = TestComponent::input_recorder();

    h.tui.set_focus(Some(comp(&recorder)));
    h.tui.start();

    h.send_input("\x1b");

    assert_eq!(recorder.borrow().inputs, vec!["\x1b".to_string()]);
    h.tui.stop();
}

#[test]
fn consumes_cell_size_responses_and_still_forwards_later_user_input() {
    let mut h = with_image_terminal();
    h.images.borrow_mut().set_cell_dimensions(CellDimensions {
        width_px: 9.0,
        height_px: 18.0,
    });
    let recorder = TestComponent::input_recorder();

    h.tui.set_focus(Some(comp(&recorder)));
    h.tui.start();

    h.send_input("\x1b[6;20;10t");
    assert!(recorder.borrow().inputs.is_empty());
    assert_eq!(
        h.images.borrow().get_cell_dimensions(),
        CellDimensions {
            width_px: 10.0,
            height_px: 20.0
        }
    );

    h.send_input("q");
    assert_eq!(recorder.borrow().inputs, vec!["q".to_string()]);
    h.tui.stop();
}
