use pixy_tui::tui::{CURSOR_MARKER, OverlayOptions, SizeValue};
use pixy_tui::utils::{
    extract_segments, normalize_terminal_output, slice_with_width, visible_width,
};

use crate::virtual_terminal::{Harness, TestComponent, comp};

fn slice(line: &str, start: f64, length: f64) -> (String, f64) {
    let slice = slice_with_width(line, start, length, true);
    (slice.text, slice.width)
}

#[test]
fn keeps_slice_helper_widths_consistent_with_visible_width() {
    let text = "out 192M\t.pi/skill-tests/results-ha";
    let (text, width) = slice(text, 0.0, 10.0);
    assert_eq!(text, "out 192M");
    assert_eq!(width, 8.0);
    assert_eq!(visible_width(&text), width);
}

#[test]
fn does_not_carry_cursor_markers_into_later_slices() {
    let line = format!("ab{CURSOR_MARKER}cdefghij");
    assert_eq!(slice(&line, 4.0, 2.0), ("ef".to_string(), 2.0));
    assert_eq!(slice(&line, 6.0, 4.0), ("ghij".to_string(), 4.0));
}

#[test]
fn continues_to_carry_persistent_styling_into_later_slices() {
    let line = "\x1b[31mabcdefghij\x1b[0m";
    assert_eq!(slice(line, 4.0, 2.0), ("\x1b[31mef".to_string(), 2.0));
}

#[test]
fn keeps_overlay_segment_widths_consistent_with_visible_width() {
    let text = "out 192M\t.pi/skill-tests/results-ha";
    let segments = extract_segments(text, 10.0, 13.0, 10.0, true);
    assert_eq!(segments.before, "out 192M");
    assert_eq!(segments.before_width, 8.0);
    assert_eq!(visible_width(&segments.before), segments.before_width);

    let tab_fits = extract_segments(text, 11.0, 13.0, 10.0, true);
    assert_eq!(tab_fits.before, "out 192M\t");
    assert_eq!(tab_fits.before_width, 11.0);
    assert_eq!(visible_width(&tab_fits.before), tab_fits.before_width);
}

#[test]
fn keeps_tabs_inside_terminal_control_sequences_byte_identical() {
    for control in [
        "\x1b]8;;https://example.test/a\tb\x07",
        "\x1b]0;window\ttitle\x1b\\",
        "\x1b_payload\tdata\x1b\\",
    ] {
        assert_eq!(
            normalize_terminal_output(&format!("{control}label\ttext")),
            format!("{control}label   text")
        );
    }
}

#[test]
fn keeps_tab_containing_overlays_on_one_physical_terminal_row() {
    let mut h = Harness::new(16.0, 3.0);
    let base = TestComponent::lines(&["base 0          ", "base 1          ", "base 2          "]);
    h.tui.add_child(comp(&base));
    let overlay = TestComponent::lines(&["\tX"]);
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            width: Some(SizeValue::Abs(4)),
            row: Some(SizeValue::Abs(1)),
            col: Some(SizeValue::Abs(4)),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.wait_for_render();
    assert_eq!(
        h.viewport(),
        vec!["base 0          ", "base   X        ", "base 2          "]
    );
    assert!(!h.output().contains('\t'));
    h.tui.stop();
}
