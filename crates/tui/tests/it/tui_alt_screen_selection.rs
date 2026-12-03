use std::cell::RefCell;
use std::rc::Rc;

use base64::Engine;
use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::components::select_list::{SelectList, SelectListLayoutOptions};
use pixy_tui::components::settings_list::{
    SettingItem, SettingsList, SettingsListOptions, SubmenuDone, SubmenuFactory,
};
use pixy_tui::terminal_image::hyperlink;
use pixy_tui::tui::{
    Component, ComponentRef, Container, MouseResponse, OverlayAnchor, OverlayOptions,
    RenderedLines, SizeValue, TuiMouseEvent, render_fake_cursor, same_component,
};
use pixy_tui::tui_alt_screen::{AltScreenOptions, CopySelectionResult};

use crate::alt_support::{AltHarness, numbered_lines, text};
use crate::components_support::{key_context, shared};
use crate::select_list::{item, test_theme};
use crate::settings_list::test_theme as settings_theme;

fn osc52(text: &str) -> String {
    format!(
        "\x1b]52;c;{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

fn wrote(h: &AltHarness, needle: &str) -> bool {
    h.writes_since(0).iter().any(|data| data.contains(needle))
}

fn copy_recorder(result: CopySelectionResult) -> (Rc<RefCell<Vec<String>>>, AltScreenOptions) {
    let copied = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&copied);
    (
        copied,
        AltScreenOptions {
            copy_selection: Some(Rc::new(move |text| {
                sink.borrow_mut().push(text.to_string());
                result.clone()
            })),
            ..Default::default()
        },
    )
}

fn drag_alpha_beta(h: &mut AltHarness) {
    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();
}

#[test]
fn opens_an_osc_8_hyperlink_with_specific_or_generic_release_codes_but_not_on_drag() {
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = Rc::clone(&opened);
    let mut h = AltHarness::with(
        20.0,
        3.0,
        AltScreenOptions {
            open_url: Some(Rc::new(move |url| sink.borrow_mut().push(url.to_string()))),
            ..Default::default()
        },
    );
    let url = "https://example.com/path?q=1";
    let bel_url = "https://example.com/bel";
    let emoji_url = "https://example.com/emoji";
    h.tui.add_child(
        text(&format!(
            "{}\n\x1b]8;;{bel_url}\x07link\x1b]8;;\x07\n{}",
            hyperlink("link", url),
            hyperlink("🙂", emoji_url)
        ))
        .1,
    );
    h.start();

    h.send_input("\x1b[<0;2;1M");
    h.send_input("\x1b[<3;2;1m");
    h.wait_for_render();
    assert_eq!(*opened.borrow(), vec![url.to_string()]);

    h.send_input("\x1b[<0;2;2M");
    h.send_input("\x1b[<0;2;2m");
    h.wait_for_render();
    assert_eq!(*opened.borrow(), vec![url.to_string(), bel_url.to_string()]);

    h.send_input("\x1b[<0;2;3M");
    h.send_input("\x1b[<0;2;3m");
    h.wait_for_render();
    assert_eq!(
        *opened.borrow(),
        vec![url.to_string(), bel_url.to_string(), emoji_url.to_string()]
    );

    h.send_input("\x1b[<0;2;1M");
    h.send_input("\x1b[<32;4;1M");
    h.send_input("\x1b[<0;4;1m");
    h.wait_for_render();
    assert_eq!(opened.borrow().len(), 3);
    h.tui.stop();
}

#[test]
fn selects_visible_text_with_the_mouse_and_copies_it_with_osc_52_after_a_generic_release() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui
        .add_child(text("\x1b[1mal\x1b[0mpha\nbeta\ngamma\ndelta").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<3;4;2m");
    h.wait_for_render();

    assert!(wrote(&h, &osc52("alpha\nbeta")));
    assert!(wrote(&h, "\x1b[7m"));
    assert!(
        wrote(&h, "al\x1b[0m\x1b[7mpha"),
        "selection inverse must be reapplied after a reset inside the selection"
    );
    assert!(h.viewport_contains("Copied!"));
    h.tui.stop();
}

#[test]
fn keeps_the_selection_highlight_after_a_fake_cursor_cell() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui
        .add_child(text(&format!("> {}bcd", render_fake_cursor("a"))).1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;6;1M");
    h.send_input("\x1b[<3;6;1m");
    h.wait_for_render();

    assert!(
        wrote(&h, "\x1b[27m\x1b[7mbcd"),
        "selection inverse must be reapplied after the fake cursor ends"
    );
    h.tui.stop();
}

#[test]
fn uses_an_injected_copy_selection_handler_instead_of_osc_52_and_reports_success() {
    let (copied, options) = copy_recorder(CopySelectionResult::Copied);
    let mut h = AltHarness::with(20.0, 4.0, options);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();

    assert_eq!(*copied.borrow(), vec!["alpha\nbeta".to_string()]);
    assert!(
        !wrote(&h, "\x1b]52;c;"),
        "must not emit OSC 52 when a copy handler is provided"
    );
    assert!(h.viewport_contains("Copied!"));
    h.tui.stop();
}

#[test]
fn leaves_selections_visible_without_copying_when_copy_on_select_is_disabled() {
    let (copied, mut options) = copy_recorder(CopySelectionResult::Copied);
    options.copy_on_select = Some(false);
    let mut h = AltHarness::with(20.0, 4.0, options);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    drag_alpha_beta(&mut h);

    assert!(copied.borrow().is_empty());
    assert!(h.tui.has_active_selection());
    assert!(wrote(&h, "\x1b[7m"));
    assert!(h.viewport().iter().all(|line| !line.contains("Copied!")));
    h.tui.stop();
}

#[test]
fn copies_an_active_selection_programmatically() {
    let (copied, options) = copy_recorder(CopySelectionResult::Copied);
    let mut h = AltHarness::with(20.0, 4.0, options);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    assert!(!h.tui.has_active_selection());
    assert!(!h.tui.copy_active_selection_to_clipboard());

    drag_alpha_beta(&mut h);

    assert_eq!(*copied.borrow(), vec!["alpha\nbeta".to_string()]);
    assert!(h.tui.has_active_selection());

    copied.borrow_mut().clear();
    assert!(h.tui.copy_active_selection_to_clipboard());
    h.wait_for_render();

    assert_eq!(*copied.borrow(), vec!["alpha\nbeta".to_string()]);
    assert!(h.viewport_contains("Copied!"));
    h.tui.stop();
}

#[test]
fn flashes_an_error_when_the_injected_copy_selection_handler_fails() {
    let (_, options) = copy_recorder(CopySelectionResult::Failed);
    let mut h = AltHarness::with(20.0, 4.0, options);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();

    assert!(h.viewport_contains("Copy failed"));
    assert!(!wrote(&h, "\x1b]52;c;"));
    h.tui.stop();
}

#[test]
fn flashes_a_specific_error_returned_by_the_injected_copy_selection_handler() {
    let (_, mut options) = copy_recorder(CopySelectionResult::Error(
        "Clipboard unavailable: install wl-clipboard".to_string(),
    ));
    options.copy_on_select = Some(false);
    let mut h = AltHarness::with(80.0, 4.0, options);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    drag_alpha_beta(&mut h);
    assert!(!h.tui.copy_active_selection_to_clipboard());
    assert_eq!(h.tui.flash_deadline(), Some(h.tui.clock() + 5000.0));
    h.wait_for_render();

    assert!(h.viewport_contains("Clipboard unavailable: install wl-clipboard"));
    assert!(
        h.viewport()
            .iter()
            .all(|line| !line.contains("Copy failed"))
    );
    h.tui.stop();
}

#[test]
fn does_not_append_whitespace_to_double_click_word_highlighting() {
    let mut h = AltHarness::new(20.0, 1.0);
    h.tui.add_child(text("foo  bar").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<0;1;1m");
    h.send_input("\x1b[<0;3;1M");
    h.wait_for_render();

    assert!(wrote(&h, "foo\x1b[27m"));
    h.tui.stop();
}

#[test]
fn coalesces_slash_and_hyphen_separated_segments_for_double_click_word_selection() {
    let cases = [
        ("extensions/starline/fixed-editor/compositor.ts", "starline"),
        ("earendil-works/pi-tui", "works"),
        ("~/.pi/agent/settings.json", "agent"),
        ("~\\Documents\\pi", "Documents"),
        ("foo+bar", "bar"),
    ];
    for (line, needle) in cases {
        let (copied, options) = copy_recorder(CopySelectionResult::Copied);
        let mut h = AltHarness::with(80.0, 1.0, options);
        h.tui.add_child(text(line).1);
        h.start();

        let column = line.chars().take(line.find(needle).unwrap()).count() + 1;
        for _ in 0..2 {
            h.send_input(&format!("\x1b[<0;{column};1M"));
            h.send_input(&format!("\x1b[<0;{column};1m"));
        }
        h.wait_for_render();

        assert_eq!(*copied.borrow(), vec![line.to_string()], "{line}");
        h.tui.stop();
    }
}

#[test]
fn highlights_a_complete_whitespace_segment_during_a_word_drag() {
    let mut h = AltHarness::new(20.0, 1.0);
    h.tui.add_child(text("foo  bar").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<0;1;1m");
    h.send_input("\x1b[<0;2;1M");
    h.send_input("\x1b[<32;4;1M");
    h.wait_for_render();

    assert!(wrote(&h, "foo  \x1b[27m"));
    h.tui.stop();
}

#[test]
fn selects_whole_words_on_double_click_extends_word_drags_and_selects_lines_on_triple_click() {
    let mut h = AltHarness::new(20.0, 2.0);
    h.tui.add_child(text("zero alpha beta\ngamma delta").1);
    h.start();

    h.send_input("\x1b[<0;6;1M");
    h.send_input("\x1b[<0;6;1m");
    h.send_input("\x1b[<0;10;1M");
    h.send_input("\x1b[<0;10;1m");
    h.wait_for_render();
    assert!(wrote(&h, &osc52("alpha")));

    h.send_input("\x1b[<0;12;1M");
    h.send_input("\x1b[<0;12;1m");
    h.send_input("\x1b[<0;14;1M");
    h.send_input("\x1b[<32;3;2M");
    h.send_input("\x1b[<0;3;2m");
    h.wait_for_render();
    assert!(wrote(&h, &osc52("beta\ngamma")));

    for column in [7, 9, 11] {
        h.send_input(&format!("\x1b[<0;{column};2M"));
        h.send_input(&format!("\x1b[<0;{column};2m"));
    }
    h.wait_for_render();
    assert!(wrote(&h, &osc52("gamma delta")));
    h.tui.stop();
}

#[test]
fn does_not_repaint_idle_or_zero_width_selections_on_focus_loss() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    let idle_write_count = h.write_count();
    h.send_input("\x1b[O");
    h.send_input("\x1b[I");
    h.wait_for_render();
    assert_eq!(h.write_count(), idle_write_count);

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<0;1;1m");
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();
    assert!(!wrote(&h, "\x1b]52;c;"));

    h.send_input("\x1b[<0;1;3M");
    h.wait_for_render();
    let pressed_write_count = h.write_count();
    h.send_input("\x1b[O");
    h.send_input("\x1b[I");
    h.wait_for_render();
    assert_eq!(h.write_count(), pressed_write_count);
    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();
    assert!(!wrote(&h, "\x1b]52;c;"));
    assert!(wrote(&h, "\x1b[?1004h"));

    h.tui.stop();
    assert!(wrote(&h, "\x1b[?1004l"));
}

#[test]
fn clears_an_active_visible_selection_on_focus_loss_and_ignores_orphan_events() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    h.send_input("\x1b[<0;1;1M");
    h.send_input("\x1b[<32;4;2M");
    h.wait_for_render();
    let count = h.log_len();
    h.send_input("\x1b[O");
    h.send_input("\x1b[I");
    h.wait_for_render();
    let focus_loss_writes = h.joined_writes_since(count);
    assert!(focus_loss_writes.contains("alpha"));
    assert!(focus_loss_writes.contains("beta"));
    assert!(!focus_loss_writes.contains("\x1b[7m"));

    h.send_input("\x1b[<32;4;2M");
    h.send_input("\x1b[<0;4;2m");
    h.wait_for_render();
    assert!(!wrote(&h, "\x1b]52;c;"));
    h.tui.stop();
}

#[test]
fn retains_a_completed_visible_selection_across_focus_changes() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text("alpha\nbeta\ngamma\ndelta").1);
    h.start();

    drag_alpha_beta(&mut h);
    let completed_write_count = h.write_count();
    h.send_input("\x1b[O");
    h.send_input("\x1b[I");
    h.wait_for_render();
    assert_eq!(h.write_count(), completed_write_count);

    let count = h.log_len();
    h.tui.render_now(true, h.now).unwrap();
    let redraw_writes = h.joined_writes_since(count);
    assert!(redraw_writes.contains("alpha"));
    assert!(redraw_writes.contains("beta"));
    assert!(redraw_writes.contains("\x1b[7m"));
    h.tui.stop();
}

#[test]
fn stacks_flash_messages_and_collapses_them_as_they_expire() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text("one\ntwo\nthree\nfour").1);
    h.start();

    h.tui.flash("First", Some(80.0));
    h.tui.flash("Second", Some(500.0));
    h.wait_for_render();
    let viewport = h.viewport();
    assert!(viewport[0].ends_with(" First "));
    assert!(viewport[1].ends_with(" Second "));

    h.advance(100.0);
    let viewport = h.viewport();
    assert!(viewport[0].ends_with(" Second "));
    assert!(!viewport.iter().any(|line| line.contains("First")));
    h.tui.stop();
}

#[test]
fn auto_scrolls_and_extends_a_drag_selection_held_at_the_viewport_edge() {
    let mut h = AltHarness::new(20.0, 4.0);
    h.tui.add_child(text(&numbered_lines(10)).1);
    h.start();
    assert_eq!(h.tui.viewport_top(), 6);

    h.send_input("\x1b[<0;1;3M");
    h.send_input("\x1b[<32;1;1M");
    for _ in 0..13 {
        h.advance(10.0);
    }

    let selection_top = h.tui.viewport_top();
    assert!(
        selection_top < 6,
        "expected auto-scroll above row 6, got {selection_top}"
    );
    h.send_input("\x1b[<0;1;1m");
    h.wait_for_render();

    let mut selected: Vec<String> = (0..8 - selection_top)
        .map(|index| format!("line {}", selection_top + index + 1))
        .collect();
    selected.push("l".to_string());
    assert!(wrote(&h, &osc52(&selected.join("\n"))));
    h.tui.stop();
}

#[test]
fn snaps_mouse_selection_to_cjk_emoji_and_combining_grapheme_boundaries() {
    let mut h = AltHarness::new(20.0, 2.0);
    h.tui.add_child(text("A界🙂e\u{301}Z").1);
    h.start();

    let wide_selection = osc52("界🙂");
    let count_wide = |h: &AltHarness| {
        h.writes_since(0)
            .iter()
            .filter(|data| data.contains(&wide_selection))
            .count()
    };
    h.send_input("\x1b[<0;3;1M");
    h.send_input("\x1b[<32;4;1M");
    h.send_input("\x1b[<0;4;1m");
    h.wait_for_render();
    assert_eq!(count_wide(&h), 1);

    h.send_input("\x1b[<0;5;1M");
    h.send_input("\x1b[<32;2;1M");
    h.send_input("\x1b[<0;2;1m");
    h.wait_for_render();
    assert_eq!(count_wide(&h), 2);

    h.send_input("\x1b[<0;6;1M");
    h.send_input("\x1b[<32;7;1M");
    h.send_input("\x1b[<0;7;1m");
    h.wait_for_render();
    assert!(wrote(&h, &osc52("e\u{301}Z")));
    h.tui.stop();
}

struct InputOverlay {
    container: Container,
    input: Rc<RefCell<Input>>,
}

impl InputOverlay {
    fn new() -> Self {
        let input = Rc::new(RefCell::new(Input::new(
            key_context(),
            InputOptions::default(),
        )));
        let mut container = Container::new();
        let child: ComponentRef = input.clone();
        container.add_child(child);
        Self { container, input }
    }
}

impl Component for InputOverlay {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.container.render_lines(width)
    }

    fn handle_input(&mut self, data: &str) {
        self.input.borrow_mut().handle_input(data);
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn invalidate(&mut self) {
        self.container.invalidate_children();
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.container
            .dispatch_mouse(event)
            .map(MouseResponse::Dispatched)
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.container.children.clone()
    }
}

#[test]
fn keeps_a_delegating_overlay_focused_when_its_nested_input_is_clicked() {
    let mut h = AltHarness::new(20.0, 4.0);
    let (overlay, overlay_ref) = shared(InputOverlay::new());
    overlay.borrow().input.borrow_mut().set_value("hi");
    h.tui.start();
    h.tui.show_overlay(
        overlay_ref.clone(),
        Some(OverlayOptions {
            anchor: Some(OverlayAnchor::TopLeft),
            width: Some(SizeValue::Abs(20)),
            ..Default::default()
        }),
    );
    h.wait_for_render();

    h.send_input("\x1b[<0;5;1M");
    h.send_input("\x1b[<0;5;1m");
    h.send_input("!");
    h.wait_for_render();

    assert_eq!(overlay.borrow().input.borrow().get_value(), "hi!");
    assert!(
        h.tui
            .get_focused_component()
            .is_some_and(|focused| same_component(&focused, &overlay_ref))
    );
    h.tui.stop();
}

struct SubmenuHost {
    container: Container,
    list: Rc<RefCell<SelectList>>,
}

impl SubmenuHost {
    fn new(done: SubmenuDone) -> Self {
        let list = Rc::new(RefCell::new(SelectList::new(
            key_context(),
            vec![item("first", "First", None), item("second", "Second", None)],
            5,
            test_theme(),
            SelectListLayoutOptions::default(),
        )));
        let select_done = Rc::clone(&done);
        list.borrow_mut().on_select = Some(Box::new(move |selected| {
            select_done(Some(selected.value.clone()), None)
        }));
        let cancel_done = done;
        list.borrow_mut().on_cancel = Some(Box::new(move || cancel_done(None, None)));
        let mut container = Container::new();
        let child: ComponentRef = list.clone();
        container.add_child(child);
        Self { container, list }
    }
}

impl Component for SubmenuHost {
    fn render(&mut self, width: i64) -> RenderedLines {
        self.container.render_lines(width)
    }

    fn handle_input(&mut self, data: &str) {
        self.list.borrow_mut().handle_input(data);
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn invalidate(&mut self) {
        self.container.invalidate_children();
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        self.container
            .dispatch_mouse(event)
            .map(MouseResponse::Dispatched)
    }

    fn children(&self) -> Vec<ComponentRef> {
        self.container.children.clone()
    }
}

#[test]
fn keeps_a_settings_list_focused_when_a_click_in_its_submenu_closes_the_submenu() {
    let mut h = AltHarness::new(30.0, 6.0);
    let changes: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&changes);
    let factory: SubmenuFactory = Rc::new(|_value, done| {
        let host: ComponentRef = shared(SubmenuHost::new(done)).1;
        host
    });
    let list = shared(SettingsList::new(
        key_context(),
        vec![
            SettingItem {
                id: "theme".to_string(),
                label: "Theme".to_string(),
                description: None,
                current_value: "first".to_string(),
                values: None,
                submenu: Some(factory),
            },
            SettingItem {
                id: "other".to_string(),
                label: "Other".to_string(),
                description: None,
                current_value: "off".to_string(),
                values: Some(vec!["off".to_string(), "on".to_string()]),
                submenu: None,
            },
        ],
        5,
        settings_theme(),
        move |id, value| sink.borrow_mut().push((id.to_string(), value.to_string())),
        || {},
        SettingsListOptions::default(),
    ));
    h.tui.add_child(list.1.clone());
    h.tui.set_focus(Some(list.1.clone()));
    h.start();

    h.send_input("\r");
    h.wait_for_render();
    h.send_input("\x1b[<0;3;2M");
    h.send_input("\x1b[<0;3;2m");
    h.wait_for_render();
    assert_eq!(
        *changes.borrow(),
        vec![("theme".to_string(), "second".to_string())]
    );
    assert!(
        h.tui
            .get_focused_component()
            .is_some_and(|focused| same_component(&focused, &list.1))
    );

    h.send_input("\x1b[B");
    h.send_input("\r");
    h.wait_for_render();
    assert_eq!(
        *changes.borrow(),
        vec![
            ("theme".to_string(), "second".to_string()),
            ("other".to_string(), "on".to_string())
        ]
    );
    h.tui.stop();
}
