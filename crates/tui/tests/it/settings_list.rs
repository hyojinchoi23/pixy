use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::settings_list::{
    SettingItem, SettingsList, SettingsListOptions, SettingsListTheme,
};
use pixy_tui::keybindings::{KeyIds, KeybindingsConfig};
use pixy_tui::tui::Component;

use crate::components_support::{identity, key_context, key_context_with};

pub fn test_theme() -> SettingsListTheme {
    SettingsListTheme {
        label: Rc::new(|text, _| text.to_string()),
        value: Rc::new(|text, _| text.to_string()),
        description: identity(),
        cursor: "> ".to_string(),
        hint: identity(),
    }
}

pub fn setting(id: &str, label: &str, current_value: &str, values: &[&str]) -> SettingItem {
    SettingItem {
        id: id.to_string(),
        label: label.to_string(),
        description: None,
        current_value: current_value.to_string(),
        values: (!values.is_empty()).then(|| values.iter().map(|v| (*v).to_string()).collect()),
        submenu: None,
    }
}

type Changes = Rc<RefCell<Vec<(String, String)>>>;

pub fn recording_list(
    items: Vec<SettingItem>,
    max_visible: i64,
    options: SettingsListOptions,
) -> (SettingsList, Changes) {
    let changes: Changes = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&changes);
    let list = SettingsList::new(
        key_context(),
        items,
        max_visible,
        test_theme(),
        move |id, value| sink.borrow_mut().push((id.to_string(), value.to_string())),
        || {},
        options,
    );
    (list, changes)
}

fn pair(id: &str, value: &str) -> (String, String) {
    (id.to_string(), value.to_string())
}

fn tui_mode() -> SettingItem {
    setting(
        "tui-mode",
        "TUI mode",
        "regular",
        &["regular", "fullscreen"],
    )
}

#[test]
fn includes_spaces_in_an_active_search_instead_of_changing_the_selected_setting() {
    let (mut list, changes) = recording_list(
        vec![tui_mode()],
        10,
        SettingsListOptions {
            enable_search: true,
        },
    );

    for character in "TUI mode".chars() {
        list.handle_input(&character.to_string());
    }

    assert!(changes.borrow().is_empty());
    assert!(list.render(80)[0].contains("TUI mode"));

    list.handle_input("\r");
    assert_eq!(*changes.borrow(), vec![pair("tui-mode", "fullscreen")]);
}

#[test]
fn keeps_the_selection_when_a_cursor_key_leaves_the_query_unchanged() {
    let items = ["Alpha mode", "Beta mode", "Other"]
        .iter()
        .map(|label| setting(label, label, "off", &["off", "on"]))
        .collect();
    let (mut list, changes) = recording_list(
        items,
        10,
        SettingsListOptions {
            enable_search: true,
        },
    );

    let selected_row = |list: &mut SettingsList| {
        list.render(80)
            .iter()
            .skip(1)
            .find(|line| line.starts_with("> "))
            .cloned()
    };

    for character in "mode".chars() {
        list.handle_input(&character.to_string());
    }
    list.handle_input("\x1b[B");
    let browsed = selected_row(&mut list);
    list.handle_input("\x1b[D");
    list.handle_input("\x1b[H");

    assert!(browsed.is_some());
    assert_eq!(selected_row(&mut list), browsed);
    list.handle_input("\r");
    assert_eq!(changes.borrow().len(), 1);
    assert!(browsed.unwrap().contains(&changes.borrow()[0].0));
}

#[test]
fn keeps_space_as_a_change_shortcut_before_a_search_query_is_entered() {
    let (mut list, changes) = recording_list(
        vec![tui_mode()],
        10,
        SettingsListOptions {
            enable_search: true,
        },
    );

    list.handle_input(" ");

    assert_eq!(*changes.borrow(), vec![pair("tui-mode", "fullscreen")]);
}

#[test]
fn moves_by_one_visible_page_with_selection_page_keys() {
    let items = (0..12)
        .map(|index| {
            setting(
                &format!("setting-{index}"),
                &format!("Setting {index}"),
                &index.to_string(),
                &[],
            )
        })
        .collect();
    let (mut list, _) = recording_list(items, 5, SettingsListOptions::default());

    list.handle_input("\x1b[6~");
    assert!(list.render(80).join("\n").contains("> Setting 5"));
    list.handle_input("\x1b[6~");
    list.handle_input("\x1b[6~");
    assert!(list.render(80).join("\n").contains("> Setting 11"));
    list.handle_input("\x1b[5~");
    assert!(list.render(80).join("\n").contains("> Setting 6"));
}

#[test]
fn names_the_configured_select_keys_in_the_hint() {
    let mut user = KeybindingsConfig::new();
    user.insert("tui.select.confirm", Some(KeyIds::from("ctrl+y")));
    user.insert("tui.select.cancel", Some(KeyIds::from("ctrl+q")));
    let mut list = SettingsList::new(
        key_context_with(user),
        vec![tui_mode()],
        10,
        test_theme(),
        |_, _| {},
        || {},
        SettingsListOptions::default(),
    );

    assert!(
        list.render(80)
            .join("\n")
            .contains("ctrl+y/space to change · ctrl+q to cancel")
    );
}
