use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::key_context::{KeyContext, SharedKeyContext};
use pixy_tui::keybindings::{KeybindingsConfig, KeybindingsManager, tui_keybindings};
use pixy_tui::keys::Keyboard;
use pixy_tui::tui::{Component, ComponentRef, TuiMouseButton, TuiMouseEvent, TuiMouseEventType};

use crate::virtual_terminal::FakeHost;

pub fn key_context() -> SharedKeyContext {
    key_context_with(KeybindingsConfig::new())
}

pub fn key_context_with(user: KeybindingsConfig) -> SharedKeyContext {
    Rc::new(KeyContext::new(
        Rc::new(RefCell::new(KeybindingsManager::new(
            tui_keybindings(),
            user,
        ))),
        Rc::new(RefCell::new(Keyboard::default())),
        Rc::new(FakeHost::new()),
    ))
}

pub fn shared<C: Component + 'static>(component: C) -> (Rc<RefCell<C>>, ComponentRef) {
    let concrete = Rc::new(RefCell::new(component));
    let erased: ComponentRef = concrete.clone();
    (concrete, erased)
}

pub fn identity() -> Rc<dyn Fn(&str) -> String> {
    Rc::new(|text| text.to_string())
}

pub fn mouse(kind: TuiMouseEventType, x: i64, y: i64, width: i64, height: i64) -> TuiMouseEvent {
    TuiMouseEvent {
        kind,
        button: TuiMouseButton::Left,
        x,
        y,
        screen_x: x,
        screen_y: y,
        width,
        height,
        shift: false,
        alt: false,
        ctrl: false,
        wheel_delta: None,
        click_count: (kind == TuiMouseEventType::Click).then_some(1),
    }
}

pub fn visible_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            pixy_tui::utils::strip_terminal_sequences(line)
                .trim_end()
                .to_string()
        })
        .collect()
}
