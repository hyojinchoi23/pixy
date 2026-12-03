use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::alt_screen_search::SearchInput;
use pixy_tui::clock::Clock;
use pixy_tui::components::alt_screen_flash::AltScreenFlashContainer;
use pixy_tui::components::cancellable_loader::CancellableLoader;
use pixy_tui::components::h_stack::HStack;
use pixy_tui::components::input::{Input, InputOptions};
use pixy_tui::components::loader::{Loader, LoaderIndicatorOptions};
use pixy_tui::components::mouse_region::MouseRegion;
use pixy_tui::components::select_list::{SelectList, SelectListLayoutOptions};
use pixy_tui::components::settings_list::{
    SettingItem, SettingsList, SettingsListOptions, SubmenuDoneOptions, SubmenuFactory,
};
use pixy_tui::components::spacer::Spacer;
use pixy_tui::components::stack::{StackChild, StackEntry, StackEntryOptions, StackOptions};
use pixy_tui::components::text::Text;
use pixy_tui::layout_node::{RenderCallback, StackAlign};
use pixy_tui::tui::{
    Component, ComponentRef, MouseResponse, TuiMouseEventResult, TuiMouseEventType,
    dispatch_mouse_event, same_component,
};

use crate::components_support::{identity, key_context, mouse, shared, visible_lines};
use crate::select_list::{item, test_theme as select_theme};
use crate::settings_list::{setting, test_theme as settings_theme};

fn counter() -> (Rc<Cell<u32>>, RenderCallback) {
    let count = Rc::new(Cell::new(0));
    let sink = Rc::clone(&count);
    (count, Rc::new(move || sink.set(sink.get() + 1)))
}

fn clock_at(now: &Rc<Cell<f64>>) -> Clock {
    let now = Rc::clone(now);
    Rc::new(move || now.get())
}

#[test]
fn spacer_renders_empty_lines() {
    let mut spacer = Spacer::default();
    assert_eq!(spacer.render(10).to_vec(), vec![String::new()]);
    spacer.set_lines(3);
    assert_eq!(spacer.render(10).len(), 3);
}

#[test]
fn loader_advances_frames_when_polled_and_asks_for_a_render() {
    let now = Rc::new(Cell::new(0.0));
    let (renders, request) = counter();
    let mut loader = Loader::new(
        Some(request),
        clock_at(&now),
        identity(),
        identity(),
        "Working",
        None,
    );
    let lines = loader.render(20);
    assert_eq!(lines[0], "");
    assert!(lines[1].contains("⠋ Working"));
    assert_eq!(loader.next_deadline(), Some(80.0));

    let before = renders.get();
    loader.poll(79.0);
    assert_eq!(renders.get(), before);
    loader.poll(80.0);
    assert_eq!(renders.get(), before + 1);
    assert!(loader.render(20)[1].contains("⠙ Working"));
    assert_eq!(loader.next_deadline(), Some(160.0));

    loader.stop();
    assert_eq!(loader.next_deadline(), None);
}

#[test]
fn loader_without_animation_frames_shows_only_the_message() {
    let mut loader = Loader::new(
        None,
        clock_at(&Rc::new(Cell::new(0.0))),
        identity(),
        identity(),
        "Idle",
        Some(LoaderIndicatorOptions {
            frames: Some(Vec::new()),
            interval_ms: None,
        }),
    );
    assert_eq!(loader.next_deadline(), None);
    assert_eq!(loader.render(10)[1].trim(), "Idle");
}

#[test]
fn cancellable_loader_aborts_on_escape_and_calls_on_abort() {
    let (aborts, _) = counter();
    let sink = Rc::clone(&aborts);
    let mut loader = CancellableLoader::new(
        key_context(),
        None,
        clock_at(&Rc::new(Cell::new(0.0))),
        identity(),
        identity(),
        "Working",
        None,
    );
    loader.on_abort = Some(Box::new(move || sink.set(sink.get() + 1)));
    let signal = loader.signal();
    assert!(!signal.aborted());

    loader.handle_input("x");
    assert!(!loader.aborted());
    loader.handle_input("\x1b");
    assert!(loader.aborted() && signal.aborted());
    assert_eq!(aborts.get(), 1);

    loader.dispose();
    assert_eq!(loader.loader().next_deadline(), None);
}

#[test]
fn alt_screen_flash_shows_a_message_until_its_deadline() {
    let now = Rc::new(Cell::new(0.0));
    let (renders, request) = counter();
    let mut flash = AltScreenFlashContainer::new(request, clock_at(&now));
    flash.flash("saved", Some(100.0));
    assert_eq!(renders.get(), 1);
    assert_eq!(
        flash.render(20).to_vec(),
        vec!["\x1b[7m saved \x1b[27m".to_string()]
    );
    assert_eq!(flash.next_deadline(), Some(100.0));

    flash.poll(99.0);
    assert_eq!(flash.render(20).len(), 1);
    flash.poll(100.0);
    assert_eq!(renders.get(), 2);
    assert!(flash.render(20).is_empty());
    assert_eq!(flash.next_deadline(), None);
}

#[test]
fn mouse_region_renders_its_child_and_handles_events_the_child_ignores() {
    let (_, child) = shared(Text::new("child", 0, 0, None));
    let child_lines = child.borrow_mut().render(20);
    let hits = Rc::new(Cell::new(0));
    let sink = Rc::clone(&hits);
    let (region, region_ref) = shared(MouseRegion::new(
        Rc::clone(&child),
        Box::new(move |_| {
            sink.set(sink.get() + 1);
            Some(TuiMouseEventResult {
                handled: true,
                ..TuiMouseEventResult::default()
            })
        }),
    ));

    assert!(Rc::ptr_eq(&region.borrow_mut().render(20), &child_lines));
    let dispatched =
        dispatch_mouse_event(&region_ref, &mouse(TuiMouseEventType::Press, 0, 0, 20, 1));
    assert!(dispatched.is_some());
    assert_eq!(hits.get(), 1);
}

fn theme_submenu() -> SubmenuFactory {
    Rc::new(|_current, done| {
        let mut list = SelectList::new(
            key_context(),
            vec![item("first", "First", None), item("second", "Second", None)],
            5,
            select_theme(),
            SelectListLayoutOptions::default(),
        );
        let on_select = Rc::clone(&done);
        list.on_select = Some(Box::new(move |item| {
            on_select(Some(item.value.clone()), None)
        }));
        list.on_cancel = Some(Box::new(move || done(None, None)));
        shared(list).1
    })
}

type Changes = Rc<RefCell<Vec<(String, String)>>>;

fn submenu_settings() -> (SettingsList, Changes) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&changes);
    let list = SettingsList::new(
        key_context(),
        vec![
            SettingItem {
                submenu: Some(theme_submenu()),
                ..setting("theme", "Theme", "first", &[])
            },
            setting("other", "Other", "off", &["off", "on"]),
        ],
        5,
        settings_theme(),
        move |id, value| sink.borrow_mut().push((id.to_string(), value.to_string())),
        || {},
        SettingsListOptions::default(),
    );
    (list, changes)
}

#[test]
fn settings_list_opens_a_submenu_and_reports_the_chosen_value() {
    let (mut list, changes) = submenu_settings();
    list.handle_input("\r");
    assert!(list.render(30)[0].contains("First"));

    list.handle_input("\x1b[B");
    list.handle_input("\r");
    assert_eq!(
        *changes.borrow(),
        vec![("theme".to_string(), "second".to_string())]
    );
    assert!(list.render(30)[0].contains("Theme"));

    list.handle_input("\x1b[B");
    list.handle_input("\r");
    assert_eq!(
        changes.borrow().last(),
        Some(&("other".to_string(), "on".to_string()))
    );
}

#[test]
fn settings_list_closes_a_cancelled_submenu_and_restores_the_selection() {
    let (mut list, changes) = submenu_settings();
    list.handle_input("\r");
    list.handle_input("\x1b");
    assert!(changes.borrow().is_empty());
    assert!(list.render(30)[0].contains("> Theme"));
}

#[test]
fn settings_list_moves_to_another_item_after_a_submenu_asks_for_navigation() {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&changes);
    let factory: SubmenuFactory = Rc::new(|_current, done| {
        done(
            Some("picked".to_string()),
            Some(SubmenuDoneOptions {
                navigate_to: Some("other".to_string()),
            }),
        );
        shared(Text::new("", 0, 0, None)).1
    });
    let mut list = SettingsList::new(
        key_context(),
        vec![
            SettingItem {
                submenu: Some(factory),
                ..setting("theme", "Theme", "first", &[])
            },
            setting("other", "Other", "off", &["off", "on"]),
        ],
        5,
        settings_theme(),
        move |id, value| sink.borrow_mut().push((id.to_string(), value.to_string())),
        || {},
        SettingsListOptions::default(),
    );
    list.handle_input("\r");
    assert_eq!(
        *changes.borrow(),
        vec![
            ("theme".to_string(), "picked".to_string()),
            ("other".to_string(), "on".to_string())
        ]
    );
}

#[test]
fn settings_list_keeps_focus_when_a_click_reaches_its_submenu() {
    let (list, _) = submenu_settings();
    let (list, list_ref) = shared(list);
    list.borrow_mut().handle_input("\r");

    let pressed = dispatch_mouse_event(&list_ref, &mouse(TuiMouseEventType::Press, 3, 1, 30, 6))
        .expect("press reaches the submenu");
    assert!(pressed.focus);
    assert!(
        pressed
            .focus_target
            .as_ref()
            .is_some_and(|target| same_component(target, &list_ref))
    );

    let clicked = list
        .borrow_mut()
        .handle_mouse(&mouse(TuiMouseEventType::Click, 3, 1, 30, 6));
    assert!(matches!(clicked, Some(MouseResponse::Result(result)) if result.handled));
    assert!(list.borrow_mut().render(30)[0].contains("Theme"));
}

#[test]
fn input_serves_as_the_alt_screen_search_input() {
    let mut input: Box<dyn SearchInput> = Box::new(Input::new(
        key_context(),
        InputOptions {
            prompt: Some(String::new()),
            ..InputOptions::default()
        },
    ));
    input.set_focused(true);
    input.handle_input("a");
    input.handle_input("b");
    assert_eq!(input.get_value(), "ab");
    assert!(input.render(10)[0].contains("ab"));
    input.invalidate();
}

#[test]
fn h_stack_centers_shorter_children_vertically() {
    let fixed =
        |lines: &[&str]| -> ComponentRef { shared(Text::new(&lines.join("\n"), 0, 0, None)).1 };
    let root = shared(HStack::new(
        vec![
            StackChild::Component(fixed(&["x"])),
            StackChild::Entry(StackEntry {
                component: fixed(&["1", "2", "3"]),
                options: StackEntryOptions::default(),
            }),
        ],
        StackOptions {
            gap: None,
            align: Some(StackAlign::Center),
        },
    ))
    .1;
    let lines = root.borrow_mut().render(4);
    assert_eq!(visible_lines(&lines), vec![" 1", "x2", " 3"]);
}
