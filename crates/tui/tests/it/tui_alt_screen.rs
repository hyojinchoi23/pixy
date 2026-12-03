use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::components::mouse_region::MouseRegion;
use pixy_tui::components::scroll_view::ScrollViewOptions;
use pixy_tui::components::select_list::{SelectList, SelectListLayoutOptions};
use pixy_tui::keybindings::{KeyIds, KeybindingsConfig};
use pixy_tui::layout_node::{ScrollbarMode, StackBasis};
use pixy_tui::native_platform::Platform;
use pixy_tui::tui::{
    CURSOR_MARKER, Component, OverlayOptions, TuiMouseEvent, TuiMouseEventResult, TuiMouseEventType,
};
use pixy_tui::tui_alt_screen::AltScreenOptions;
use pixy_tui::wheel_scroll::WheelScrollLines;

use crate::alt_support::{
    AltHarness, dock_layout, entry, hstack, numbered_lines, opts, scroll_view, strs, text,
    view_options, vstack,
};
use crate::components_support::{key_context, shared};
use crate::editor_support::{MockProvider, item as completion_item, suggestions};
use crate::select_list::{item, test_theme};
use crate::virtual_terminal::{FakeHost, TestComponent, comp, from_fn};

const OSC133_ZONE_START: &str = "\x1b]133;A\x07";

fn select_list(count: usize, visible: i64) -> Rc<RefCell<SelectList>> {
    let items = (0..count)
        .map(|index| item(&format!("item-{index}"), &format!("item-{index}"), None))
        .collect();
    shared(SelectList::new(
        key_context(),
        items,
        visible,
        test_theme(),
        SelectListLayoutOptions::default(),
    ))
    .0
}

#[test]
fn does_not_leak_cursor_markers_while_selecting_after_the_caret() {
    let mut h = AltHarness::with(
        20.0,
        4.0,
        AltScreenOptions {
            copy_on_select: Some(false),
            ..Default::default()
        },
    );
    h.tui
        .add_child(from_fn(|_| vec![format!("ab{CURSOR_MARKER}cdefghij")]));
    h.start();
    let count = h.log_len();

    h.send_input("\x1b[<0;5;1M");
    h.send_input("\x1b[<32;7;1M");
    h.wait_for_render();

    let output = h.joined_writes_since(count);
    assert!(
        output.contains("\x1b[7m"),
        "dragged text should be highlighted"
    );
    assert!(
        !output.contains(CURSOR_MARKER),
        "internal cursor markers must not reach the terminal"
    );
    h.send_input("\x1b[<0;7;1m");
    h.tui.stop();
}

#[test]
fn renders_a_terminal_height_viewport_and_preserves_manual_scroll_position() {
    let mut h = AltHarness::new(20.0, 4.0);
    let (content, content_ref) = text(&numbered_lines(10));
    h.tui.add_child(content_ref);
    h.start();

    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 7", "line 8", "line 9", "line 10"])
    );
    assert!(h.tui.is_following_output());

    h.send_input("\x1b[<64;1;1M");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 6", "line 7", "line 8", "line 9"])
    );
    assert_eq!(h.tui.viewport_top(), 5);
    assert!(!h.tui.is_following_output());

    content.borrow_mut().set_text(&numbered_lines(12));
    h.tui.request_render(false);
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 6", "line 7", "line 8", "line 9"])
    );
    h.tui.stop();
}

#[test]
fn shows_a_clickable_jump_to_end_indicator_on_the_transcripts_last_row_while_scrolled_up() {
    let mut h = AltHarness::with(
        30.0,
        6.0,
        AltScreenOptions {
            scroll_to_end_indicator: Some(Rc::new(|| "\x1b[7m ↓ Jump to end \x1b[27m".to_string())),
            ..Default::default()
        },
    );
    let (_, content) = text(&numbered_lines(8));
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, true, true));
    let (_, dock) = text("editor\nfooter");
    h.tui.set_layout_root(Some(dock_layout(
        transcript_ref,
        dock,
        StackBasis::Auto,
        None,
    )));
    h.start();
    assert!(!h.viewport_contains("Jump to end"));

    h.send_input("\x1b[<64;1;1M");
    h.wait_for_render();
    assert!(!transcript.borrow().is_following_end());
    assert_eq!(h.viewport()[3], "line 7  ↓ Jump to end         ");
    assert_eq!(h.viewport()[4].trim_end(), "editor");

    h.send_input("\x1b[<0;2;4M");
    h.send_input("\x1b[<0;2;4m");
    h.wait_for_render();
    assert!(!transcript.borrow().is_following_end());

    h.send_input("\x1b[<0;15;4M");
    h.send_input("\x1b[<0;15;4m");
    h.wait_for_render();
    assert!(transcript.borrow().is_following_end());
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 5", "line 6", "line 7", "line 8", "editor", "footer"])
    );
    h.tui.stop();
}

#[test]
fn keeps_the_jump_to_end_indicator_centered_as_the_auto_scrollbar_hides_and_reappears() {
    let label = " ↓ Jump to latest message · End ";
    let mut h = AltHarness::with(
        80.0,
        6.0,
        AltScreenOptions {
            scroll_to_end_indicator: Some(Rc::new(move || label.to_string())),
            ..Default::default()
        },
    );
    let (_, content) = text(&numbered_lines(20));
    let (transcript, transcript_ref) = scroll_view(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_hide_delay_ms: Some(0.0),
            ..view_options(&h, true, true)
        },
    );
    h.tui.set_layout_root(Some(transcript_ref));
    h.start();

    h.send_input("\x1b[<64;80;1M");
    h.wait_for_render();
    assert!(transcript.borrow().is_scrollbar_visible());
    assert!(!transcript.borrow().is_following_end());
    let scroll_top = transcript.borrow().scroll_top();
    let column_of = |h: &AltHarness| {
        h.viewport()[5]
            .find(label)
            .map(|byte| h.viewport()[5][..byte].chars().count())
    };
    let visible_column = column_of(&h);

    h.send_input("\x1b[<35;79;1M");
    h.wait_for_render();
    assert!(!transcript.borrow().is_scrollbar_visible());
    assert_eq!(transcript.borrow().scroll_top(), scroll_top);
    let hidden_column = column_of(&h);

    h.send_input("\x1b[<35;80;1M");
    h.wait_for_render();
    assert!(transcript.borrow().is_scrollbar_visible());
    assert_eq!(transcript.borrow().scroll_top(), scroll_top);
    let revealed_column = column_of(&h);

    assert_eq!(
        [visible_column, hidden_column, revealed_column],
        [Some(24), Some(24), Some(24)]
    );
    h.tui.stop();
}

#[test]
fn leaves_the_scrollbar_visible_and_clickable_when_the_jump_to_end_indicator_spans_the_transcript()
{
    let mut h = AltHarness::with(
        30.0,
        6.0,
        AltScreenOptions {
            scroll_to_end_indicator: Some(Rc::new(|| "↓".repeat(30))),
            ..Default::default()
        },
    );
    let (_, content) = text(&numbered_lines(12));
    let (transcript, transcript_ref) = scroll_view(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Always),
            ..view_options(&h, true, true)
        },
    );
    let (_, dock) = text("editor\nfooter");
    h.tui.set_layout_root(Some(dock_layout(
        transcript_ref,
        dock,
        StackBasis::Auto,
        None,
    )));
    h.start();

    h.send_input("\x1b[<64;1;1M");
    h.wait_for_render();
    assert!(!transcript.borrow().is_following_end());

    assert_eq!(h.viewport()[3], format!("{}┃", "↓".repeat(29)));
    h.send_input("\x1b[<0;30;4M");
    h.send_input("\x1b[<0;30;4m");
    h.wait_for_render();
    assert!(!transcript.borrow().is_following_end());
    h.tui.stop();
}

#[test]
fn never_shows_the_jump_to_end_indicator_for_a_primary_scroll_view_without_follow_end() {
    let mut h = AltHarness::with(
        30.0,
        3.0,
        AltScreenOptions {
            scroll_to_end_indicator: Some(Rc::new(|| " ↓ Jump to end ".to_string())),
            ..Default::default()
        },
    );
    let (_, content) = text("one\ntwo\nthree\nfour\nfive");
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, false, true));
    h.tui.set_layout_root(Some(transcript_ref));
    h.start();

    assert!(!transcript.borrow().is_following_end());
    assert!(!h.viewport_contains("Jump to end"));
    h.tui.stop();
}

#[test]
fn keeps_an_explicit_dock_fixed_while_the_transcript_scrolls() {
    let mut h = AltHarness::new(20.0, 6.0);
    let (transcript_text, content) = text(&numbered_lines(8));
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, true, true));
    let dock = vstack(vec![
        entry(text("editor").1, opts(None, None, None, None)),
        entry(text("footer").1, opts(None, None, None, None)),
    ]);
    h.tui.set_layout_root(Some(dock_layout(
        transcript_ref,
        dock,
        StackBasis::Auto,
        None,
    )));
    h.start();

    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 5", "line 6", "line 7", "line 8", "editor", "footer"])
    );

    h.send_input("\x1b[<64;1;6M");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 4", "line 5", "line 6", "line 7", "editor", "footer"])
    );
    assert!(!transcript.borrow().is_following_end());

    transcript_text.borrow_mut().set_text(&numbered_lines(10));
    h.tui.request_render(false);
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 4", "line 5", "line 6", "line 7", "editor", "footer"])
    );

    h.tui.scroll_to_bottom();
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 7", "line 8", "line 9", "line 10", "editor", "footer"])
    );
    h.tui.stop();
}

#[test]
fn invalidates_overlays_with_an_explicit_layout_root() {
    let mut h = AltHarness::new(80.0, 24.0);
    let invalidated = Rc::new(Cell::new(false));
    struct Probe(Rc<Cell<bool>>);
    impl Component for Probe {
        fn render(&mut self, _width: i64) -> pixy_tui::tui::RenderedLines {
            pixy_tui::tui::rendered(vec!["overlay".to_string()])
        }

        fn invalidate(&mut self) {
            self.0.set(true);
        }
    }
    let overlay = shared(Probe(Rc::clone(&invalidated))).1;
    h.tui.set_layout_root(Some(text("root").1));
    h.tui.show_overlay(overlay, None);

    h.tui.invalidate_all();

    assert!(invalidated.get());
    h.tui.stop();
}

#[test]
fn routes_wheel_input_to_the_scroll_view_under_the_pointer() {
    let mut h = AltHarness::new(20.0, 4.0);
    let (_, left_content) = text("a1\na2\na3\na4\na5\na6\na7");
    let (left, left_ref) = scroll_view(left_content, view_options(&h, true, true));
    let (_, right_content) = text("b1\nb2\nb3\nb4\nb5\nb6\nb7");
    let (right, right_ref) = scroll_view(right_content, view_options(&h, true, false));
    h.tui.set_layout_root(Some(hstack(vec![
        entry(
            left_ref,
            opts(Some(StackBasis::Fixed(10)), None, Some(0), None),
        ),
        entry(
            right_ref,
            opts(Some(StackBasis::Fixed(10)), None, Some(0), None),
        ),
    ])));
    h.start();

    h.send_input("\x1b[<64;15;1M");
    h.wait_for_render();
    assert_eq!(left.borrow().scroll_top(), 3);
    assert_eq!(right.borrow().scroll_top(), 2);
    assert_eq!(
        h.viewport_trimmed(),
        strs(&[
            "a4        b3",
            "a5        b4",
            "a6        b5",
            "a7        b6"
        ])
    );
    h.tui.stop();
}

#[test]
fn scrolls_without_re_rendering_components_until_content_changes() {
    let mut h = AltHarness::new(20.0, 4.0);
    let (content, content_ref) = text(&numbered_lines(10));
    let renders = Rc::new(Cell::new(0));
    let counted = {
        let renders = Rc::clone(&renders);
        from_fn(move |width| {
            renders.set(renders.get() + 1);
            content_ref.borrow_mut().render(width).as_ref().clone()
        })
    };
    let (_, counted_view) = scroll_view(counted, view_options(&h, true, true));
    h.tui.set_layout_root(Some(counted_view));
    h.start();
    let initial_renders = renders.get();

    h.send_input("\x1b[<64;1;1M");
    h.wait_for_render();
    h.tui.scroll_by(-1);
    h.wait_for_render();
    assert_eq!(renders.get(), initial_renders);
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 5", "line 6", "line 7", "line 8"])
    );

    content.borrow_mut().set_text("changed");
    h.tui.request_render(false);
    h.wait_for_render();
    assert!(renders.get() > initial_renders);
    assert_eq!(h.viewport()[0].trim_end(), "changed");
    h.tui.stop();
}

#[test]
fn scrolls_faster_while_alt_is_held_during_wheel_input() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text(&numbered_lines(12)).1);
    h.start();
    assert_eq!(h.tui.viewport_top(), 8);

    h.send_input("\x1b[<72;1;1M");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 3);
    h.tui.stop();
}

#[test]
fn does_not_vertically_redispatch_misses_through_horizontal_layout_containers() {
    let mut h = AltHarness::new(20.0, 2.0);
    let selections = Rc::new(Cell::new(0));
    let list = select_list(2, 2);
    {
        let selections = Rc::clone(&selections);
        list.borrow_mut().on_select = Some(Box::new(move |_| selections.set(selections.get() + 1)));
    }
    let list_ref: pixy_tui::tui::ComponentRef = list;
    h.tui.set_layout_root(Some(hstack(vec![
        entry(
            list_ref,
            opts(Some(StackBasis::Fixed(10)), None, None, None),
        ),
        entry(
            text("plain").1,
            opts(Some(StackBasis::Fixed(10)), None, None, None),
        ),
    ])));
    h.start();

    h.send_input("\x1b[<0;15;1M");
    h.send_input("\x1b[<0;15;1m");
    h.wait_for_render();
    assert_eq!(selections.get(), 0);
    h.tui.stop();
}

#[test]
fn uses_button_motion_tracking_inside_terminal_multiplexers() {
    let direct_host = FakeHost::with_env(&[("TERM", "xterm-256color")]);
    let mut direct = AltHarness::with_host(80.0, 24.0, direct_host);
    direct.tui.start();
    assert!(direct.all_writes().contains("\x1b[?1003h"));
    direct.tui.stop();

    let cases: [(&str, &[(&str, &str)]); 5] = [
        (
            "tmux environment",
            &[
                ("TMUX", "/tmp/tmux/default,1,0"),
                ("TERM", "xterm-256color"),
            ],
        ),
        ("tmux TERM", &[("TERM", "tmux-256color")]),
        (
            "Zellij environment",
            &[("ZELLIJ", "0"), ("TERM", "xterm-256color")],
        ),
        (
            "Screen environment",
            &[("STY", "123.session"), ("TERM", "xterm-256color")],
        ),
        ("Screen TERM", &[("TERM", "screen-256color")]),
    ];
    for (name, environment) in cases {
        let mut h = AltHarness::with_host(80.0, 24.0, FakeHost::with_env(environment));
        h.tui.start();
        let writes = h.all_writes();
        assert!(
            writes.contains("\x1b[?1002h"),
            "{name} should enable button-motion tracking"
        );
        assert!(
            !writes.contains("\x1b[?1003h"),
            "{name} should not enable all-motion tracking"
        );
        assert!(
            writes.contains("\x1b[?1006h"),
            "{name} should enable SGR mouse encoding"
        );
        h.tui.stop();
    }
}

#[test]
fn invokes_the_right_click_paste_handler_only_on_windows_outside_terminals_that_paste_on_right_click()
 {
    let pastes = Rc::new(Cell::new(0));
    let counter = Rc::clone(&pastes);
    let mut h = AltHarness::with(
        80.0,
        24.0,
        AltScreenOptions {
            on_right_click_paste: Some(Rc::new(move || counter.set(counter.get() + 1))),
            ..Default::default()
        },
    );
    h.host.platform.set(Platform::Win32);
    h.tui.start();
    h.send_input("\x1b[<2;1;1M");
    h.send_input("\x1b[<2;1;1m");
    assert_eq!(pastes.get(), 1);

    h.host.set_env("TERM_PROGRAM", Some("vscode"));
    h.send_input("\x1b[<2;1;1M");
    assert_eq!(pastes.get(), 1);

    h.host.set_env("TERM_PROGRAM", Some("Tabby"));
    h.send_input("\x1b[<2;1;1M");
    assert_eq!(pastes.get(), 1);

    h.host.platform.set(Platform::Linux);
    h.host.set_env("TERM_PROGRAM", None);
    h.send_input("\x1b[<2;1;1M");
    assert_eq!(pastes.get(), 1);
    h.tui.stop();
}

#[test]
fn reveals_an_auto_scrollbar_when_the_pointer_enters_its_hidden_track() {
    let mut h = AltHarness::new(10.0, 5.0);
    let (_, content) = text(&numbered_lines(20));
    let (scroll, scroll_ref) = scroll_view(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Auto),
            scrollbar_hide_delay_ms: Some(20.0),
            ..view_options(&h, false, true)
        },
    );
    h.tui.set_layout_root(Some(scroll_ref));
    h.start();
    assert!(!scroll.borrow().is_scrollbar_visible());

    h.send_input("\x1b[<35;10;3M");
    h.wait_for_render();
    assert!(scroll.borrow().is_scrollbar_visible());
    assert!(scroll.borrow().is_scrollbar_active());
    assert!(h.viewport().iter().any(|line| line.contains(['│', '█'])));

    h.send_input("\x1b[<35;9;3M");
    h.advance(40.0);
    assert!(!scroll.borrow().is_scrollbar_visible());
    h.tui.stop();
}

#[test]
fn jumps_to_a_scrollbar_track_position_and_continues_dragging_from_there() {
    let mut h = AltHarness::new(10.0, 10.0);
    let (_, content) = text(&numbered_lines(50));
    let (scroll, scroll_ref) = scroll_view(
        content,
        ScrollViewOptions {
            scrollbar: Some(ScrollbarMode::Always),
            ..view_options(&h, false, true)
        },
    );
    h.tui.set_layout_root(Some(scroll_ref));
    h.start();
    assert_eq!(scroll.borrow().scroll_top(), 0);

    h.send_input("\x1b[<0;10;6M");
    h.wait_for_render();
    assert_eq!(scroll.borrow().scroll_top(), 20);

    h.send_input("\x1b[<32;10;10M");
    h.wait_for_render();
    assert_eq!(scroll.borrow().scroll_top(), 40);

    h.send_input("\x1b[<0;10;10m");
    h.wait_for_render();
    assert!(!h.all_writes().contains("\x1b]52;c;"));
    h.tui.stop();
}

#[test]
fn applies_runtime_wheel_line_count_updates() {
    let mut h = AltHarness::with(
        20.0,
        4.0,
        AltScreenOptions {
            wheel_scroll_lines: Some(WheelScrollLines::Fixed(3.0)),
            ..Default::default()
        },
    );
    let deltas: Rc<RefCell<Vec<Option<f64>>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&deltas);
    let region = shared(MouseRegion::new(
        text("wheel target").1,
        Box::new(move |event: &TuiMouseEvent| {
            if event.kind != TuiMouseEventType::Wheel {
                return None;
            }
            sink.borrow_mut().push(event.wheel_delta);
            Some(TuiMouseEventResult {
                handled: true,
                ..Default::default()
            })
        }),
    ))
    .1;
    h.tui.add_child(region);
    h.start();
    h.send_input("\x1b[<64;1;1M");
    h.tui.set_wheel_scroll_lines(WheelScrollLines::Fixed(2.0));
    h.send_input("\x1b[<65;1;1M");
    h.send_input("\x1b[<72;1;1M");
    assert_eq!(*deltas.borrow(), vec![Some(-3.0), Some(2.0), Some(-10.0)]);
    h.tui.stop();
}

#[test]
fn chains_unused_wheel_delta_to_an_outer_scroll_view() {
    let mut h = AltHarness::with(
        20.0,
        4.0,
        AltScreenOptions {
            wheel_scroll_lines: Some(WheelScrollLines::Fixed(3.0)),
            ..Default::default()
        },
    );
    let (inner, inner_ref) = scroll_view(
        text("i1\ni2\ni3\ni4\ni5\ni6").1,
        view_options(&h, false, false),
    );
    let (_, tail) = text("tail1\ntail2\ntail3\ntail4\ntail5");
    let (outer, outer_ref) = scroll_view(
        vstack(vec![
            entry(
                inner_ref,
                opts(Some(StackBasis::Fixed(2)), None, None, None),
            ),
            entry(tail, opts(None, None, None, None)),
        ]),
        view_options(&h, false, true),
    );
    h.tui.set_layout_root(Some(outer_ref));
    h.start();

    h.send_input("\x1b[<65;1;1M");
    h.wait_for_render();
    assert_eq!(inner.borrow().scroll_top(), 3);
    assert_eq!(outer.borrow().scroll_top(), 0);

    h.send_input("\x1b[<65;1;1M");
    h.wait_for_render();
    assert_eq!(inner.borrow().scroll_top(), 4);
    assert_eq!(outer.borrow().scroll_top(), 2);
    h.tui.stop();
}

#[test]
fn supports_configurable_keyboard_viewport_navigation_with_four_rows_of_page_overlap() {
    let mut h = AltHarness::new(20.0, 8.0);
    h.tui.add_child(text(&numbered_lines(12)).1);
    h.start();

    h.send_input("\x1b[57421u");
    h.send_input("\x1b[57421;1:3u");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&[
            "line 1", "line 2", "line 3", "line 4", "line 5", "line 6", "line 7", "line 8"
        ])
    );

    h.send_input("\x1b[57422u");
    h.send_input("\x1b[57422;1:3u");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&[
            "line 5", "line 6", "line 7", "line 8", "line 9", "line 10", "line 11", "line 12"
        ])
    );

    h.send_input("\x1b[7^");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&[
            "line 1", "line 2", "line 3", "line 4", "line 5", "line 6", "line 7", "line 8"
        ])
    );

    h.send_input("\x1b[8^");
    h.wait_for_render();
    assert_eq!(
        h.viewport_trimmed(),
        strs(&[
            "line 5", "line 6", "line 7", "line 8", "line 9", "line 10", "line 11", "line 12"
        ])
    );
    h.tui.stop();
}

fn user_bindings(entries: &[(&str, &str)]) -> KeybindingsConfig {
    let mut user = KeybindingsConfig::new();
    for (id, key) in entries {
        user.insert(id, Some(KeyIds::One((*key).to_string())));
    }
    user
}

#[test]
fn scrolls_the_transcript_by_half_a_page_with_custom_bindings() {
    let mut h = AltHarness::with_keybindings(
        20.0,
        10.0,
        user_bindings(&[
            ("tui.altScreen.halfPageUp", "ctrl+u"),
            ("tui.altScreen.halfPageDown", "ctrl+d"),
        ]),
    );
    h.tui.add_child(text(&numbered_lines(30)).1);
    h.start();
    assert_eq!(h.tui.viewport_top(), 20);

    h.send_input("\x15");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 15);

    h.send_input("\x04");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 20);
    h.tui.stop();
}

#[test]
fn scrolls_the_transcript_by_one_line_with_custom_bindings() {
    let mut h = AltHarness::with_keybindings(
        20.0,
        10.0,
        user_bindings(&[
            ("tui.altScreen.lineUp", "ctrl+y"),
            ("tui.altScreen.lineDown", "ctrl+e"),
        ]),
    );
    h.tui.add_child(text(&numbered_lines(30)).1);
    h.start();
    assert_eq!(h.tui.viewport_top(), 20);

    h.send_input("\x19");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 19);

    h.send_input("\x05");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 20);
    h.tui.stop();
}

#[test]
fn routes_home_and_end_to_the_focused_component_and_ctrl_home_end_to_the_transcript() {
    let mut h = AltHarness::new(20.0, 6.0);
    let (_, content) = text(&numbered_lines(12));
    let (transcript, transcript_ref) = scroll_view(content, view_options(&h, true, true));
    let editor = TestComponent::input_recorder();
    editor.borrow_mut().set_lines(vec!["editor".to_string()]);
    h.tui.set_layout_root(Some(dock_layout(
        transcript_ref,
        comp(&editor),
        StackBasis::Fixed(1),
        Some(0),
    )));
    h.tui.set_focus(Some(comp(&editor)));
    h.start();

    let bottom = transcript.borrow().scroll_top();
    assert!(bottom > 0);

    let editor_keys = ["\x1bOH", "\x1b[F", "\x1b[57423u", "\x1b[5;5~", "\x1b[6;5~"];
    for input in editor_keys {
        h.send_input(input);
    }
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), bottom);
    assert_eq!(editor.borrow().inputs, strs(&editor_keys));

    h.send_input("\x1b[1;5H");
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), 0);

    h.send_input("\x1b[1;5F");
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), bottom);
    assert!(transcript.borrow().is_following_end());

    h.send_input("\x1b[57423;5u");
    h.send_input("\x1b[57423;5:3u");
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), 0);

    h.send_input("\x1b[6~");
    h.wait_for_render();
    assert_eq!(transcript.borrow().scroll_top(), 1);
    assert_eq!(editor.borrow().inputs, strs(&editor_keys));
    h.tui.stop();
}

#[test]
fn jumps_between_osc_133_semantic_prompt_markers() {
    let mut h = AltHarness::new(20.0, 3.0);
    let document = (1..=4)
        .flat_map(|message| {
            [
                format!("{OSC133_ZONE_START}message {message}"),
                "detail".to_string(),
            ]
        })
        .collect::<Vec<_>>()
        .join("\n");
    h.tui.add_child(text(&document).1);
    h.start();
    assert_eq!(h.tui.viewport_top(), 5);

    h.send_input("\x1b[57419;6u");
    h.send_input("\x1b[57419;6:3u");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 4);
    assert_eq!(h.viewport()[0].trim_end(), "message 3");

    h.send_input("\x1b[1;6A");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 2);
    assert_eq!(h.viewport()[0].trim_end(), "message 2");

    h.send_input("\x1b[57420;6u");
    h.send_input("\x1b[57420;6:3u");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 4);
    assert_eq!(h.viewport()[0].trim_end(), "message 3");

    h.send_input("\x1b[1;6B");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 5);
    assert_eq!(h.viewport()[1].trim_end(), "message 4");
    assert!(h.tui.is_following_output());
    h.tui.stop();
}

#[test]
fn ignores_horizontal_trackpad_wheel_events() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text(&numbered_lines(8)).1);
    h.start();

    h.send_input("\x1b[<66;1;1M");
    h.send_input("\x1b[<67;1;1M");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), 4);
    assert_eq!(
        h.viewport_trimmed(),
        strs(&["line 5", "line 6", "line 7", "line 8"])
    );
    h.tui.stop();
}

#[test]
fn dispatches_clicks_to_nested_mouse_regions_without_breaking_drag_selection() {
    let mut h = AltHarness::new(20.0, 2.0);
    let clicks = Rc::new(Cell::new(0));
    let counter = Rc::clone(&clicks);
    let region = shared(MouseRegion::new(
        text("clickable\nselectable").1,
        Box::new(move |event: &TuiMouseEvent| {
            if event.kind != TuiMouseEventType::Click {
                return None;
            }
            counter.set(counter.get() + 1);
            Some(TuiMouseEventResult {
                handled: true,
                ..Default::default()
            })
        }),
    ))
    .1;
    h.tui.add_child(region);
    h.start();

    h.send_input("\x1b[<0;2;1M");
    h.send_input("\x1b[<0;2;1m");
    h.wait_for_render();
    assert_eq!(clicks.get(), 1);

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();
    assert_eq!(clicks.get(), 1);
    assert!(h.all_writes().contains("\x1b]52;c;"));
    h.tui.stop();
}

#[test]
fn scrolls_the_transcript_on_wheel_input_a_focused_overlay_does_not_handle() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.tui.add_child(text(&numbered_lines(12)).1);
    let overlay = TestComponent::focusable(&["overlay"]);
    h.start();
    let top_before = h.tui.viewport_top();
    h.tui.show_overlay(
        comp(&overlay),
        Some(OverlayOptions {
            anchor: Some(pixy_tui::tui::OverlayAnchor::TopLeft),
            width: Some(pixy_tui::tui::SizeValue::Abs(10)),
            ..Default::default()
        }),
    );
    h.wait_for_render();
    assert!(overlay.borrow().focused);

    h.send_input("\x1b[<64;3;1M");
    h.wait_for_render();
    assert!(h.tui.viewport_top() < top_before);
    assert!(overlay.borrow().inputs.is_empty());
    h.tui.stop();
}

#[test]
fn focuses_and_captures_drag_gestures_for_mouse_aware_components() {
    struct Control(Rc<RefCell<Vec<TuiMouseEventType>>>);
    impl Component for Control {
        fn render(&mut self, _width: i64) -> pixy_tui::tui::RenderedLines {
            pixy_tui::tui::rendered(vec!["control".to_string()])
        }

        fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<pixy_tui::tui::MouseResponse> {
            self.0.borrow_mut().push(event.kind);
            Some(pixy_tui::tui::MouseResponse::Result(
                if event.kind == TuiMouseEventType::Press {
                    TuiMouseEventResult {
                        handled: true,
                        capture: true,
                        focus: true,
                        render: None,
                    }
                } else {
                    TuiMouseEventResult {
                        handled: true,
                        ..Default::default()
                    }
                },
            ))
        }
    }
    let mut h = AltHarness::new(20.0, 2.0);
    let events = Rc::new(RefCell::new(Vec::new()));
    let component = shared(Control(Rc::clone(&events))).1;
    h.tui.add_child(Rc::clone(&component));
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;5;2M");
    h.send_input("\x1b[<0;5;2m");
    h.wait_for_render();

    assert_eq!(
        *events.borrow(),
        vec![
            TuiMouseEventType::Press,
            TuiMouseEventType::Drag,
            TuiMouseEventType::Release
        ]
    );
    assert!(
        h.tui
            .get_focused_component()
            .is_some_and(|focused| pixy_tui::tui::same_component(&focused, &component))
    );
    h.tui.stop();
}

#[test]
fn reports_consecutive_click_counts_to_component_owned_controls() {
    struct Control(Rc<RefCell<Vec<u32>>>);
    impl Component for Control {
        fn render(&mut self, _width: i64) -> pixy_tui::tui::RenderedLines {
            pixy_tui::tui::rendered(vec!["control".to_string()])
        }

        fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<pixy_tui::tui::MouseResponse> {
            match event.kind {
                TuiMouseEventType::Press => {
                    Some(pixy_tui::tui::MouseResponse::Result(TuiMouseEventResult {
                        handled: true,
                        ..Default::default()
                    }))
                }
                TuiMouseEventType::Click => {
                    self.0.borrow_mut().push(event.click_count.unwrap_or(0));
                    Some(pixy_tui::tui::MouseResponse::Result(TuiMouseEventResult {
                        handled: true,
                        ..Default::default()
                    }))
                }
                _ => None,
            }
        }
    }
    let mut h = AltHarness::new(20.0, 1.0);
    let counts = Rc::new(RefCell::new(Vec::new()));
    h.tui.add_child(shared(Control(Rc::clone(&counts))).1);
    h.start();

    for _ in 0..3 {
        h.send_input("\x1b[<0;1;1M");
        h.send_input("\x1b[<0;1;1m");
    }
    h.wait_for_render();
    assert_eq!(*counts.borrow(), vec![1, 2, 3]);
    h.tui.stop();
}

#[test]
fn does_not_rerender_for_handled_no_op_pointer_motion() {
    struct Hover(Rc<Cell<u32>>);
    impl Component for Hover {
        fn render(&mut self, _width: i64) -> pixy_tui::tui::RenderedLines {
            self.0.set(self.0.get() + 1);
            pixy_tui::tui::rendered(vec!["hover target".to_string()])
        }

        fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<pixy_tui::tui::MouseResponse> {
            (event.kind == TuiMouseEventType::Move).then(|| {
                pixy_tui::tui::MouseResponse::Result(TuiMouseEventResult {
                    handled: true,
                    ..Default::default()
                })
            })
        }
    }
    let mut h = AltHarness::new(20.0, 2.0);
    let renders = Rc::new(Cell::new(0));
    h.tui.add_child(shared(Hover(Rc::clone(&renders))).1);
    h.start();
    let rendered_before_motion = renders.get();
    let writes_before_motion = h.write_count();

    h.send_input("\x1b[<35;1;1M");
    h.wait_for_render();
    assert_eq!(renders.get(), rendered_before_motion);
    assert_eq!(h.write_count(), writes_before_motion);
    h.tui.stop();
}

#[test]
fn lets_mouse_aware_components_consume_wheel_events_before_viewport_scrolling() {
    let mut h = AltHarness::new(20.0, 3.0);
    let wheel_events = Rc::new(Cell::new(0));
    let counter = Rc::clone(&wheel_events);
    let region = shared(MouseRegion::new(
        text(&numbered_lines(8)).1,
        Box::new(move |event: &TuiMouseEvent| {
            if event.kind != TuiMouseEventType::Wheel {
                return None;
            }
            counter.set(counter.get() + 1);
            Some(TuiMouseEventResult {
                handled: true,
                ..Default::default()
            })
        }),
    ))
    .1;
    h.tui.add_child(region);
    h.start();
    let viewport_top = h.tui.viewport_top();

    h.send_input("\x1b[<64;1;1M");
    h.wait_for_render();
    assert_eq!(wheel_events.get(), 1);
    assert_eq!(h.tui.viewport_top(), viewport_top);
    h.tui.stop();
}

#[test]
fn restores_keyboard_state_before_leaving_alt_mode_and_prints_the_full_document() {
    use crate::virtual_terminal::TerminalLog;
    let mut h = AltHarness::new(20.0, 3.0);
    h.tui
        .add_child(text("first\nsecond\nthird\nfourth\nfifth\nsixth").1);
    h.start();
    h.tui.stop();

    let log = h.terminal.borrow().log.clone();
    let find_write = |needle: &str| {
        log.iter()
            .position(|entry| matches!(entry, TerminalLog::Write(data) if data.contains(needle)))
    };
    let start_index = log
        .iter()
        .position(|entry| *entry == TerminalLog::Start)
        .unwrap();
    let stop_index = log
        .iter()
        .position(|entry| *entry == TerminalLog::Stop)
        .unwrap();
    let alt_screen_enter_index = find_write("\x1b[?1049h").unwrap();
    let mouse_disable_index = find_write("\x1b[?1006l").unwrap();
    let main_screen_restore_index = find_write("\x1b[?1049l").unwrap();
    assert!(alt_screen_enter_index < start_index);
    assert!(mouse_disable_index < stop_index);
    assert!(main_screen_restore_index > stop_index);

    let TerminalLog::Write(restore) = &log[main_screen_restore_index] else {
        panic!("expected a write");
    };
    for word in ["first", "second", "third", "fourth", "fifth", "sixth"] {
        assert!(restore.contains(word), "{word}");
    }
    assert!(restore.find("first") < restore.find("sixth"));
}

#[test]
fn gives_viewport_keys_to_a_focused_overlay() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.tui.add_child(text(&numbered_lines(12)).1);
    let overlay = TestComponent::focusable(&["overlay"]);
    h.start();
    let top_before = h.tui.viewport_top();
    let handle = h.tui.show_overlay(comp(&overlay), None);
    h.wait_for_render();
    assert!(overlay.borrow().focused);

    let keys = ["\x1b[5~", "\x1b[6~", "\x1bOH", "\x1bOF"];
    for key in keys {
        h.send_input(key);
    }
    h.wait_for_render();

    assert_eq!(overlay.borrow().inputs, strs(&keys));
    assert_eq!(h.tui.viewport_top(), top_before);

    h.tui.overlay_hide(handle);
    h.wait_for_render();
    h.send_input("\x1b[5~");
    h.wait_for_render();
    assert!(h.tui.viewport_top() < top_before);
    h.tui.stop();
}

#[test]
fn keeps_viewport_scrolling_when_an_overlay_is_not_focused() {
    let mut h = AltHarness::new(20.0, 6.0);
    let editor = TestComponent::focusable(&["overlay"]);
    h.tui.add_child(text(&numbered_lines(12)).1);
    h.tui.set_focus(Some(comp(&editor)));
    h.start();
    let top_before = h.tui.viewport_top();

    let hidden = TestComponent::focusable(&["overlay"]);
    let hidden_handle = h.tui.show_overlay(comp(&hidden), None);
    h.tui.overlay_set_hidden(hidden_handle, true);
    let non_capturing = TestComponent::focusable(&["overlay"]);
    h.tui.show_overlay(
        comp(&non_capturing),
        Some(OverlayOptions {
            non_capturing: true,
            ..Default::default()
        }),
    );
    let unfocused = TestComponent::focusable(&["overlay"]);
    let unfocused_handle = h.tui.show_overlay(comp(&unfocused), None);
    h.tui.overlay_unfocus(unfocused_handle, None);
    h.wait_for_render();
    assert!(!non_capturing.borrow().focused);
    assert!(!unfocused.borrow().focused);

    h.send_input("\x1b[5~");
    h.send_input("\x1b[<64;10;3M");
    h.wait_for_render();
    assert!(h.tui.viewport_top() < top_before);
    assert!(non_capturing.borrow().inputs.is_empty());
    assert!(unfocused.borrow().inputs.is_empty());
    h.tui.stop();
}

#[test]
fn keeps_viewport_scrolling_while_transcript_search_is_focused() {
    let mut h = AltHarness::new(20.0, 6.0);
    h.tui.add_child(text(&numbered_lines(12)).1);
    h.start();
    let top_before = h.tui.viewport_top();

    h.send_input("\x1b[102;6u");
    h.wait_for_render();
    assert!(h.viewport_contains("↑ ↓"));

    h.send_input("\x1b[5~");
    h.send_input("\x1b[<64;1;4M");
    h.wait_for_render();
    assert!(h.tui.viewport_top() < top_before);
    assert!(h.viewport_contains("↑ ↓"));
    h.tui.stop();
}

#[test]
fn defers_viewport_keys_to_a_focused_list_instead_of_scrolling_the_transcript() {
    let mut h = AltHarness::new(20.0, 6.0);
    let list = select_list(12, 3);
    h.tui.add_child(text(&numbered_lines(12)).1);
    let list_ref: pixy_tui::tui::ComponentRef = list.clone();
    h.tui.add_child(Rc::clone(&list_ref));
    h.tui.set_focus(Some(list_ref));
    h.start();
    let top_before = h.tui.viewport_top();

    h.send_input("\x1b[6~");
    h.send_input("\x1b[1;5H");
    h.wait_for_render();
    assert_eq!(list.borrow().get_selected_item().unwrap().value, "item-3");
    assert_eq!(h.tui.viewport_top(), top_before);
    h.tui.stop();
}

#[test]
fn gives_viewport_keys_back_to_the_transcript_when_editor_autocomplete_closes_hash_7629() {
    let mut h = AltHarness::new(40.0, 8.0);
    let (editor, editor_ref) = h.editor();
    let submitted = Rc::new(RefCell::new(String::new()));
    let sink = Rc::clone(&submitted);
    editor
        .borrow_mut()
        .set_on_submit(Some(Box::new(move |text: &str| {
            *sink.borrow_mut() = text.to_string();
        })));
    editor
        .borrow_mut()
        .set_autocomplete_provider(MockProvider::new(|_, _, _, _| {
            suggestions(
                "/",
                (0..12)
                    .map(|index| {
                        completion_item(&format!("/command-{index}"), &format!("command-{index}"))
                    })
                    .collect(),
            )
        }));
    h.tui.add_child(text(&numbered_lines(30)).1);
    h.tui.add_child(editor_ref.clone());
    h.tui.set_focus(Some(editor_ref));
    h.start();

    h.send_input("/");
    h.wait_for_render();
    assert!(editor.borrow().is_showing_autocomplete());
    let top_with_menu = h.tui.viewport_top();
    h.send_input("\x1b[6~");
    h.wait_for_render();
    assert_eq!(h.tui.viewport_top(), top_with_menu);

    h.send_input("\r");
    h.wait_for_render();
    assert_eq!(*submitted.borrow(), "/command-5");
    assert!(!editor.borrow().is_showing_autocomplete());
    let top_without_menu = h.tui.viewport_top();
    h.send_input("\x1b[5~");
    h.wait_for_render();
    assert!(h.tui.viewport_top() < top_without_menu);
    h.tui.stop();
}
