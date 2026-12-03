use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::select_list::{
    SelectItem, SelectList, SelectListLayoutOptions, SelectListTheme,
};
use pixy_tui::tui::Component;
use pixy_tui::utils::visible_width;

use crate::components_support::{identity, key_context};

pub fn test_theme() -> SelectListTheme {
    SelectListTheme {
        selected_prefix: identity(),
        selected_text: identity(),
        description: identity(),
        scroll_info: identity(),
        no_match: identity(),
    }
}

pub fn item(value: &str, label: &str, description: Option<&str>) -> SelectItem {
    SelectItem {
        value: value.to_string(),
        label: label.to_string(),
        description: description.map(str::to_string),
    }
}

fn list(items: Vec<SelectItem>, layout: SelectListLayoutOptions) -> SelectList {
    SelectList::new(key_context(), items, 5, test_theme(), layout)
}

fn visible_index_of(line: &str, text: &str) -> usize {
    let index = line.find(text).expect("text present");
    visible_width(&line[..index]) as usize
}

fn utf16_index_of(line: &str, text: &str) -> usize {
    let index = line.find(text).expect("text present");
    line[..index].encode_utf16().count()
}

const LONG: &str = "very-long-command-name-that-needs-truncation";

#[test]
fn normalizes_multiline_descriptions_to_single_line() {
    let mut list = list(
        vec![item("test", "test", Some("Line one\nLine two\nLine three"))],
        SelectListLayoutOptions::default(),
    );
    let rendered = list.render(100);

    assert!(!rendered.is_empty());
    assert!(!rendered[0].contains('\n'));
    assert!(rendered[0].contains("Line one Line two Line three"));
}

#[test]
fn keeps_descriptions_aligned_when_the_primary_text_is_truncated() {
    let mut list = list(
        vec![
            item("short", "short", Some("short description")),
            item(LONG, LONG, Some("long description")),
        ],
        SelectListLayoutOptions::default(),
    );
    let rendered = list.render(80);

    assert_eq!(
        visible_index_of(&rendered[0], "short description"),
        visible_index_of(&rendered[1], "long description")
    );
}

#[test]
fn uses_the_configured_minimum_primary_column_width() {
    let mut list = list(
        vec![
            item("a", "a", Some("first")),
            item("bb", "bb", Some("second")),
        ],
        SelectListLayoutOptions {
            min_primary_column_width: Some(12),
            max_primary_column_width: Some(20),
            truncate_primary: None,
        },
    );
    let rendered = list.render(80);

    assert_eq!(utf16_index_of(&rendered[0], "first"), 14);
    assert_eq!(utf16_index_of(&rendered[1], "second"), 14);
}

#[test]
fn uses_the_configured_maximum_primary_column_width() {
    let mut list = list(
        vec![
            item(LONG, LONG, Some("first")),
            item("short", "short", Some("second")),
        ],
        SelectListLayoutOptions {
            min_primary_column_width: Some(12),
            max_primary_column_width: Some(20),
            truncate_primary: None,
        },
    );
    let rendered = list.render(80);

    assert_eq!(visible_index_of(&rendered[0], "first"), 22);
    assert_eq!(visible_index_of(&rendered[1], "second"), 22);
}

#[test]
fn allows_overriding_primary_truncation_while_preserving_description_alignment() {
    let mut list = list(
        vec![
            item(LONG, LONG, Some("first")),
            item("short", "short", Some("second")),
        ],
        SelectListLayoutOptions {
            min_primary_column_width: Some(12),
            max_primary_column_width: Some(12),
            truncate_primary: Some(Rc::new(|context| {
                let length = context.text.chars().count() as i64;
                if length <= context.max_width {
                    return context.text.to_string();
                }
                let kept: String = context
                    .text
                    .chars()
                    .take(0.max(context.max_width - 1) as usize)
                    .collect();
                format!("{kept}…")
            })),
        },
    );
    let rendered = list.render(80);

    assert!(rendered[0].contains('…'));
    assert_eq!(
        visible_index_of(&rendered[0], "first"),
        visible_index_of(&rendered[1], "second")
    );
}

#[test]
fn moves_by_one_visible_page_with_selection_page_keys() {
    let items: Vec<SelectItem> = (0..12)
        .map(|index| item(&format!("item-{index}"), &format!("Item {index}"), None))
        .collect();
    let mut list = list(items, SelectListLayoutOptions::default());
    let selections = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&selections);
    list.on_selection_change = Some(Box::new(move |item| {
        sink.borrow_mut().push(item.value.clone());
    }));

    for key in ["\x1b[6~", "\x1b[6~", "\x1b[6~", "\x1b[6~", "\x1b[5~"] {
        list.handle_input(key);
    }

    let expected = ["item-5", "item-10", "item-11", "item-6"];
    assert_eq!(*selections.borrow(), expected);

    list.set_filter("no match");
    list.handle_input("\x1b[6~");
    assert_eq!(*selections.borrow(), expected);
}
