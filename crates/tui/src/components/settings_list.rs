use std::cell::RefCell;
use std::rc::Rc;

use crate::fuzzy::fuzzy_filter;
use crate::key_context::SharedKeyContext;
use crate::tui::{
    Component, ComponentRef, MouseResponse, RenderedLines, TuiMouseButton, TuiMouseDispatchResult,
    TuiMouseEvent, TuiMouseEventResult, TuiMouseEventType, rendered,
};
use crate::utils::{truncate_to_width, visible_width, wrap_text_with_ansi};

use super::input::{Input, InputOptions};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubmenuDoneOptions {
    pub navigate_to: Option<String>,
}

pub type SubmenuDone = Rc<dyn Fn(Option<String>, Option<SubmenuDoneOptions>)>;
pub type SubmenuFactory = Rc<dyn Fn(&str, SubmenuDone) -> ComponentRef>;

#[derive(Clone)]
pub struct SettingItem {
    /// Unique identifier for this setting
    pub id: String,
    /// Display label (left side)
    pub label: String,
    /// Optional description shown when selected
    pub description: Option<String>,
    /// Current value to display (right side)
    pub current_value: String,
    /// If provided, Enter/Space cycles through these values
    pub values: Option<Vec<String>>,
    /// If provided, Enter opens this submenu. Receives the current value and a done callback.
    pub submenu: Option<SubmenuFactory>,
}

pub type SelectedStyleFn = Rc<dyn Fn(&str, bool) -> String>;

#[derive(Clone)]
pub struct SettingsListTheme {
    pub label: SelectedStyleFn,
    pub value: SelectedStyleFn,
    pub description: Rc<dyn Fn(&str) -> String>,
    pub cursor: String,
    pub hint: Rc<dyn Fn(&str) -> String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SettingsListOptions {
    pub enable_search: bool,
}

type ChangeCallback = Rc<RefCell<dyn FnMut(&str, &str)>>;
type CancelCallback = Rc<RefCell<dyn FnMut()>>;

struct SettingsState {
    items: Vec<SettingItem>,
    filtered_items: Vec<usize>,
    theme: SettingsListTheme,
    selected_index: i64,
    mouse_pressed_index: Option<i64>,
    max_visible: i64,
    on_change: ChangeCallback,
    on_cancel: CancelCallback,
    search_input: Option<Input>,
    search_enabled: bool,
    submenu_component: Option<ComponentRef>,
    submenu_item_index: Option<i64>,
    navigate_after_close: Option<String>,
    keys: SharedKeyContext,
}

fn truncate(text: &str, max_width: i64, ellipsis: &str) -> String {
    truncate_to_width(text, max_width as f64, ellipsis, false).unwrap_or_default()
}

fn width_of(text: &str) -> i64 {
    visible_width(text) as i64
}

fn with_focus(response: Option<MouseResponse>) -> Option<MouseResponse> {
    response.map(|response| match response {
        MouseResponse::Result(result) => MouseResponse::Result(TuiMouseEventResult {
            focus: true,
            ..result
        }),
        MouseResponse::Dispatched(forwarded) => MouseResponse::Dispatched(TuiMouseDispatchResult {
            focus: true,
            ..forwarded
        }),
    })
}

fn handled(render: Option<bool>, focus: bool) -> Option<MouseResponse> {
    Some(MouseResponse::Result(TuiMouseEventResult {
        handled: true,
        capture: false,
        focus,
        render,
    }))
}

impl SettingsState {
    fn display_items(&self) -> Vec<usize> {
        if self.search_enabled {
            self.filtered_items.clone()
        } else {
            (0..self.items.len()).collect()
        }
    }

    fn get_visible_range(&self, display_count: i64) -> (i64, i64) {
        let start_index = 0.max(
            (self.selected_index - self.max_visible.div_euclid(2))
                .min(display_count - self.max_visible),
        );
        (
            start_index,
            (start_index + self.max_visible).min(display_count),
        )
    }

    fn apply_filter(&mut self, query: &str) {
        let labelled: Vec<(usize, String)> = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| (index, item.label.clone()))
            .collect();
        self.filtered_items =
            fuzzy_filter(labelled, query, |entry: &(usize, String)| entry.1.as_str())
                .into_iter()
                .map(|(index, _)| index)
                .collect();
        self.selected_index = 0;
    }

    fn add_hint_line(&self, lines: &mut Vec<String>, width: i64) {
        let mut confirm_keys = self.keys.get_keys("tui.select.confirm");
        confirm_keys.push("space".to_string());
        let confirm = confirm_keys.join("/");
        let keys_hint = format!(
            "{confirm} to change · {} to cancel",
            self.keys.get_keys("tui.select.cancel").join("/")
        );
        lines.push(String::new());
        let hint = if self.search_enabled {
            format!("  Type to search · {keys_hint}")
        } else {
            format!("  {keys_hint}")
        };
        lines.push(truncate(&(self.theme.hint)(&hint), width, "..."));
    }

    fn render_main_list(&mut self, width: i64) -> Vec<String> {
        let mut lines = Vec::new();

        if self.search_enabled
            && let Some(search_input) = &mut self.search_input
        {
            lines.extend(search_input.render(width).iter().cloned());
            lines.push(String::new());
        }

        if self.items.is_empty() {
            lines.push((self.theme.hint)("  No settings available"));
            if self.search_enabled {
                self.add_hint_line(&mut lines, width);
            }
            return lines;
        }

        let display_items = self.display_items();
        if display_items.is_empty() {
            lines.push(truncate(
                &(self.theme.hint)("  No matching settings"),
                width,
                "...",
            ));
            self.add_hint_line(&mut lines, width);
            return lines;
        }

        let (start_index, end_index) = self.get_visible_range(display_items.len() as i64);

        let max_label_width = 36.min(
            self.items
                .iter()
                .map(|item| width_of(&item.label))
                .max()
                .unwrap_or(0),
        );

        for index in start_index..end_index {
            let Some(&item_index) = display_items.get(index as usize) else {
                continue;
            };
            let item = &self.items[item_index];

            let is_selected = index == self.selected_index;
            let prefix = if is_selected {
                self.theme.cursor.clone()
            } else {
                "  ".to_string()
            };
            let prefix_width = width_of(&prefix);

            let label_padded = format!(
                "{}{}",
                item.label,
                " ".repeat(0.max(max_label_width - width_of(&item.label)) as usize)
            );
            let label_text = (self.theme.label)(&label_padded, is_selected);

            let separator = "  ";
            let used_width = prefix_width + max_label_width + width_of(separator);
            let value_max_width = width - used_width - 2;

            let value_text = (self.theme.value)(
                &truncate(&item.current_value, value_max_width, ""),
                is_selected,
            );

            lines.push(truncate(
                &format!("{prefix}{label_text}{separator}{value_text}"),
                width,
                "...",
            ));
        }

        if start_index > 0 || end_index < display_items.len() as i64 {
            let scroll_text = format!("  ({}/{})", self.selected_index + 1, display_items.len());
            lines.push((self.theme.hint)(&truncate(&scroll_text, width - 2, "")));
        }

        let selected_item = usize::try_from(self.selected_index)
            .ok()
            .and_then(|index| display_items.get(index))
            .map(|item_index| &self.items[*item_index]);
        if let Some(description) = selected_item
            .and_then(|item| item.description.as_deref())
            .filter(|description| !description.is_empty())
        {
            lines.push(String::new());
            for line in wrap_text_with_ansi(description, (width - 4) as f64) {
                lines.push((self.theme.description)(&format!("  {line}")));
            }
        }

        self.add_hint_line(&mut lines, width);
        lines
    }
}

fn make_done(state: &Rc<RefCell<SettingsState>>, item_index: usize) -> SubmenuDone {
    let weak = Rc::downgrade(state);
    Rc::new(move |selected_value, options| {
        let Some(state) = weak.upgrade() else {
            return;
        };
        if let Some(value) = selected_value {
            let (id, on_change) = {
                let mut state = state.borrow_mut();
                state.items[item_index].current_value.clone_from(&value);
                (
                    state.items[item_index].id.clone(),
                    Rc::clone(&state.on_change),
                )
            };
            (*on_change.borrow_mut())(&id, &value);
        }
        if let Some(navigate_to) = options
            .and_then(|options| options.navigate_to)
            .filter(|navigate_to| !navigate_to.is_empty())
        {
            state.borrow_mut().navigate_after_close = Some(navigate_to);
        }
        close_submenu(&state);
    })
}

enum Activation {
    Submenu {
        item_index: usize,
        factory: SubmenuFactory,
        current_value: String,
        selected_index: i64,
    },
    Cycle {
        item_index: usize,
        value: String,
    },
}

fn activate_item(state: &Rc<RefCell<SettingsState>>) {
    let activation = {
        let borrowed = state.borrow();
        let display_items = borrowed.display_items();
        let Some(&item_index) = usize::try_from(borrowed.selected_index)
            .ok()
            .and_then(|index| display_items.get(index))
        else {
            return;
        };
        let item = &borrowed.items[item_index];
        if let Some(factory) = &item.submenu {
            Activation::Submenu {
                item_index,
                factory: Rc::clone(factory),
                current_value: item.current_value.clone(),
                selected_index: borrowed.selected_index,
            }
        } else if let Some(values) = item.values.as_ref().filter(|values| !values.is_empty()) {
            let next_index = values
                .iter()
                .position(|value| *value == item.current_value)
                .map_or(0, |index| (index + 1) % values.len());
            Activation::Cycle {
                item_index,
                value: values[next_index].clone(),
            }
        } else {
            return;
        }
    };

    match activation {
        Activation::Submenu {
            item_index,
            factory,
            current_value,
            selected_index,
        } => {
            state.borrow_mut().submenu_item_index = Some(selected_index);
            let done = make_done(state, item_index);
            let component = factory(&current_value, done);
            state.borrow_mut().submenu_component = Some(component);
        }
        Activation::Cycle { item_index, value } => {
            let (id, on_change) = {
                let mut borrowed = state.borrow_mut();
                borrowed.items[item_index].current_value.clone_from(&value);
                (
                    borrowed.items[item_index].id.clone(),
                    Rc::clone(&borrowed.on_change),
                )
            };
            (*on_change.borrow_mut())(&id, &value);
        }
    }
}

fn select_item(state: &Rc<RefCell<SettingsState>>, id: &str) {
    let mut borrowed = state.borrow_mut();
    let display_items = borrowed.display_items();
    if let Some(index) = display_items
        .iter()
        .position(|item_index| borrowed.items[*item_index].id == id)
    {
        borrowed.selected_index = index as i64;
    }
}

fn close_submenu(state: &Rc<RefCell<SettingsState>>) {
    let navigate_to = {
        let mut borrowed = state.borrow_mut();
        borrowed.submenu_component = None;
        borrowed.navigate_after_close.take()
    };
    if let Some(id) = navigate_to {
        state.borrow_mut().submenu_item_index = None;
        select_item(state, &id);
        activate_item(state);
    } else {
        let mut borrowed = state.borrow_mut();
        if let Some(index) = borrowed.submenu_item_index.take() {
            borrowed.selected_index = index;
        }
    }
}

pub struct SettingsList {
    state: Rc<RefCell<SettingsState>>,
}

impl SettingsList {
    pub fn new(
        keys: SharedKeyContext,
        items: Vec<SettingItem>,
        max_visible: i64,
        theme: SettingsListTheme,
        on_change: impl FnMut(&str, &str) + 'static,
        on_cancel: impl FnMut() + 'static,
        options: SettingsListOptions,
    ) -> Self {
        let search_input = options
            .enable_search
            .then(|| Input::new(Rc::clone(&keys), InputOptions::default()));
        Self {
            state: Rc::new(RefCell::new(SettingsState {
                filtered_items: (0..items.len()).collect(),
                items,
                theme,
                selected_index: 0,
                mouse_pressed_index: None,
                max_visible,
                on_change: Rc::new(RefCell::new(on_change)),
                on_cancel: Rc::new(RefCell::new(on_cancel)),
                search_input,
                search_enabled: options.enable_search,
                submenu_component: None,
                submenu_item_index: None,
                navigate_after_close: None,
                keys,
            })),
        }
    }

    /// Update an item's current value
    pub fn update_value(&mut self, id: &str, new_value: &str) {
        let mut state = self.state.borrow_mut();
        if let Some(item) = state.items.iter_mut().find(|item| item.id == id) {
            item.current_value = new_value.to_string();
        }
    }

    /// Move selection to the item with the given id (no-op if not found).
    pub fn select_item(&mut self, id: &str) {
        select_item(&self.state, id);
    }
}

impl Component for SettingsList {
    fn render(&mut self, width: i64) -> RenderedLines {
        let submenu = self.state.borrow().submenu_component.clone();
        if let Some(submenu) = submenu {
            return submenu.borrow_mut().render(width);
        }
        rendered(self.state.borrow_mut().render_main_list(width))
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        let submenu = self.state.borrow().submenu_component.clone();
        if let Some(submenu) = submenu {
            let response = submenu.borrow_mut().handle_mouse(event);
            return with_focus(response);
        }

        {
            let mut state = self.state.borrow_mut();
            if state.search_enabled
                && let Some(search_input) = &mut state.search_input
            {
                if event.y == 0 {
                    return with_focus(search_input.handle_mouse(event));
                }
                if event.y == 1 {
                    return None;
                }
            }
        }

        let click_activation;
        {
            let mut state = self.state.borrow_mut();
            let display_items = state.display_items();
            if display_items.is_empty() {
                return None;
            }
            if event.kind == TuiMouseEventType::Wheel
                && let Some(wheel_delta) = event.wheel_delta.filter(|delta| *delta != 0.0)
            {
                let delta = if wheel_delta < 0.0 { -1 } else { 1 };
                let previous_index = state.selected_index;
                state.selected_index =
                    0.max((display_items.len() as i64 - 1).min(state.selected_index + delta));
                return handled(Some(state.selected_index != previous_index), false);
            }
            if event.button != TuiMouseButton::Left
                || !matches!(
                    event.kind,
                    TuiMouseEventType::Press | TuiMouseEventType::Click
                )
            {
                return None;
            }

            let row_offset = if state.search_enabled { 2 } else { 0 };
            let (start_index, end_index) = state.get_visible_range(display_items.len() as i64);
            let item_index = start_index + event.y - row_offset;
            if item_index < start_index || item_index >= end_index {
                return None;
            }
            if event.kind == TuiMouseEventType::Press {
                state.mouse_pressed_index = Some(item_index);
                state.selected_index = item_index;
                return handled(None, true);
            }
            state.selected_index = state.mouse_pressed_index.take().unwrap_or(item_index);
            click_activation = true;
        }
        if click_activation {
            activate_item(&self.state);
        }
        handled(None, false)
    }

    fn handle_input(&mut self, data: &str) {
        let submenu = self.state.borrow().submenu_component.clone();
        if let Some(submenu) = submenu {
            submenu.borrow_mut().handle_input(data);
            return;
        }

        let keys = Rc::clone(&self.state.borrow().keys);
        let (display_count, page_index) = {
            let state = self.state.borrow();
            let display_count = state.display_items().len() as i64;
            (
                display_count,
                keys.select_page_index(
                    data,
                    state.selected_index,
                    display_count,
                    state.max_visible,
                ),
            )
        };
        if keys.matches(data, "tui.select.up") {
            if display_count == 0 {
                return;
            }
            let mut state = self.state.borrow_mut();
            state.selected_index = if state.selected_index == 0 {
                display_count - 1
            } else {
                state.selected_index - 1
            };
        } else if keys.matches(data, "tui.select.down") {
            if display_count == 0 {
                return;
            }
            let mut state = self.state.borrow_mut();
            state.selected_index = if state.selected_index == display_count - 1 {
                0
            } else {
                state.selected_index + 1
            };
        } else if let Some(page_index) = page_index {
            if display_count == 0 {
                return;
            }
            self.state.borrow_mut().selected_index = page_index;
        } else if keys.matches(data, "tui.select.confirm")
            || (data == " "
                && self
                    .state
                    .borrow()
                    .search_input
                    .as_ref()
                    .is_none_or(|input| input.get_value().is_empty()))
        {
            activate_item(&self.state);
        } else if keys.matches(data, "tui.select.cancel") {
            let on_cancel = Rc::clone(&self.state.borrow().on_cancel);
            (*on_cancel.borrow_mut())();
        } else {
            let mut state = self.state.borrow_mut();
            let search_enabled = state.search_enabled;
            let changed_query = match &mut state.search_input {
                Some(search_input) if search_enabled => {
                    let previous_query = search_input.get_value();
                    Component::handle_input(search_input, data);
                    let query = search_input.get_value();
                    (query != previous_query).then_some(query)
                }
                _ => None,
            };
            if let Some(query) = changed_query {
                state.apply_filter(&query);
            }
        }
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn captures_viewport_input(&self) -> bool {
        true
    }

    fn invalidate(&mut self) {
        let submenu = self.state.borrow().submenu_component.clone();
        if let Some(submenu) = submenu {
            submenu.borrow_mut().invalidate();
        }
    }
}
