use std::rc::Rc;

use crate::js;
use crate::key_context::SharedKeyContext;
use crate::tui::{
    Component, MouseResponse, RenderedLines, TuiMouseButton, TuiMouseEvent, TuiMouseEventResult,
    TuiMouseEventType, rendered,
};
use crate::utils::{truncate_to_width, visible_width};

const DEFAULT_PRIMARY_COLUMN_WIDTH: i64 = 32;
const PRIMARY_COLUMN_GAP: i64 = 2;
const MIN_DESCRIPTION_WIDTH: i64 = 10;

fn normalize_to_single_line(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut in_break = false;
    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            if !in_break {
                output.push(' ');
            }
            in_break = true;
        } else {
            in_break = false;
            output.push(ch);
        }
    }
    output.trim_matches(js::whitespace).to_string()
}

fn truncate(text: &str, max_width: i64) -> String {
    truncate_to_width(text, max_width as f64, "", false).unwrap_or_default()
}

fn width_of(text: &str) -> i64 {
    visible_width(text) as i64
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone)]
pub struct SelectListTheme {
    pub selected_prefix: Rc<dyn Fn(&str) -> String>,
    pub selected_text: Rc<dyn Fn(&str) -> String>,
    pub description: Rc<dyn Fn(&str) -> String>,
    pub scroll_info: Rc<dyn Fn(&str) -> String>,
    pub no_match: Rc<dyn Fn(&str) -> String>,
}

pub struct SelectListTruncatePrimaryContext<'a> {
    pub text: &'a str,
    pub max_width: i64,
    pub column_width: i64,
    pub item: &'a SelectItem,
    pub is_selected: bool,
}

pub type TruncatePrimary = Rc<dyn Fn(&SelectListTruncatePrimaryContext<'_>) -> String>;

#[derive(Clone, Default)]
pub struct SelectListLayoutOptions {
    pub min_primary_column_width: Option<i64>,
    pub max_primary_column_width: Option<i64>,
    pub truncate_primary: Option<TruncatePrimary>,
}

pub type ItemCallback = Box<dyn FnMut(&SelectItem)>;

pub struct SelectList {
    items: Vec<SelectItem>,
    filtered_items: Vec<SelectItem>,
    selected_index: i64,
    mouse_pressed_index: Option<i64>,
    max_visible: i64,
    theme: SelectListTheme,
    layout: SelectListLayoutOptions,
    keys: SharedKeyContext,
    pub on_select: Option<ItemCallback>,
    pub on_cancel: Option<Box<dyn FnMut()>>,
    pub on_selection_change: Option<ItemCallback>,
}

impl SelectList {
    pub fn new(
        keys: SharedKeyContext,
        items: Vec<SelectItem>,
        max_visible: i64,
        theme: SelectListTheme,
        layout: SelectListLayoutOptions,
    ) -> Self {
        Self {
            filtered_items: items.clone(),
            items,
            selected_index: 0,
            mouse_pressed_index: None,
            max_visible,
            theme,
            layout,
            keys,
            on_select: None,
            on_cancel: None,
            on_selection_change: None,
        }
    }

    pub fn set_filter(&mut self, filter: &str) {
        let filter = filter.to_lowercase();
        self.filtered_items = self
            .items
            .iter()
            .filter(|item| item.value.to_lowercase().starts_with(&filter))
            .cloned()
            .collect();
        self.selected_index = 0;
    }

    pub fn set_selected_index(&mut self, index: i64) {
        self.selected_index = 0.max(index.min(self.filtered_items.len() as i64 - 1));
    }

    pub fn get_selected_item(&self) -> Option<SelectItem> {
        self.selected().cloned()
    }

    fn selected(&self) -> Option<&SelectItem> {
        usize::try_from(self.selected_index)
            .ok()
            .and_then(|index| self.filtered_items.get(index))
    }

    fn get_visible_range(&self) -> (i64, i64) {
        let count = self.filtered_items.len() as i64;
        let start_index = 0.max(
            (self.selected_index - self.max_visible.div_euclid(2)).min(count - self.max_visible),
        );
        (start_index, (start_index + self.max_visible).min(count))
    }

    fn get_primary_column_bounds(&self) -> (i64, i64) {
        let raw_min = self
            .layout
            .min_primary_column_width
            .or(self.layout.max_primary_column_width)
            .unwrap_or(DEFAULT_PRIMARY_COLUMN_WIDTH);
        let raw_max = self
            .layout
            .max_primary_column_width
            .or(self.layout.min_primary_column_width)
            .unwrap_or(DEFAULT_PRIMARY_COLUMN_WIDTH);
        (1.max(raw_min.min(raw_max)), 1.max(raw_min.max(raw_max)))
    }

    fn get_primary_column_width(&self) -> i64 {
        let (min, max) = self.get_primary_column_bounds();
        let widest_primary = self.filtered_items.iter().fold(0, |widest, item| {
            widest.max(width_of(Self::get_display_value(item)) + PRIMARY_COLUMN_GAP)
        });
        min.max(widest_primary.min(max))
    }

    fn get_display_value(item: &SelectItem) -> &str {
        if item.label.is_empty() {
            &item.value
        } else {
            &item.label
        }
    }

    fn truncate_primary(
        &self,
        item: &SelectItem,
        is_selected: bool,
        max_width: i64,
        column_width: i64,
    ) -> String {
        let display_value = Self::get_display_value(item);
        let truncated_value = match &self.layout.truncate_primary {
            Some(truncate_primary) => truncate_primary(&SelectListTruncatePrimaryContext {
                text: display_value,
                max_width,
                column_width,
                item,
                is_selected,
            }),
            None => truncate(display_value, max_width),
        };
        truncate(&truncated_value, max_width)
    }

    fn render_item(
        &self,
        item: &SelectItem,
        is_selected: bool,
        width: i64,
        description_single_line: Option<&str>,
        primary_column_width: i64,
    ) -> String {
        let prefix = if is_selected { "→ " } else { "  " };
        let prefix_width = width_of(prefix);

        if let Some(description) = description_single_line
            && width > 40
        {
            let effective_primary_column_width =
                1.max(primary_column_width.min(width - prefix_width - 4));
            let max_primary_width = 1.max(effective_primary_column_width - PRIMARY_COLUMN_GAP);
            let truncated_value = self.truncate_primary(
                item,
                is_selected,
                max_primary_width,
                effective_primary_column_width,
            );
            let truncated_value_width = width_of(&truncated_value);
            let spacing_len = 1.max(effective_primary_column_width - truncated_value_width);
            let spacing = " ".repeat(spacing_len as usize);
            let description_start = prefix_width + truncated_value_width + spacing_len;
            let remaining_width = width - description_start - 2;

            if remaining_width > MIN_DESCRIPTION_WIDTH {
                let truncated_desc = truncate(description, remaining_width);
                if is_selected {
                    return (self.theme.selected_text)(&format!(
                        "{prefix}{truncated_value}{spacing}{truncated_desc}"
                    ));
                }
                let desc_text = (self.theme.description)(&format!("{spacing}{truncated_desc}"));
                return format!("{prefix}{truncated_value}{desc_text}");
            }
        }

        let max_width = width - prefix_width - 2;
        let truncated_value = self.truncate_primary(item, is_selected, max_width, max_width);
        if is_selected {
            return (self.theme.selected_text)(&format!("{prefix}{truncated_value}"));
        }
        format!("{prefix}{truncated_value}")
    }

    fn notify_selection_change(&mut self) {
        let Some(selected_item) = self.selected().cloned() else {
            return;
        };
        if let Some(on_selection_change) = &mut self.on_selection_change {
            on_selection_change(&selected_item);
        }
    }

    fn notify_select(&mut self) {
        let Some(selected_item) = self.selected().cloned() else {
            return;
        };
        if let Some(on_select) = &mut self.on_select {
            on_select(&selected_item);
        }
    }
}

fn handled(render: Option<bool>, focus: bool) -> Option<MouseResponse> {
    Some(MouseResponse::Result(TuiMouseEventResult {
        handled: true,
        capture: false,
        focus,
        render,
    }))
}

impl Component for SelectList {
    fn render(&mut self, width: i64) -> RenderedLines {
        let mut lines = Vec::new();

        if self.filtered_items.is_empty() {
            lines.push((self.theme.no_match)("  No matching commands"));
            return rendered(lines);
        }

        let primary_column_width = self.get_primary_column_width();
        let (start_index, end_index) = self.get_visible_range();

        for index in start_index..end_index {
            let Some(item) = self.filtered_items.get(index as usize) else {
                continue;
            };
            let is_selected = index == self.selected_index;
            let description_single_line = item
                .description
                .as_deref()
                .filter(|description| !description.is_empty())
                .map(normalize_to_single_line);
            lines.push(self.render_item(
                item,
                is_selected,
                width,
                description_single_line.as_deref(),
                primary_column_width,
            ));
        }

        if start_index > 0 || end_index < self.filtered_items.len() as i64 {
            let scroll_text = format!(
                "  ({}/{})",
                self.selected_index + 1,
                self.filtered_items.len()
            );
            lines.push((self.theme.scroll_info)(&truncate(&scroll_text, width - 2)));
        }

        rendered(lines)
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        if self.filtered_items.is_empty() {
            return None;
        }
        if event.kind == TuiMouseEventType::Wheel
            && let Some(wheel_delta) = event.wheel_delta.filter(|delta| *delta != 0.0)
        {
            let delta = if wheel_delta < 0.0 { -1 } else { 1 };
            let previous_index = self.selected_index;
            self.selected_index =
                0.max((self.filtered_items.len() as i64 - 1).min(self.selected_index + delta));
            if self.selected_index != previous_index {
                self.notify_selection_change();
            }
            return handled(Some(self.selected_index != previous_index), false);
        }
        if event.button != TuiMouseButton::Left
            || !matches!(
                event.kind,
                TuiMouseEventType::Press | TuiMouseEventType::Click
            )
        {
            return None;
        }
        let (start_index, end_index) = self.get_visible_range();
        let item_index = start_index + event.y;
        if item_index < start_index || item_index >= end_index {
            return None;
        }

        if event.kind == TuiMouseEventType::Press {
            self.mouse_pressed_index = Some(item_index);
            if self.selected_index != item_index {
                self.selected_index = item_index;
                self.notify_selection_change();
            }
            return handled(None, true);
        }
        let clicked_index = self.mouse_pressed_index.take().unwrap_or(item_index);
        let changed = self.selected_index != clicked_index;
        self.selected_index = clicked_index;
        if changed {
            self.notify_selection_change();
        }
        self.notify_select();
        handled(None, false)
    }

    fn handle_input(&mut self, key_data: &str) {
        let keys = Rc::clone(&self.keys);
        let page_index = keys.select_page_index(
            key_data,
            self.selected_index,
            self.filtered_items.len() as i64,
            self.max_visible,
        );
        let last = self.filtered_items.len() as i64 - 1;
        if keys.matches(key_data, "tui.select.up") {
            self.selected_index = if self.selected_index == 0 {
                last
            } else {
                self.selected_index - 1
            };
            self.notify_selection_change();
        } else if keys.matches(key_data, "tui.select.down") {
            self.selected_index = if self.selected_index == last {
                0
            } else {
                self.selected_index + 1
            };
            self.notify_selection_change();
        } else if let Some(page_index) = page_index {
            if self.filtered_items.is_empty() || page_index == self.selected_index {
                return;
            }
            self.selected_index = page_index;
            self.notify_selection_change();
        } else if keys.matches(key_data, "tui.select.confirm") {
            self.notify_select();
        } else if keys.matches(key_data, "tui.select.cancel")
            && let Some(on_cancel) = &mut self.on_cancel
        {
            on_cancel();
        }
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn captures_viewport_input(&self) -> bool {
        true
    }
}
