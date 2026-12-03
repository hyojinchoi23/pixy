use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::components::select_list::{SelectList, SelectListLayoutOptions};
use pixy_tui::components::settings_list::SettingsListOptions;
use pixy_tui::tui::{Component, MouseResponse, TuiMouseButton, TuiMouseEvent, TuiMouseEventType};

use pixy_tui::tui::same_component;
use pixy_tui::tui_alt_screen::{AltScreenOptions, CopySelectionResult};

use crate::alt_support::AltHarness;
use crate::components_support::{key_context, mouse};
use crate::select_list::{item, test_theme as select_theme};
use crate::settings_list::{recording_list, setting};

fn is_handled(response: Option<MouseResponse>) -> bool {
    matches!(response, Some(MouseResponse::Result(result)) if result.handled)
}

fn wheel(x: i64, y: i64) -> TuiMouseEvent {
    TuiMouseEvent {
        wheel_delta: Some(1.0),
        ..mouse(TuiMouseEventType::Wheel, x, y, 80, 10)
    }
}

fn hover(x: i64, y: i64) -> TuiMouseEvent {
    TuiMouseEvent {
        button: TuiMouseButton::None,
        ..mouse(TuiMouseEventType::Move, x, y, 80, 10)
    }
}

#[test]
fn positions_a_single_line_input_cursor_on_press() {
    let mut input = Input::new(key_context(), InputOptions::default());
    input.set_value("hello");
    input.render(20);

    assert!(is_handled(input.handle_mouse(&mouse(
        TuiMouseEventType::Press,
        4,
        0,
        20,
        1
    ))));
    input.handle_input("X");
    assert_eq!(input.get_value(), "heXllo");
}

#[test]
fn selects_and_activates_list_rows() {
    let items = ["A", "B", "C", "D", "E"]
        .iter()
        .map(|label| item(&label.to_lowercase(), label, None))
        .collect();
    let mut list = SelectList::new(
        key_context(),
        items,
        3,
        select_theme(),
        SelectListLayoutOptions::default(),
    );
    let selected = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&selected);
    list.on_select = Some(Box::new(move |item| {
        *sink.borrow_mut() = Some(item.value.clone());
    }));

    assert!(is_handled(list.handle_mouse(&mouse(
        TuiMouseEventType::Press,
        1,
        2,
        40,
        3
    ))));
    assert_eq!(list.get_selected_item().unwrap().value, "c");
    assert!(is_handled(list.handle_mouse(&mouse(
        TuiMouseEventType::Click,
        1,
        2,
        40,
        3
    ))));
    assert_eq!(selected.borrow().as_deref(), Some("c"));
}

#[test]
fn activates_settings_rows() {
    let (mut list, changes) = recording_list(
        vec![
            setting("mode", "Mode", "one", &["one", "two"]),
            setting("other", "Other", "off", &["off", "on"]),
            setting("third", "Third", "low", &["low", "high"]),
            setting("fourth", "Fourth", "x", &["x", "y"]),
        ],
        3,
        SettingsListOptions::default(),
    );

    list.handle_mouse(&mouse(TuiMouseEventType::Press, 1, 2, 40, 5));
    list.handle_mouse(&mouse(TuiMouseEventType::Click, 1, 2, 40, 5));
    assert_eq!(
        *changes.borrow(),
        vec![("third".to_string(), "high".to_string())]
    );
}

fn ignores_hover_and_clicks_visible_select_list_row(row: i64) {
    let items = (0..12)
        .map(|index| item(&format!("item-{index}"), &format!("Item {index}"), None))
        .collect();
    let mut list = SelectList::new(
        key_context(),
        items,
        5,
        select_theme(),
        SelectListLayoutOptions::default(),
    );
    let changes = Rc::new(RefCell::new(Vec::new()));
    let selected = Rc::new(RefCell::new(None));
    let change_sink = Rc::clone(&changes);
    let select_sink = Rc::clone(&selected);
    list.on_selection_change = Some(Box::new(move |item| {
        change_sink.borrow_mut().push(item.value.clone());
    }));
    list.on_select = Some(Box::new(move |item| {
        *select_sink.borrow_mut() = Some(item.value.clone());
    }));
    list.set_selected_index(5);
    list.handle_mouse(&wheel(1, row));
    assert_eq!(list.get_selected_item().unwrap().value, "item-6");
    assert_eq!(*changes.borrow(), vec!["item-6".to_string()]);
    let before = list.render(80);
    assert!(before[row as usize].ends_with(&format!("Item {}", 4 + row)));

    for y in [0, 1, 2, 3, 4, row] {
        assert!(list.handle_mouse(&hover(1, y)).is_none());
        assert_eq!(list.render(80), before);
    }
    assert_eq!(list.get_selected_item().unwrap().value, "item-6");
    assert_eq!(*changes.borrow(), vec!["item-6".to_string()]);
    assert_eq!(*selected.borrow(), None);

    list.handle_mouse(&mouse(TuiMouseEventType::Press, 1, row, 80, 10));
    list.render(80);
    list.handle_mouse(&mouse(TuiMouseEventType::Click, 1, row, 80, 10));
    assert_eq!(
        selected.borrow().as_deref(),
        Some(format!("item-{}", 4 + row).as_str())
    );
    assert_eq!(
        *changes.borrow(),
        vec!["item-6".to_string(), format!("item-{}", 4 + row)]
    );
}

#[test]
fn ignores_hover_and_clicks_visible_select_list_row_0_after_scrolling() {
    ignores_hover_and_clicks_visible_select_list_row(0);
}

#[test]
fn ignores_hover_and_clicks_visible_select_list_row_4_after_scrolling() {
    ignores_hover_and_clicks_visible_select_list_row(4);
}

fn ignores_hover_and_clicks_visible_settings_row(row: i64) {
    let items = (0..12)
        .map(|index| {
            let mut item = setting(
                &format!("item-{index}"),
                &format!("Item {index}"),
                "off",
                &["off", "on"],
            );
            item.description = Some(format!("Description {index}"));
            item
        })
        .collect();
    let (mut list, changes) = recording_list(
        items,
        5,
        SettingsListOptions {
            enable_search: true,
        },
    );
    list.select_item("item-5");
    list.handle_mouse(&wheel(1, row + 2));
    let before = list.render(80);
    assert!(before[4].starts_with("> Item 6"));
    assert!(before[row as usize + 2].contains(&format!("Item {} ", 4 + row)));

    for y in [0, 1, 2, 3, 4, row] {
        assert!(list.handle_mouse(&hover(1, y + 2)).is_none());
        assert_eq!(list.render(80), before);
    }
    assert!(changes.borrow().is_empty());

    list.handle_mouse(&mouse(TuiMouseEventType::Press, 1, row + 2, 80, 10));
    list.render(80);
    list.handle_mouse(&mouse(TuiMouseEventType::Click, 1, row + 2, 80, 10));
    assert_eq!(
        *changes.borrow(),
        vec![(format!("item-{}", 4 + row), "on".to_string())]
    );
}

#[test]
fn ignores_hover_and_clicks_visible_settings_row_0_after_scrolling() {
    ignores_hover_and_clicks_visible_settings_row(0);
}

#[test]
fn ignores_hover_and_clicks_visible_settings_row_4_after_scrolling() {
    ignores_hover_and_clicks_visible_settings_row(4);
}

#[test]
fn positions_and_focuses_the_multiline_editor_through_alternate_screen_dispatch() {
    let mut h = AltHarness::new(20.0, 6.0);
    let (editor, editor_ref) = h.editor();
    editor.borrow_mut().set_text("hello");
    h.tui.add_child(editor_ref.clone());
    h.start();

    h.send_input("\x1b[<0;3;2M");
    h.send_input("\x1b[<0;3;2m");
    h.send_input("X");
    h.wait_for_render();

    assert_eq!(editor.borrow().get_text(), "heXllo");
    assert!(
        h.tui
            .get_focused_component()
            .is_some_and(|focused| same_component(&focused, &editor_ref))
    );
    h.tui.stop();
}

#[test]
fn selects_and_copies_editor_text_on_drag_instead_of_moving_the_cursor() {
    let copied = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&copied);
    let mut h = AltHarness::with(
        20.0,
        6.0,
        AltScreenOptions {
            copy_selection: Some(Rc::new(move |text| {
                sink.borrow_mut().push(text.to_string());
                CopySelectionResult::Copied
            })),
            ..Default::default()
        },
    );
    let (editor, editor_ref) = h.editor();
    editor.borrow_mut().set_text("hello world");
    h.tui.add_child(editor_ref);
    h.start();
    let cursor_before = editor.borrow().get_cursor();

    h.send_input("\x1b[<0;1;2M");
    h.send_input("\x1b[<32;5;2M");
    h.send_input("\x1b[<0;5;2m");
    h.wait_for_render();

    assert_eq!(*copied.borrow(), vec!["hello".to_string()]);
    assert_eq!(editor.borrow().get_cursor(), cursor_before);
    h.tui.stop();
}
