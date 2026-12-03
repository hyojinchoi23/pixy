use pixy_tui::tui::{OverlayAnchor, OverlayMargin, OverlayMarginSpec, OverlayOptions, SizeValue};

use crate::virtual_terminal::{Harness, Shared, TestComponent, comp, from_fn};

fn abs(value: i64) -> Option<SizeValue> {
    Some(SizeValue::Abs(value))
}

fn pct(value: f64) -> Option<SizeValue> {
    Some(SizeValue::Percent(value))
}

fn setup(
    columns: f64,
    rows: f64,
    overlay_lines: &[&str],
    options: OverlayOptions,
) -> (Harness, Shared) {
    let mut h = Harness::new(columns, rows);
    let overlay = TestComponent::lines(overlay_lines);
    h.tui.add_child(comp(&TestComponent::empty()));
    h.tui.show_overlay(comp(&overlay), Some(options));
    h.tui.start();
    h.render_and_flush();
    (h, overlay)
}

fn position(viewport: &[String], needle: &str) -> Option<usize> {
    viewport.iter().position(|line| line.contains(needle))
}

#[test]
fn should_truncate_overlay_lines_that_exceed_declared_width() {
    let long = "X".repeat(100);
    let (mut h, _) = setup(
        80.0,
        24.0,
        &[&long],
        OverlayOptions {
            width: abs(20),
            ..Default::default()
        },
    );
    assert_eq!(h.viewport().len(), 24);
    h.tui.stop();
}

#[test]
fn should_handle_overlay_with_complex_ansi_sequences_without_crashing() {
    let complex_line = format!(
        "\x1b[48;2;40;50;40m \x1b[38;2;128;128;128mSome styled content\x1b[39m\x1b[49m\x1b]8;;http://example.com\x07link\x1b]8;;\x07{}",
        " more content ".repeat(10)
    );
    let (mut h, _) = setup(
        80.0,
        24.0,
        &[&complex_line, &complex_line, &complex_line],
        OverlayOptions {
            width: abs(60),
            ..Default::default()
        },
    );
    assert!(!h.viewport().is_empty());
    h.tui.stop();
}

#[test]
fn should_handle_overlay_composited_on_styled_base_content() {
    let mut h = Harness::new(80.0, 24.0);
    let styled = from_fn(|width| {
        let line = format!(
            "\x1b[1m\x1b[38;2;255;0;0m{}\x1b[0m",
            "X".repeat(width as usize)
        );
        vec![line.clone(), line.clone(), line]
    });
    let overlay = TestComponent::lines(&["OVERLAY"]);
    h.tui.add_child(styled);
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            width: abs(20),
            anchor: Some(OverlayAnchor::Center),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();
    assert!(h.viewport().iter().any(|line| line.contains("OVERLAY")));
    h.tui.stop();
}

#[test]
fn should_handle_wide_characters_at_overlay_boundary() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["中文日本語한글テスト漢字"],
        OverlayOptions {
            width: abs(15),
            ..Default::default()
        },
    );
    assert!(!h.viewport().is_empty());
    h.tui.stop();
}

#[test]
fn should_handle_overlay_positioned_at_terminal_edge() {
    let long = "X".repeat(50);
    let (mut h, _) = setup(
        80.0,
        24.0,
        &[&long],
        OverlayOptions {
            col: abs(60),
            width: abs(20),
            ..Default::default()
        },
    );
    assert!(!h.viewport().is_empty());
    h.tui.stop();
}

#[test]
fn should_handle_overlay_on_base_content_with_osc_sequences() {
    let mut h = Harness::new(80.0, 24.0);
    let hyperlink = from_fn(|width| {
        let link = "\x1b]8;;file:///path/to/file.ts\x07file.ts\x1b]8;;\x07";
        let line = format!("See {link} for details {}", "X".repeat(width as usize - 30));
        vec![line.clone(), line.clone(), line]
    });
    let overlay = TestComponent::lines(&["OVERLAY-TEXT"]);
    h.tui.add_child(hyperlink);
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::Center),
            width: abs(20),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();
    assert!(!h.viewport().is_empty());
    h.tui.stop();
}

#[test]
fn should_render_overlay_at_percentage_of_terminal_width() {
    let (mut h, overlay) = setup(
        100.0,
        24.0,
        &["test"],
        OverlayOptions {
            width: pct(50.0),
            ..Default::default()
        },
    );
    assert_eq!(overlay.borrow().requested_width, 50);
    h.tui.stop();
}

#[test]
fn should_respect_min_width_when_width_percent_results_in_smaller_width() {
    let (mut h, overlay) = setup(
        100.0,
        24.0,
        &["test"],
        OverlayOptions {
            width: pct(10.0),
            min_width: Some(30),
            ..Default::default()
        },
    );
    assert_eq!(overlay.borrow().requested_width, 30);
    h.tui.stop();
}

#[test]
fn should_position_overlay_at_top_left() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["TOP-LEFT"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            ..Default::default()
        },
    );
    assert!(h.viewport()[0].starts_with("TOP-LEFT"));
    h.tui.stop();
}

#[test]
fn should_position_overlay_at_bottom_right() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["BTM-RIGHT"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::BottomRight),
            width: abs(10),
            ..Default::default()
        },
    );
    let last_row = h.viewport()[23].clone();
    assert!(last_row.contains("BTM-RIGHT"));
    assert!(last_row.trim_end().ends_with("BTM-RIGHT"));
    h.tui.stop();
}

#[test]
fn should_position_overlay_at_top_center() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["CENTERED"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopCenter),
            width: abs(10),
            ..Default::default()
        },
    );
    let first_row = h.viewport()[0].clone();
    assert!(first_row.contains("CENTERED"));
    let col = first_row.find("CENTERED").unwrap();
    assert!((30..=40).contains(&col));
    h.tui.stop();
}

#[test]
fn should_clamp_negative_margins_to_zero() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["NEG-MARGIN"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(12),
            margin: Some(OverlayMarginSpec::Sides(OverlayMargin {
                top: Some(-5),
                left: Some(-10),
                right: Some(0),
                bottom: Some(0),
            })),
            ..Default::default()
        },
    );
    assert!(h.viewport()[0].starts_with("NEG-MARGIN"));
    h.tui.stop();
}

#[test]
fn should_respect_margin_as_number() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["MARGIN"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            margin: Some(OverlayMarginSpec::All(5)),
            ..Default::default()
        },
    );
    let viewport = h.viewport();
    assert!(!viewport[0].contains("MARGIN"));
    assert!(!viewport[4].contains("MARGIN"));
    assert!(viewport[5].contains("MARGIN"));
    assert_eq!(viewport[5].find("MARGIN"), Some(5));
    h.tui.stop();
}

#[test]
fn should_respect_margin_object() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["MARGIN"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            margin: Some(OverlayMarginSpec::Sides(OverlayMargin {
                top: Some(2),
                left: Some(3),
                right: Some(0),
                bottom: Some(0),
            })),
            ..Default::default()
        },
    );
    let viewport = h.viewport();
    assert!(viewport[2].contains("MARGIN"));
    assert_eq!(viewport[2].find("MARGIN"), Some(3));
    h.tui.stop();
}

#[test]
fn should_apply_offset_x_and_offset_y_from_anchor_position() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["OFFSET"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            offset_x: Some(10),
            offset_y: Some(5),
            ..Default::default()
        },
    );
    let viewport = h.viewport();
    assert!(viewport[5].contains("OFFSET"));
    assert_eq!(viewport[5].find("OFFSET"), Some(10));
    h.tui.stop();
}

#[test]
fn should_position_with_row_percent_and_col_percent() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["PCT"],
        OverlayOptions {
            width: abs(10),
            row: pct(50.0),
            col: pct(50.0),
            ..Default::default()
        },
    );
    let found_row = position(&h.viewport(), "PCT").expect("PCT row");
    assert!((10..=13).contains(&found_row));
    h.tui.stop();
}

#[test]
fn row_percent_0_should_position_at_top() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["TOP"],
        OverlayOptions {
            width: abs(10),
            row: pct(0.0),
            ..Default::default()
        },
    );
    assert!(h.viewport()[0].contains("TOP"));
    h.tui.stop();
}

#[test]
fn row_percent_100_should_position_at_bottom() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["BOTTOM"],
        OverlayOptions {
            width: abs(10),
            row: pct(100.0),
            ..Default::default()
        },
    );
    assert!(h.viewport()[23].contains("BOTTOM"));
    h.tui.stop();
}

#[test]
fn should_truncate_overlay_to_max_height() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["Line 1", "Line 2", "Line 3", "Line 4", "Line 5"],
        OverlayOptions {
            max_height: abs(3),
            ..Default::default()
        },
    );
    let content = h.viewport().join("\n");
    assert!(content.contains("Line 1"));
    assert!(content.contains("Line 2"));
    assert!(content.contains("Line 3"));
    assert!(!content.contains("Line 4"));
    assert!(!content.contains("Line 5"));
    h.tui.stop();
}

#[test]
fn should_truncate_overlay_to_max_height_percent() {
    let (mut h, _) = setup(
        80.0,
        10.0,
        &["L1", "L2", "L3", "L4", "L5", "L6", "L7", "L8", "L9", "L10"],
        OverlayOptions {
            max_height: pct(50.0),
            ..Default::default()
        },
    );
    let content = h.viewport().join("\n");
    assert!(content.contains("L1"));
    assert!(content.contains("L5"));
    assert!(!content.contains("L6"));
    h.tui.stop();
}

#[test]
fn row_and_col_should_override_anchor() {
    let (mut h, _) = setup(
        80.0,
        24.0,
        &["ABSOLUTE"],
        OverlayOptions {
            anchor: Some(OverlayAnchor::BottomRight),
            row: abs(3),
            col: abs(5),
            width: abs(10),
            ..Default::default()
        },
    );
    let viewport = h.viewport();
    assert!(viewport[3].contains("ABSOLUTE"));
    assert_eq!(viewport[3].find("ABSOLUTE"), Some(5));
    h.tui.stop();
}

#[test]
fn should_render_multiple_overlays_with_later_ones_on_top() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    let first = TestComponent::lines(&["FIRST-OVERLAY"]);
    h.tui.show_overlay(
        comp(&first),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(20),
            ..Default::default()
        }),
    );
    let second = TestComponent::lines(&["SECOND"]);
    h.tui.show_overlay(
        comp(&second),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();
    assert!(h.viewport()[0].contains("SECOND"));
    h.tui.stop();
}

#[test]
fn should_handle_overlays_at_different_positions_without_interference() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    let top_left = TestComponent::lines(&["TOP-LEFT"]);
    h.tui.show_overlay(
        comp(&top_left),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(15),
            ..Default::default()
        }),
    );
    let bottom_right = TestComponent::lines(&["BTM-RIGHT"]);
    h.tui.show_overlay(
        comp(&bottom_right),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::BottomRight),
            width: abs(15),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();
    let viewport = h.viewport();
    assert!(viewport[0].contains("TOP-LEFT"));
    assert!(viewport[23].contains("BTM-RIGHT"));
    h.tui.stop();
}

#[test]
fn should_properly_hide_overlays_in_stack_order() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.add_child(comp(&TestComponent::empty()));
    let first = TestComponent::lines(&["FIRST"]);
    h.tui.show_overlay(
        comp(&first),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            ..Default::default()
        }),
    );
    let second = TestComponent::lines(&["SECOND"]);
    h.tui.show_overlay(
        comp(&second),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: abs(10),
            ..Default::default()
        }),
    );
    h.tui.start();
    h.render_and_flush();
    assert!(h.viewport()[0].contains("SECOND"));

    h.tui.hide_overlay();
    h.render_and_flush();
    assert!(h.viewport()[0].contains("FIRST"));
    h.tui.stop();
}

#[test]
fn hide_overlay_leaves_the_cursor_visible() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.start();
    let overlay = TestComponent::lines(&["OVERLAY"]);
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            non_capturing: true,
            ..Default::default()
        }),
    );

    h.tui.stop();
    h.tui.hide_overlay();

    assert!(h.terminal.borrow().cursor_visible());
}

#[test]
fn overlay_handle_hide_leaves_the_cursor_visible() {
    let mut h = Harness::new(80.0, 24.0);
    h.tui.start();
    let overlay = TestComponent::lines(&["OVERLAY"]);
    let handle = h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            non_capturing: true,
            ..Default::default()
        }),
    );

    h.tui.stop();
    h.tui.overlay_hide(handle);

    assert!(h.terminal.borrow().cursor_visible());
}
