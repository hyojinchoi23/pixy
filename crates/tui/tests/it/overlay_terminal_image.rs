use pixy_tui::terminal_image::{
    ITerm2EncodeOptions, ITerm2Size, ImageLineExtent, ImageProtocol, KittyEncodeOptions,
    TerminalCapabilities, delete_kitty_image, encode_iterm2, encode_kitty,
};
use pixy_tui::tui::{OverlayOptions, SizeValue};

use crate::virtual_terminal::{Harness, static_component};

fn use_protocol(h: &Harness, images: ImageProtocol) {
    h.images
        .borrow_mut()
        .set_capabilities(TerminalCapabilities {
            images: Some(images),
            true_color: true,
            hyperlinks: true,
        });
}

fn kitty(columns: Option<f64>, rows: f64, image_id: u64) -> String {
    encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns,
            rows: Some(rows),
            image_id: Some(image_id),
            move_cursor: Some(false),
        },
    )
}

fn at(row: i64, col: i64, width: i64) -> Option<OverlayOptions> {
    Some(OverlayOptions {
        row: Some(SizeValue::Abs(row)),
        col: Some(SizeValue::Abs(col)),
        width: Some(SizeValue::Abs(width)),
        ..Default::default()
    })
}

#[test]
fn deletes_a_kitty_image_under_an_overlay_and_redraws_it_after_the_overlay_closes() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Kitty);
    let image = kitty(Some(4.0), 4.0, 11584);
    h.tui
        .add_child(static_component(&["top", &image, "", "", "", "bottom"]));
    h.tui.start();
    h.wait_for_render();

    h.clear_writes();
    let overlay = h
        .tui
        .show_overlay(static_component(&["PANEL"]), at(3, 2, 8));
    h.wait_for_render();
    assert!(h.output().contains(&delete_kitty_image(11584)));
    assert!(!h.output().contains("\x1b_Ga=T"));
    assert_eq!(h.viewport()[3].trim_end(), "  PANEL");

    h.clear_writes();
    h.tui.overlay_hide(overlay);
    h.wait_for_render();
    assert!(h.output().contains(&image));
    h.tui.stop();
}

#[test]
fn keeps_images_whose_rows_the_overlay_does_not_touch() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Kitty);
    let image = kitty(Some(4.0), 2.0, 11585);
    h.tui
        .add_child(static_component(&[&image, "", "text", "", "", ""]));
    h.tui.start();
    h.wait_for_render();

    h.clear_writes();
    h.tui
        .show_overlay(static_component(&["PANEL"]), at(4, 0, 8));
    h.wait_for_render();
    assert!(!h.output().contains(&delete_kitty_image(11585)));
    assert_eq!(h.viewport()[4].trim_end(), "PANEL");
    h.tui.stop();
}

#[test]
fn keeps_an_image_beside_an_overlay_that_shares_its_rows() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Kitty);
    let image = kitty(Some(4.0), 4.0, 11588);
    h.tui
        .add_child(static_component(&["top", &image, "", "", "", "bottom"]));
    h.tui.start();
    h.wait_for_render();

    h.clear_writes();
    h.tui.show_overlay(
        static_component(&["SIDE", "SIDE", "SIDE", "SIDE", "SIDE", "SIDE"]),
        at(0, 10, 8),
    );
    h.wait_for_render();
    let writes = h.output();
    assert!(writes.rfind(&image) > writes.rfind(&delete_kitty_image(11588)));
    assert!(writes.contains(&image));
    let viewport = h.viewport();
    assert_eq!(
        viewport[2].chars().skip(10).collect::<String>().trim_end(),
        "SIDE"
    );
    assert_eq!(viewport[1].trim(), "");
    h.tui.stop();
}

#[test]
fn hides_an_image_of_unknown_width_under_any_overlay_sharing_its_rows() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Kitty);
    let image = kitty(None, 2.0, 11589);
    h.tui
        .add_child(static_component(&["top", &image, "", "", "", ""]));
    h.tui.start();
    h.wait_for_render();

    h.clear_writes();
    h.tui
        .show_overlay(static_component(&["PANEL"]), at(2, 15, 5));
    h.wait_for_render();
    assert!(h.output().contains(&delete_kitty_image(11589)));
    h.tui.stop();
}

#[test]
fn reads_the_cells_an_image_line_covers() {
    let h = Harness::new(20.0, 6.0);
    let images = h.images.borrow();
    let kitty_line = format!("  {}", kitty(Some(6.0), 3.0, 11590));
    assert_eq!(
        images.get_image_line_extent(&kitty_line),
        Some(ImageLineExtent {
            first_row: 0.0,
            last_row: 2.0,
            start_col: 2.0,
            end_col: 8.0
        })
    );
    let iterm2 = format!(
        "\x1b[2A{}",
        encode_iterm2(
            "AAAA",
            &ITerm2EncodeOptions {
                width: Some(ITerm2Size::Cells(5.0)),
                height: Some(ITerm2Size::Text("auto".into())),
                ..Default::default()
            }
        )
    );
    assert_eq!(
        images.get_image_line_extent(&iterm2),
        Some(ImageLineExtent {
            first_row: -2.0,
            last_row: 0.0,
            start_col: 0.0,
            end_col: 5.0
        })
    );
    let auto_width = encode_iterm2(
        "AAAA",
        &ITerm2EncodeOptions {
            width: Some(ITerm2Size::Text("50%".into())),
            height: Some(ITerm2Size::Text("auto".into())),
            ..Default::default()
        },
    );
    assert_eq!(
        images
            .get_image_line_extent(&auto_width)
            .map(|extent| extent.end_col),
        Some(f64::INFINITY)
    );
    assert_eq!(images.get_image_line_extent("plain text"), None);
}

#[test]
fn hides_an_image_inside_an_overlay_when_a_later_overlay_covers_it() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Kitty);
    let image = kitty(Some(4.0), 3.0, 11587);
    h.tui.add_child(static_component(&["", "", "", "", "", ""]));
    h.tui.start();
    h.tui
        .show_overlay(static_component(&[&image, "", ""]), at(0, 0, 10));
    h.wait_for_render();
    assert!(h.output().contains(&image));

    h.clear_writes();
    h.tui
        .show_overlay(static_component(&["PANEL"]), at(2, 0, 8));
    h.wait_for_render();
    assert!(h.output().contains(&delete_kitty_image(11587)));
    assert_eq!(h.viewport()[2].trim_end(), "PANEL");
    h.tui.stop();
}

#[test]
fn hides_an_iterm2_image_when_an_overlay_covers_rows_above_its_image_line() {
    let mut h = Harness::new(20.0, 6.0);
    use_protocol(&h, ImageProtocol::Iterm2);
    let image = format!(
        "\x1b[2A{}",
        encode_iterm2(
            "AAAA",
            &ITerm2EncodeOptions {
                width: Some(ITerm2Size::Cells(4.0)),
                height: Some(ITerm2Size::Text("auto".into())),
                ..Default::default()
            }
        )
    );
    h.tui
        .add_child(static_component(&["top", "", "", &image, "", "bottom"]));
    h.tui.start();
    h.wait_for_render();

    h.clear_writes();
    let overlay = h
        .tui
        .show_overlay(static_component(&["PANEL"]), at(1, 0, 8));
    h.wait_for_render();
    assert!(!h.output().contains("\x1b]1337;File="));
    assert!(h.output().contains("PANEL"));

    h.clear_writes();
    h.tui.overlay_hide(overlay);
    h.wait_for_render();
    assert!(h.output().contains(&image));
    h.tui.stop();
}
