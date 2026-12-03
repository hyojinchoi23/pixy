use std::collections::BTreeMap;

use super::*;

use crate::alt_screen_search::{NavigationDirection, get_alt_screen_search_match_key};
use crate::components::input::{Input, InputOptions};
use crate::layout::{get_scroll_view_box, get_scrollbar_geometry};
use crate::terminal_image::is_image_line;
use crate::tui::{OverlayAnchor, OverlayMarginSpec, OverlayOptions, SizeValue, cell_width};
use crate::utils::slice_by_column;

pub(super) enum AnsiPart<'a> {
    Text(&'a str),
    Code(&'a str),
}

pub(super) fn ansi_parts(text: &str) -> Vec<AnsiPart<'_>> {
    let mut parts = Vec::new();
    let mut plain_start = 0;
    let mut utf16_index = 0usize;
    let mut skip_until = 0usize;
    for (byte_index, ch) in text.char_indices() {
        if byte_index < skip_until {
            continue;
        }
        if ch == '\x1b'
            && let Some(ansi) = crate::utils::extract_ansi_code(text, utf16_index as f64)
        {
            if byte_index > plain_start {
                parts.push(AnsiPart::Text(&text[plain_start..byte_index]));
            }
            parts.push(AnsiPart::Code(ansi.code));
            skip_until = byte_index + ansi.code.len();
            plain_start = skip_until;
            utf16_index += ansi.length;
            continue;
        }
        utf16_index += ch.len_utf16();
    }
    if plain_start < text.len() {
        parts.push(AnsiPart::Text(&text[plain_start..]));
    }
    parts
}

impl AltScreen {
    pub(super) fn toggle_search(&mut self, core: &mut TuiCore) {
        if self.active_search.is_some() {
            self.close_search(core);
            return;
        }
        let pending = Rc::clone(&self.pending_search_query);
        let keys = Rc::clone(&self.keys);
        let input = Input::new(
            Rc::clone(&keys),
            InputOptions {
                prompt: Some(" ".to_string()),
                placeholder: Some("Find in transcript".to_string()),
                placeholder_style: Some(Rc::new(|text| format!("\x1b[2m{text}\x1b[22m"))),
            },
        );
        let button_style = Rc::clone(&self.search_navigation_button_style);
        let component = Rc::new(RefCell::new(AltScreenSearchComponent::new(
            Box::new(input),
            Box::new(move |query| {
                *pending.borrow_mut() = Some(query.to_string());
            }),
            Some(Box::new(move |text, hovered| button_style(text, hovered))),
            keys.keybindings(),
            core.env.host.platform(),
        )));
        self.active_search = Some(ActiveSearch {
            component: Rc::clone(&component),
            index: AltScreenSearchIndex::new(),
            overlay: None,
            query: String::new(),
            matches: Vec::new(),
            selected_index: -1,
            selected_key: None,
            anchor_row: self.primary_scroll_view().borrow().scroll_top(),
            selection_mode: SearchSelectionMode::Query,
        });
        let component_ref: ComponentRef = component;
        let handle = core.show_overlay(
            component_ref,
            Some(OverlayOptions {
                anchor: Some(OverlayAnchor::TopRight),
                width: Some(SizeValue::Percent(40.0)),
                min_width: Some(32),
                margin: Some(OverlayMarginSpec::All(1)),
                ..OverlayOptions::default()
            }),
        );
        if let Some(search) = &mut self.active_search {
            search.overlay = Some(handle);
        }
    }

    pub(super) fn close_search(&mut self, core: &mut TuiCore) {
        let Some(search) = self.active_search.take() else {
            return;
        };
        if let Some(handle) = search.overlay {
            core.overlay_hide(handle);
        }
        core.request_render_soft();
    }

    pub(super) fn apply_pending_search_query(&mut self, core: &mut TuiCore) {
        let pending = self.pending_search_query.borrow_mut().take();
        if let Some(query) = pending {
            self.update_search_query(core, &query);
        }
    }

    fn update_search_query(&mut self, core: &mut TuiCore, query: &str) {
        let scroll_top = self.primary_scroll_view().borrow().scroll_top();
        let Some(search) = &mut self.active_search else {
            return;
        };
        if query == search.query {
            return;
        }
        let selected = usize::try_from(search.selected_index)
            .ok()
            .and_then(|index| search.matches.get(index));
        search.anchor_row = selected
            .and_then(|selected| selected.segments.first())
            .map_or(scroll_top, |segment| segment.row as i64);
        search.query = query.to_string();
        search.selection_mode = SearchSelectionMode::Query;
        search.component.borrow_mut().set_result(-1, 0);
        core.request_render_soft();
    }

    pub(super) fn navigate_search(&mut self, core: &mut TuiCore, direction: i64) {
        let Some(search) = &mut self.active_search else {
            return;
        };
        if search.query.is_empty() {
            return;
        }
        search.selection_mode = if direction < 0 {
            SearchSelectionMode::Previous
        } else {
            SearchSelectionMode::Next
        };
        core.request_render_soft();
    }

    fn get_search_navigation_direction_at(
        &self,
        core: &TuiCore,
        x: i64,
        y: i64,
    ) -> Option<NavigationDirection> {
        let search = self.active_search.as_ref()?;
        let bounds = core.overlay_bounds(search.overlay?)?;
        if x < bounds.col
            || x >= bounds.col + bounds.width
            || y < bounds.row
            || y >= bounds.row + bounds.height
        {
            return None;
        }
        search
            .component
            .borrow()
            .get_navigation_direction_at(y - bounds.row, x - bounds.col)
    }

    pub(super) fn handle_search_mouse_event(
        &mut self,
        core: &mut TuiCore,
        event: SgrMouseEvent,
    ) -> bool {
        let Some(search) = &self.active_search else {
            return false;
        };
        let component = Rc::clone(&search.component);
        let direction = self.get_search_navigation_direction_at(core, event.x, event.y);
        if component
            .borrow_mut()
            .set_hovered_navigation_direction(direction)
        {
            core.request_render_soft();
        }
        let Some(direction) = direction else {
            return false;
        };
        if event.release || (event.button & 32) != 0 || (event.button & 3) != 0 {
            return false;
        }
        self.navigate_search(
            core,
            match direction {
                NavigationDirection::Previous => -1,
                NavigationDirection::Next => 1,
            },
        );
        true
    }

    pub(super) fn refresh_search(&mut self, _core: &mut TuiCore, layout: &LayoutFrame) -> bool {
        let scroll_view = layout
            .primary_scroll_view
            .clone()
            .unwrap_or_else(|| Rc::clone(&self.implicit_state));
        let Some(search) = &mut self.active_search else {
            return false;
        };
        let layout_box = get_scroll_view_box(layout, &scroll_view);
        let lines = layout_box.and_then(|layout_box| layout_box.scroll_content_lines.clone());
        let query_is_blank = search.query.trim_matches(crate::js::whitespace).is_empty();
        let Some(lines) = lines.filter(|_| !query_is_blank) else {
            search.matches = Vec::new();
            search.selected_index = -1;
            search.selected_key = None;
            search.selection_mode = SearchSelectionMode::Retain;
            search.component.borrow_mut().set_result(-1, 0);
            return false;
        };

        let should_reveal_selection = search.selection_mode != SearchSelectionMode::Retain;
        let query = search.query.clone();
        let result = search.index.search(&lines, &query);
        let changed = result.changed;
        let matches = result.matches.to_vec();
        search.matches = matches.clone();
        if !changed && search.selection_mode == SearchSelectionMode::Retain {
            return false;
        }

        let match_count = matches.len() as i64;
        let exact_index = if changed {
            match &search.selected_key {
                Some(key) => matches
                    .iter()
                    .position(|candidate| &get_alt_screen_search_match_key(candidate) == key)
                    .map_or(-1, |index| index as i64),
                None => -1,
            }
        } else {
            search.selected_index
        };
        let mut selected_index = -1;
        if match_count > 0 {
            match search.selection_mode {
                SearchSelectionMode::Query => {
                    let mut low = 0usize;
                    let mut high = matches.len();
                    while low < high {
                        let middle = low + (high - low) / 2;
                        let row = matches[middle]
                            .segments
                            .first()
                            .map_or(0, |segment| segment.row as i64);
                        if row < search.anchor_row {
                            low = middle + 1;
                        } else {
                            high = middle;
                        }
                    }
                    selected_index = if low < matches.len() { low as i64 } else { 0 };
                }
                SearchSelectionMode::Next => {
                    let base_index = if exact_index >= 0 {
                        exact_index
                    } else {
                        search.selected_index.min(match_count - 1)
                    };
                    selected_index = if base_index < 0 {
                        0
                    } else {
                        (base_index + 1) % match_count
                    };
                }
                SearchSelectionMode::Previous => {
                    let base_index = if exact_index >= 0 {
                        exact_index
                    } else {
                        search.selected_index.min(match_count - 1)
                    };
                    selected_index = if base_index < 0 {
                        match_count - 1
                    } else {
                        (base_index - 1 + match_count) % match_count
                    };
                }
                SearchSelectionMode::Retain => {
                    selected_index = if exact_index >= 0 {
                        exact_index
                    } else {
                        search.selected_index.max(0).min(match_count - 1)
                    };
                }
            }
        }

        search.selected_index = selected_index;
        search.selected_key = usize::try_from(selected_index)
            .ok()
            .map(|index| get_alt_screen_search_match_key(&matches[index]));
        search.selection_mode = SearchSelectionMode::Retain;
        search
            .component
            .borrow_mut()
            .set_result(selected_index, match_count);
        if !should_reveal_selection {
            return false;
        }

        let selected = usize::try_from(selected_index)
            .ok()
            .and_then(|index| matches.get(index));
        let first_segment = selected.and_then(|selected| selected.segments.first());
        let last_segment = selected.and_then(|selected| selected.segments.last());
        let (Some(_), Some(first_segment), Some(last_segment)) =
            (layout_box, first_segment, last_segment)
        else {
            return false;
        };
        let viewport_height = scroll_view.borrow().viewport_height();
        if viewport_height <= 0 {
            return false;
        }
        let before = scroll_view.borrow().scroll_top();
        let visible_bottom = before + viewport_height - 1;
        let mut target = before;
        if (first_segment.row as i64) < before || (last_segment.row as i64) > visible_bottom {
            target = first_segment.row as i64 - viewport_height / 3;
        }
        scroll_view.borrow_mut().scroll_to(target, true);
        scroll_view.borrow().scroll_top() != before
    }

    fn apply_search_text_highlight(&self, text: &str, current: bool) -> String {
        let style = if current {
            &self.search_current_match_style
        } else {
            &self.search_match_style
        };
        let mut result = String::new();
        for part in ansi_parts(text) {
            match part {
                AnsiPart::Text(plain) => result.push_str(&style(plain)),
                AnsiPart::Code(code) => result.push_str(code),
            }
        }
        result
    }

    pub(super) fn apply_search_highlights(
        &self,
        screen: Vec<String>,
        layout: &LayoutFrame,
        columns: i64,
    ) -> Vec<String> {
        let Some(search) = &self.active_search else {
            return screen;
        };
        if search.selected_index < 0 || search.matches.is_empty() {
            return screen;
        }
        let scroll_view = layout
            .primary_scroll_view
            .clone()
            .unwrap_or_else(|| Rc::clone(&self.implicit_state));
        let Some(layout_box) = get_scroll_view_box(layout, &scroll_view) else {
            return screen;
        };

        let mut ranges_by_row: BTreeMap<i64, Vec<SearchHighlightRange>> = BTreeMap::new();
        let scrollbar_column = get_scrollbar_geometry(layout_box, false).map(|g| g.column);
        let rect = layout_box.rect;
        let clip = layout_box.clip;
        let min_row = 0.max(rect.y).max(clip.y);
        let max_row = (screen.len() as i64)
            .min(rect.y + rect.height)
            .min(clip.y + clip.height);
        let min_column = 0.max(rect.x).max(clip.x);
        let max_column = columns
            .min(rect.x + rect.width)
            .min(clip.x + clip.width)
            .min(scrollbar_column.unwrap_or(i64::MAX));
        let scroll_top = scroll_view.borrow().scroll_top();
        let min_content_row = scroll_top + min_row - rect.y;
        let max_content_row = scroll_top + max_row - rect.y - 1;
        let mut low = 0usize;
        let mut high = search.matches.len();
        while low < high {
            let middle = low + (high - low) / 2;
            let last_row = search.matches[middle]
                .segments
                .last()
                .map_or(-1, |segment| segment.row as i64);
            if last_row < min_content_row {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        for match_index in low..search.matches.len() {
            let search_match = &search.matches[match_index];
            if search_match
                .segments
                .first()
                .map_or(0, |segment| segment.row as i64)
                > max_content_row
            {
                break;
            }
            for segment in &search_match.segments {
                let row = rect.y + segment.row as i64 - scroll_top;
                if row < min_row || row >= max_row {
                    continue;
                }
                let start_col = min_column.max(rect.x + segment.start_col);
                let end_col = max_column.min(rect.x + segment.end_col);
                if end_col <= start_col {
                    continue;
                }
                ranges_by_row
                    .entry(row)
                    .or_default()
                    .push(SearchHighlightRange {
                        start_col,
                        end_col,
                        current: match_index as i64 == search.selected_index,
                    });
            }
        }

        let mut result = screen;
        for (row, mut ranges) in ranges_by_row {
            let mut line = result[row as usize].clone();
            if is_image_line(&line) {
                continue;
            }
            let line_width = cell_width(&line);
            ranges.sort_by_key(|range| std::cmp::Reverse(range.start_col));
            for range in ranges {
                let start_col = range.start_col.min(line_width);
                let end_col = range.end_col.min(line_width);
                if end_col <= start_col {
                    continue;
                }
                let before = slice_by_column(&line, 0.0, start_col as f64, true);
                let highlighted =
                    slice_by_column(&line, start_col as f64, (end_col - start_col) as f64, true);
                let after = slice_by_column(
                    &line,
                    end_col as f64,
                    (line_width - end_col).max(0) as f64,
                    true,
                );
                line = format!(
                    "{before}{}{after}",
                    self.apply_search_text_highlight(&highlighted, range.current)
                );
            }
            result[row as usize] = line;
        }
        result
    }
}
