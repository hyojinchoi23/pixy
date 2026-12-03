use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::image::{Image, ImageContext, ImageOptions, ImageTheme};
use pixy_tui::components::scroll_view::ScrollViewOptions;
use pixy_tui::layout_node::StackBasis;
use pixy_tui::terminal::{ProcessTerminal, Terminal};
use pixy_tui::terminal_image::{
    ImageDimensions, ImageProtocol, KittyEncodeOptions, KittyImageMetadata, delete_kitty_image,
    encode_kitty,
};
use pixy_tui::tui::{OverlayOptions, SizeValue, TuiEnv, TuiStopOptions};
use pixy_tui::tui_alt_screen::{AltScreenOptions, TuiAltScreen};

use crate::alt_support::{
    AltHarness, entry, hstack, key_context_for, opts, scroll_view, text, vstack,
};
use crate::components_support::{identity, shared};
use crate::virtual_terminal::{FakeHost, TestComponent, comp, from_fn, static_component};

fn kitty_line(image_id: u64, columns: f64, rows: f64) -> String {
    encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(columns),
            rows: Some(rows),
            image_id: Some(image_id),
            move_cursor: Some(false),
        },
    )
}

fn register(h: &AltHarness, image_id: u64, columns: f64, rows: f64, width_px: f64, height_px: f64) {
    h.images
        .borrow_mut()
        .register_kitty_image_metadata(KittyImageMetadata {
            image_id,
            columns,
            rows,
            width_px,
            height_px,
        });
}

fn image_component(
    h: &AltHarness,
    data: &str,
    filename: Option<&str>,
    dimensions: ImageDimensions,
) -> pixy_tui::tui::ComponentRef {
    let context = Rc::new(ImageContext::new(
        TuiEnv {
            host: h.host.clone(),
            images: h.images.clone(),
        },
        Rc::new(|| 0.5),
    ));
    shared(Image::new(
        context,
        data,
        "image/png",
        ImageTheme {
            fallback_color: identity(),
        },
        ImageOptions {
            filename: filename.map(str::to_string),
            ..Default::default()
        },
        Some(dimensions),
    ))
    .1
}

#[test]
fn does_not_emit_kitty_graphics_commands_or_osc_133_zones_in_iterm2() {
    let mut h = AltHarness::new(20.0, 3.0);
    h.set_images(Some(ImageProtocol::Iterm2));
    h.tui.add_child(static_component(&[
        "\x1b]133;B\x07\x1b]133;C\x07\x1b]133;A\x07content",
    ]));
    let image = image_component(
        &h,
        "AAAA",
        Some("example.png"),
        ImageDimensions {
            width_px: 10.0,
            height_px: 10.0,
        },
    );
    h.tui.add_child(image);
    h.start();
    h.tui.stop();

    let writes = h.writes_since(0);
    assert!(writes.iter().all(|data| !data.contains("\x1b_G")));
    assert!(writes.iter().all(|data| !data.contains("\x1b]133;")));
    assert!(writes.iter().all(|data| !data.contains("\x1b]1337;File=")));
    assert!(writes.iter().any(|data| data.contains("[Image:")));
}

#[test]
fn clears_stale_iterm2_image_placements_when_they_leave_the_viewport() {
    let mut h = AltHarness::new(20.0, 3.0);
    h.set_images(Some(ImageProtocol::Iterm2));
    let image_line = "\x1b]1337;File=inline=1;width=2;height=auto:AAAA\x07";
    h.tui.add_child(static_component(&[
        image_line, "", "", "after", "more", "end",
    ]));
    h.start();
    h.tui.scroll_to_top();
    h.wait_for_render();
    let count = h.log_len();

    h.tui.scroll_by(1);
    h.wait_for_render();
    assert!(
        h.writes_since(count)
            .iter()
            .any(|data| data.contains("\x1b[2J"))
    );
    h.tui.stop();
}

fn assert_crop(h: &AltHarness, image_id: u64) {
    assert!(
        h.writes_since(0).iter().any(|data| {
            data.contains(&format!("i={image_id}")) && data.contains("y=66,h=34,r=1")
        })
    );
}

#[test]
fn crops_a_kitty_image_whose_first_line_is_above_the_viewport() {
    let mut h = AltHarness::new(20.0, 3.0);
    let line = kitty_line(123, 2.0, 3.0);
    register(&h, 123, 2.0, 3.0, 100.0, 100.0);
    h.tui.add_child(from_fn(move |_| {
        vec![
            "before".into(),
            line.clone(),
            String::new(),
            String::new(),
            "after".into(),
            "end".into(),
        ]
    }));
    h.start();

    assert_eq!(h.tui.viewport_top(), 3);
    assert_crop(&h, 123);
    h.tui.stop();
}

#[test]
fn crops_a_kitty_image_in_a_padded_colored_box_whose_first_line_is_above_the_viewport() {
    let mut h = AltHarness::new(20.0, 3.0);
    let line = kitty_line(11271, 2.0, 3.0);
    register(&h, 11271, 2.0, 3.0, 100.0, 100.0);
    let boxed = shared(pixy_tui::components::r#box::Box::new(
        1,
        0,
        Some(Rc::new(|text| format!("\x1b[44m{text}\x1b[49m"))),
    ));
    boxed.0.borrow_mut().add_child(from_fn(move |_| {
        vec![line.clone(), String::new(), String::new()]
    }));
    h.tui.add_child(static_component(&["before"]));
    h.tui.add_child(boxed.1);
    h.tui.add_child(static_component(&["after", "end"]));
    h.start();

    assert_eq!(h.tui.viewport_top(), 3);
    assert_crop(&h, 11271);
    h.tui.stop();
}

#[test]
fn crops_a_kitty_image_whose_placeholder_rows_contain_text_when_its_first_line_is_above_the_viewport()
 {
    let mut h = AltHarness::new(20.0, 3.0);
    let line = kitty_line(11272, 2.0, 3.0);
    register(&h, 11272, 2.0, 3.0, 100.0, 100.0);
    h.tui.add_child(from_fn(move |_| {
        vec![
            "before".into(),
            line.clone(),
            "   | side".into(),
            "   | side".into(),
        ]
    }));
    h.tui.add_child(static_component(&["after", "end"]));
    h.start();

    assert_eq!(h.tui.viewport_top(), 3);
    assert_crop(&h, 11272);
    h.tui.stop();
}

#[test]
fn redraws_kitty_images_after_writes_to_covered_rows() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let line = kitty_line(10319, 2.0, 3.0);
    register(&h, 10319, 2.0, 3.0, 100.0, 100.0);
    let root = TestComponent::lines(&[]);
    root.borrow_mut().set_lines(vec![
        line.clone(),
        String::new(),
        String::new(),
        "after".into(),
    ]);
    h.tui.set_layout_root(Some(comp(&root)));
    h.start();
    let count = h.log_len();

    root.borrow_mut()
        .set_lines(vec![line, "changed".into(), String::new(), "after".into()]);
    h.tui.request_render(false);
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    let placement_index = writes.find("\x1b_Ga=p,q=2");
    assert!(writes.contains("\x1b_Ga=d,d=a,q=2\x1b\\"));
    assert!(placement_index > writes.find("changed"));
    assert!(!writes.contains("\x1b_Ga=T"));
    h.tui.stop();
}

#[test]
fn keeps_uploaded_kitty_images_across_a_full_redraw() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let line = kitty_line(12010, 2.0, 3.0);
    register(&h, 12010, 2.0, 3.0, 100.0, 100.0);
    h.tui
        .set_layout_root(Some(static_component(&["before", &line, "", "", "after"])));
    h.start();
    let count = h.log_len();

    h.terminal.borrow_mut().resize(20.0, 8.0);
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    assert!(writes.contains("\x1b_Ga=p,q=2"));
    assert!(!writes.contains("\x1b_Ga=T"));
    assert!(!writes.contains("\x1b[2J"));
    assert!(h.viewport().iter().any(|line| line.trim_end() == "after"));
    h.tui.stop();
}

#[test]
fn draws_kitty_images_after_clearing_the_rows_they_cover() {
    let mut h = AltHarness::new(20.0, 5.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let line = kitty_line(11835, 2.0, 3.0);
    register(&h, 11835, 2.0, 3.0, 100.0, 100.0);
    h.tui
        .set_layout_root(Some(static_component(&["before", &line, "", "", "after"])));
    h.start();

    let writes = h.all_writes();
    let transmit_index = writes.find("\x1b_Ga=T").unwrap();
    assert!(Some(transmit_index) > writes.rfind("\x1b[4;1H\x1b[2K"));
    assert!(Some(transmit_index) > writes.find("after"));
    h.tui.stop();
}

#[test]
fn reuses_moved_kitty_images_without_dropping_hstack_siblings() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let (label, label_ref) = text("left");
    let image = image_component(
        &h,
        &"A".repeat(8192),
        None,
        ImageDimensions {
            width_px: 100.0,
            height_px: 100.0,
        },
    );
    let (header, header_ref) = text("header");
    let row = hstack(vec![
        entry(
            label_ref,
            opts(Some(StackBasis::Fixed(10)), None, None, None),
        ),
        entry(image, opts(Some(StackBasis::Fixed(10)), None, None, None)),
    ]);
    h.tui.set_layout_root(Some(vstack(vec![
        entry(header_ref, opts(Some(StackBasis::Auto), None, None, None)),
        entry(row, opts(Some(StackBasis::Fixed(4)), None, None, None)),
    ])));
    h.start();
    assert!(
        h.writes_since(0)
            .iter()
            .any(|data| data.contains("\x1b_Ga=T"))
    );

    let count = h.log_len();
    label.borrow_mut().set_text("changed");
    header.borrow_mut().set_text("header\nsecond");
    h.tui.request_render(false);
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    let placement_index = writes.find("\x1b_Ga=p,q=2");
    assert!(writes.contains("\x1b_Ga=d,d=a,q=2\x1b\\"));
    assert!(placement_index > writes.find("changed"));
    assert!(!writes.contains("\x1b_Ga=T"));
    assert!(
        writes.len() < 2000,
        "expected placement-only redraw, got {} bytes",
        writes.len()
    );
    assert!(h.viewport().iter().any(|line| line.trim_end() == "changed"));
    h.tui.stop();
}

fn install_primary_view(h: &mut AltHarness, lines: Vec<String>) {
    let (_, view) = scroll_view(
        from_fn(move |_| lines.clone()),
        ScrollViewOptions {
            primary: Some(true),
            clock: Some(h.tui.clock_source()),
            ..Default::default()
        },
    );
    h.tui.set_layout_root(Some(view));
}

#[test]
fn retains_recently_offscreen_kitty_images_for_placement_only_reuse() {
    let mut h = AltHarness::new(20.0, 1.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let line = kitty_line(321, 2.0, 1.0);
    register(&h, 321, 2.0, 1.0, 100.0, 50.0);
    install_primary_view(&mut h, vec![line, "after".to_string()]);
    h.start();
    assert!(
        h.writes_since(0)
            .iter()
            .any(|data| data.contains("\x1b_Ga=T"))
    );

    let count = h.log_len();
    h.tui.scroll_by(1);
    h.wait_for_render();
    h.tui.scroll_by(-1);
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    assert!(writes.contains("\x1b_Ga=p,q=2"));
    assert!(!writes.contains("\x1b_Ga=T"));
    assert!(!writes.contains(&delete_kitty_image(321)));
    h.tui.stop();
}

#[test]
fn evicts_the_least_recently_visible_kitty_image_when_the_cache_is_full() {
    let mut h = AltHarness::new(20.0, 1.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let lines: Vec<String> = (0..18)
        .map(|index| {
            register(&h, 500 + index, 2.0, 1.0, 100.0, 50.0);
            kitty_line(500 + index, 2.0, 1.0)
        })
        .collect();
    let count_images = lines.len();
    install_primary_view(&mut h, lines);
    h.start();
    for _ in 1..count_images {
        h.tui.scroll_by(1);
        h.wait_for_render();
    }
    assert!(
        h.writes_since(0)
            .iter()
            .any(|data| data.contains(&delete_kitty_image(500)))
    );

    let count = h.log_len();
    h.tui.scroll_to_top();
    h.wait_for_render();
    assert!(h.joined_writes_since(count).contains("\x1b_Ga=T"));
    h.tui.stop();
}

#[test]
fn evicts_offscreen_kitty_images_when_decoded_raster_memory_exceeds_the_cache_quota() {
    let mut h = AltHarness::new(20.0, 1.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let lines: Vec<String> = (0..4)
        .map(|index| {
            register(&h, 600 + index, 2.0, 1.0, 3840.0, 2160.0);
            kitty_line(600 + index, 2.0, 1.0)
        })
        .collect();
    let count_images = lines.len();
    install_primary_view(&mut h, lines);
    h.start();
    for _ in 1..count_images {
        h.tui.scroll_by(1);
        h.wait_for_render();
    }
    assert!(
        h.writes_since(0)
            .iter()
            .any(|data| data.contains(&delete_kitty_image(600)))
    );
    h.tui.stop();
}

fn overlay_at(row: i64, col: i64, width: i64) -> Option<OverlayOptions> {
    Some(OverlayOptions {
        row: Some(SizeValue::Abs(row)),
        col: Some(SizeValue::Abs(col)),
        width: Some(SizeValue::Abs(width)),
        ..Default::default()
    })
}

#[test]
fn keeps_a_fullscreen_image_beside_an_overlay_that_shares_its_rows() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let image = kitty_line(11591, 4.0, 3.0);
    register(&h, 11591, 4.0, 3.0, 100.0, 100.0);
    h.tui.set_layout_root(Some(static_component(&[
        "top", &image, "", "", "after", "",
    ])));
    h.start();

    let count = h.log_len();
    h.tui.show_overlay(
        static_component(&["SIDE", "SIDE", "SIDE", "SIDE"]),
        overlay_at(1, 10, 8),
    );
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    assert!(
        writes.contains("\x1b_Ga=p,q=2"),
        "the image is placed again after the redraw"
    );
    assert!(writes.contains("i=11591"));
    assert_eq!(
        h.viewport()[2]
            .chars()
            .skip(10)
            .collect::<String>()
            .trim_end(),
        "SIDE"
    );
    h.tui.stop();
}

#[test]
fn removes_kitty_placements_in_fullscreen_mode_while_an_overlay_covers_them() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.set_images(Some(ImageProtocol::Kitty));
    let image = kitty_line(11586, 4.0, 3.0);
    register(&h, 11586, 4.0, 3.0, 100.0, 100.0);
    h.tui.set_layout_root(Some(static_component(&[
        "top", &image, "", "", "after", "",
    ])));
    h.start();

    let count = h.log_len();
    let overlay = h
        .tui
        .show_overlay(static_component(&["PANEL"]), overlay_at(2, 1, 8));
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    assert!(
        writes.contains("\x1b_Ga=d,d=a,q=2\x1b\\"),
        "visible placements are deleted"
    );
    assert!(
        !writes.contains("i=11586"),
        "the covered image is not placed again"
    );
    assert_eq!(h.viewport()[2].trim_end(), " PANEL");

    let count = h.log_len();
    h.tui.overlay_hide(overlay);
    h.wait_for_render();
    let writes = h.joined_writes_since(count);
    assert!(
        writes.contains("\x1b_Ga=p,q=2"),
        "the uploaded image is placed again"
    );
    assert!(
        !writes.contains("\x1b_Ga=T"),
        "the image data is not uploaded again"
    );
    h.tui.stop();
}

fn exit_fixture() -> (Rc<RefCell<ProcessTerminal<FakeHost>>>, TuiAltScreen) {
    let terminal = Rc::new(RefCell::new(ProcessTerminal::new(FakeHost::with_env(&[(
        "TERM",
        "xterm-256color",
    )]))));
    let env_host = Rc::new(FakeHost::with_env(&[("TERM", "xterm-256color")]));
    let env = TuiEnv {
        host: env_host.clone(),
        images: Rc::new(RefCell::new(pixy_tui::terminal_image::TerminalImages::new())),
    };
    let erased: Rc<RefCell<dyn Terminal>> = terminal.clone();
    let tui = TuiAltScreen::new(
        erased,
        env,
        key_context_for(env_host, Default::default()),
        Some(false),
        None,
        AltScreenOptions {
            mouse: Some(true),
            ..Default::default()
        },
    );
    (terminal, tui)
}

fn terminal_output(terminal: &Rc<RefCell<ProcessTerminal<FakeHost>>>) -> String {
    let terminal = terminal.borrow();
    let host = terminal.host();
    format!(
        "{}{}",
        host.writes().concat(),
        host.sync_writes.borrow().concat()
    )
}

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[test]
fn restores_terminal_modes_when_the_process_exits_without_stop() {
    let (terminal, mut tui) = exit_fixture();
    tui.start();
    tui.restore_on_exit();
    let output = terminal_output(&terminal);
    for sequence in [
        "\x1b[?1006l",
        "\x1b[?1004l",
        "\x1b[?1003l",
        "\x1b[?1000l",
        "\x1b[<u",
        "\x1b[?2004l",
    ] {
        assert_eq!(count(&output, sequence), 1, "{sequence:?}");
    }
    assert!(
        output.find("\x1b[<u") < output.find("\x1b[?1049l"),
        "Kitty pop must precede leaving alt screen"
    );
    assert!(output.ends_with("\x1b[?1049l\x1b[?25h"));
}

#[test]
fn does_not_restore_twice_after_a_normal_stop() {
    let (terminal, mut tui) = exit_fixture();
    tui.start();
    tui.stop_with_options(TuiStopOptions {
        preserve_screen: true,
    });
    tui.restore_on_exit();
    let output = terminal_output(&terminal);
    for sequence in [
        "\x1b[?1006l",
        "\x1b[?1004l",
        "\x1b[<u",
        "\x1b[?2004l",
        "\x1b[?1049l",
    ] {
        assert_eq!(count(&output, sequence), 1, "{sequence:?}");
    }
}
