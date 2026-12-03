use base64::Engine;

use super::search::{AnsiPart, ansi_parts};
use super::*;

use crate::layout::get_scroll_view_box;
use crate::terminal_image::is_image_line;
use crate::tui::{TuiMouseEventType, cell_width};
use crate::utils::{
    get_grapheme_cell_range, get_osc8_link_at_column, slice_by_column, strip_terminal_sequences,
    word_segments,
};

fn trim_end(text: &str) -> &str {
    text.trim_end_matches(crate::js::whitespace)
}

impl AltScreen {
    pub(super) fn terminal_size(core: &TuiCore) -> (i64, i64) {
        let terminal = core.terminal.borrow();
        (terminal.columns() as i64, terminal.rows() as i64)
    }

    pub(super) fn clear_text_selection(&mut self) {
        self.stop_selection_auto_scroll();
        self.selection_press_active = false;
        self.selection_anchor = None;
        self.selection_focus = None;
        self.selection_granularity = SelectionGranularity::Character;
        self.selection_initial_range = None;
        self.pressed_url = None;
        self.selection_dragged = false;
    }

    fn get_scroll_selection_point(
        &self,
        core: &TuiCore,
        scroll_view: &ScrollViewRef,
        x: i64,
        y: i64,
    ) -> Option<SelectionPoint> {
        let layout = self.current_layout.as_ref()?;
        let layout_box = get_scroll_view_box(layout, scroll_view)?;
        if layout_box.rect.height <= 0 || layout_box.clip.height <= 0 {
            return None;
        }
        let (_, rows) = Self::terminal_size(core);
        let rect = layout_box.rect;
        let clip = layout_box.clip;
        let visible_top = 0.max(rect.y).max(clip.y);
        let visible_bottom = (rows - 1)
            .min(rect.y + rect.height - 1)
            .min(clip.y + clip.height - 1);
        if visible_bottom < visible_top {
            return None;
        }
        let pointer_row = visible_top.max(visible_bottom.min(y));
        let max_content_row = 0.max(
            layout_box
                .scroll_content_lines
                .as_ref()
                .map_or(1, |lines| lines.len() as i64)
                - 1,
        );
        let scroll_top = scroll_view.borrow().scroll_top();
        Some(SelectionPoint {
            row: 0.max(max_content_row.min(scroll_top + pointer_row - rect.y)),
            col: 0.max((rect.width - 1).min(x - rect.x)),
            scroll_view: Some(Rc::clone(scroll_view)),
            boundary: false,
        })
    }

    pub(super) fn get_selection_point(
        &self,
        core: &TuiCore,
        event: &SgrMouseEvent,
        scroll_view: Option<&ScrollViewRef>,
    ) -> SelectionPoint {
        if let Some(scroll_view) = scroll_view
            && let Some(point) =
                self.get_scroll_selection_point(core, scroll_view, event.x, event.y)
        {
            return point;
        }
        let (columns, rows) = Self::terminal_size(core);
        SelectionPoint {
            row: 0.max((rows - 1).min(event.y)),
            col: 0.max((columns - 1).min(event.x)),
            scroll_view: None,
            boundary: false,
        }
    }

    fn get_selection_source_line(&self, point: &SelectionPoint) -> String {
        if let (Some(scroll_view), Some(layout)) = (&point.scroll_view, &self.current_layout)
            && let Some(lines) = get_scroll_view_box(layout, scroll_view)
                .and_then(|layout_box| layout_box.scroll_content_lines.as_ref())
        {
            return usize::try_from(point.row)
                .ok()
                .and_then(|row| lines.get(row))
                .cloned()
                .unwrap_or_default();
        }
        usize::try_from(point.row)
            .ok()
            .and_then(|row| self.previous_screen.get(row))
            .cloned()
            .unwrap_or_default()
    }

    fn get_word_selection(&self, point: &SelectionPoint) -> Option<SelectionRange> {
        struct Segment {
            start: i64,
            end: i64,
            selectable: bool,
            joiner: bool,
        }
        let source = self.get_selection_source_line(point);
        let line = strip_terminal_sequences(&source);
        let mut segments: Vec<Segment> = Vec::new();
        let mut start = 0;
        for segment in word_segments(&line) {
            let end = start + cell_width(segment.segment);
            let joiner = TERMINAL_WORD_SELECTION_JOINERS.contains(&segment.segment);
            segments.push(Segment {
                start,
                end,
                selectable: segment.is_word_like || joiner,
                joiner,
            });
            start = end;
        }
        let clicked = segments
            .iter()
            .position(|segment| point.col >= segment.start && point.col < segment.end)?;
        let can_join = |left: &Segment, right: &Segment| {
            left.selectable && right.selectable && (left.joiner || right.joiner)
        };
        let mut selection_start = segments[clicked].start;
        let mut selection_end = segments[clicked].end;
        let mut index = clicked;
        while index > 0 && can_join(&segments[index - 1], &segments[index]) {
            selection_start = segments[index - 1].start;
            index -= 1;
        }
        let mut index = clicked;
        while index + 1 < segments.len() && can_join(&segments[index], &segments[index + 1]) {
            selection_end = segments[index + 1].end;
            index += 1;
        }
        Some(SelectionRange {
            start: SelectionPoint {
                col: selection_start,
                ..point.clone()
            },
            end: SelectionPoint {
                col: selection_end,
                boundary: true,
                ..point.clone()
            },
        })
    }

    fn get_line_selection(&self, point: &SelectionPoint) -> SelectionRange {
        SelectionRange {
            start: SelectionPoint {
                col: 0,
                ..point.clone()
            },
            end: SelectionPoint {
                col: cell_width(&self.get_selection_source_line(point)),
                boundary: true,
                ..point.clone()
            },
        }
    }

    pub(super) fn update_selection_focus(&mut self, point: SelectionPoint) {
        let Some(initial) = self.selection_initial_range.clone() else {
            self.selection_focus = Some(point);
            return;
        };
        if self.selection_granularity == SelectionGranularity::Character {
            self.selection_focus = Some(point);
            return;
        }
        let range = if self.selection_granularity == SelectionGranularity::Word {
            self.get_word_selection(&point)
        } else {
            Some(self.get_line_selection(&point))
        };
        let Some(range) = range else {
            return;
        };
        let target_before_initial = range.start.row < initial.start.row
            || (range.start.row == initial.start.row && range.start.col < initial.start.col);
        if target_before_initial {
            self.selection_anchor = Some(initial.end);
            self.selection_focus = Some(range.start);
        } else {
            self.selection_anchor = Some(initial.start);
            self.selection_focus = Some(range.end);
        }
    }

    pub(super) fn get_click_count(
        &mut self,
        core: &TuiCore,
        point: &SelectionPoint,
        word: &Option<SelectionRange>,
    ) -> u32 {
        let now = core.clock();
        let count = match (word, &self.last_click) {
            (Some(word), Some(previous))
                if now - previous.timestamp <= DOUBLE_CLICK_INTERVAL_MS
                    && previous.row == point.row
                    && same_optional_scroll_view(&previous.scroll_view, &point.scroll_view)
                    && previous.word_start == word.start.col
                    && previous.word_end == word.end.col =>
            {
                (previous.count % 3) + 1
            }
            _ => 1,
        };
        self.last_click = word.as_ref().map(|word| ClickTarget {
            timestamp: now,
            count,
            row: point.row,
            scroll_view: point.scroll_view.clone(),
            word_start: word.start.col,
            word_end: word.end.col,
        });
        count
    }

    pub(super) fn update_selection_auto_scroll(&mut self, core: &TuiCore, event: &SgrMouseEvent) {
        let scroll_view = self
            .selection_anchor
            .as_ref()
            .and_then(|anchor| anchor.scroll_view.clone());
        let (Some(scroll_view), Some(layout)) = (scroll_view, &self.current_layout) else {
            self.stop_selection_auto_scroll();
            return;
        };
        let Some(layout_box) = get_scroll_view_box(layout, &scroll_view) else {
            self.stop_selection_auto_scroll();
            return;
        };
        if layout_box.rect.height <= 0 || layout_box.clip.height <= 0 {
            self.stop_selection_auto_scroll();
            return;
        }
        let (_, rows) = Self::terminal_size(core);
        let rect = layout_box.rect;
        let clip = layout_box.clip;
        let visible_top = 0.max(rect.y).max(clip.y);
        let visible_bottom = (rows - 1)
            .min(rect.y + rect.height - 1)
            .min(clip.y + clip.height - 1);
        self.selection_drag_pointer = Some((event.x, event.y));
        self.selection_auto_scroll_direction = if event.y <= visible_top {
            -1
        } else if event.y >= visible_bottom {
            1
        } else {
            0
        };
        if self.selection_auto_scroll_direction == 0 {
            self.stop_selection_auto_scroll();
            return;
        }
        if self.selection_auto_scroll_deadline.is_some() {
            return;
        }
        self.selection_auto_scroll_deadline =
            Some(core.clock() + SELECTION_AUTO_SCROLL_INTERVAL_MS);
    }

    pub(super) fn auto_scroll_selection(&mut self, core: &mut TuiCore) {
        let scroll_view = self
            .selection_anchor
            .as_ref()
            .and_then(|anchor| anchor.scroll_view.clone());
        let pointer = self.selection_drag_pointer;
        let direction = self.selection_auto_scroll_direction;
        let (Some(scroll_view), Some((x, y))) = (scroll_view, pointer) else {
            self.stop_selection_auto_scroll();
            return;
        };
        if direction == 0 {
            self.stop_selection_auto_scroll();
            return;
        }
        let remaining = scroll_view.borrow_mut().scroll_by(direction);
        if remaining == direction {
            self.stop_selection_auto_scroll();
            return;
        }
        if let Some(point) = self.get_scroll_selection_point(core, &scroll_view, x, y) {
            self.update_selection_focus(point);
        }
        core.request_view_render();
    }

    pub(super) fn stop_selection_auto_scroll(&mut self) {
        self.selection_auto_scroll_deadline = None;
        self.selection_auto_scroll_direction = 0;
        self.selection_drag_pointer = None;
    }

    pub(super) fn handle_selection_mouse_event(
        &mut self,
        core: &mut TuiCore,
        event: SgrMouseEvent,
    ) {
        let button = event.button & 3;
        if button != 0 && !(event.release && button == 3) {
            return;
        }
        let anchor_scroll_view = self
            .selection_anchor
            .as_ref()
            .and_then(|anchor| anchor.scroll_view.clone());
        let point = self.get_selection_point(core, &event, anchor_scroll_view.as_ref());
        if event.release {
            if !self.selection_press_active {
                return;
            }
            self.selection_press_active = false;
            self.stop_selection_auto_scroll();
            if self.selection_anchor.is_none() {
                return;
            }
            self.update_selection_focus(point.clone());
            let is_click = !self.selection_dragged
                && self.selection_anchor.as_ref().is_some_and(|anchor| {
                    same_optional_scroll_view(&anchor.scroll_view, &point.scroll_view)
                        && anchor.row == point.row
                        && anchor.col == point.col
                });
            let clicked_url = if is_click {
                self.pressed_url.clone()
            } else {
                None
            };
            self.pressed_url = None;
            if let (Some(url), Some(open_url)) = (clicked_url, self.open_url.clone()) {
                self.selection_anchor = None;
                self.selection_focus = None;
                open_url(&url);
                core.request_render_soft();
                return;
            }
            if is_click {
                let click_count = self.last_click.as_ref().map_or(1, |click| click.count);
                let click_event = self.create_mouse_event(
                    core,
                    TuiMouseEventType::Click,
                    event.button,
                    (event.x, event.y),
                    MouseEventExtra {
                        wheel_delta: None,
                        click_count: Some(click_count),
                    },
                );
                let (hit, overlay_result) = core.dispatch_mouse_to_overlay(&click_event);
                let result = overlay_result.or_else(|| {
                    if hit {
                        None
                    } else {
                        self.dispatch_mouse_to_layout(&click_event)
                    }
                });
                if let Some(result) = result {
                    let render = self.apply_mouse_dispatch_result(core, &click_event, &result);
                    self.clear_text_selection();
                    if render {
                        core.request_render_soft();
                    }
                    return;
                }
            }
            if self.copy_on_select {
                self.copy_selection_to_clipboard(core);
            }
            core.request_render_soft();
            return;
        }
        if (event.button & 32) != 0 {
            if !self.selection_press_active || self.selection_anchor.is_none() {
                return;
            }
            self.selection_dragged = true;
            self.last_click = None;
            self.pressed_url = None;
            self.update_selection_focus(point);
            self.update_selection_auto_scroll(core, &event);
            core.request_render_soft();
            return;
        }
        self.stop_selection_auto_scroll();
        self.selection_press_active = true;
        let scroll_view = if !core.has_overlay() {
            self.current_layout.as_ref().and_then(|layout| {
                crate::layout::get_scroll_views_at(layout, event.x, event.y)
                    .into_iter()
                    .next()
            })
        } else {
            None
        };
        let anchor = self.get_selection_point(core, &event, scroll_view.as_ref());
        let word = self.get_word_selection(&anchor);
        let click_count = self.get_click_count(core, &anchor, &word);
        let range = match click_count {
            2 => word,
            3 => Some(self.get_line_selection(&anchor)),
            _ => None,
        };
        self.selection_granularity = match (&range, click_count) {
            (Some(_), 2) => SelectionGranularity::Word,
            (Some(_), _) => SelectionGranularity::Line,
            (None, _) => SelectionGranularity::Character,
        };
        self.selection_initial_range = range.clone();
        self.selection_anchor = Some(
            range
                .as_ref()
                .map_or_else(|| anchor.clone(), |range| range.start.clone()),
        );
        self.selection_focus = Some(
            range
                .as_ref()
                .map_or_else(|| anchor.clone(), |range| range.end.clone()),
        );
        self.selection_dragged = false;
        let (columns, rows) = Self::terminal_size(core);
        self.pressed_url = if range.is_some() {
            None
        } else {
            let row = 0.max((rows - 1).min(event.y));
            let column = 0.max((columns - 1).min(event.x));
            usize::try_from(row)
                .ok()
                .and_then(|row| self.previous_screen.get(row))
                .and_then(|line| get_osc8_link_at_column(line, column as f64))
                .map(str::to_string)
        };
        core.request_render_soft();
    }

    pub(super) fn get_selection_bounds(&self) -> Option<(SelectionPoint, SelectionPoint)> {
        let anchor = self.selection_anchor.as_ref()?;
        let focus = self.selection_focus.as_ref()?;
        if !same_optional_scroll_view(&anchor.scroll_view, &focus.scroll_view) {
            return None;
        }
        if anchor.row == focus.row && anchor.col == focus.col {
            return None;
        }
        let anchor_before_focus =
            anchor.row < focus.row || (anchor.row == focus.row && anchor.col < focus.col);
        Some(if anchor_before_focus {
            (anchor.clone(), focus.clone())
        } else {
            (focus.clone(), anchor.clone())
        })
    }

    fn get_selection_columns(
        line: &str,
        row: i64,
        selection: &(SelectionPoint, SelectionPoint),
        min_column: i64,
        max_column: Option<i64>,
    ) -> (i64, i64) {
        let line_width = cell_width(line);
        let max_column = max_column.unwrap_or(line_width);
        let mut start = 0.max(min_column);
        let mut end = line_width.min(max_column);
        if row == selection.0.row {
            start = get_grapheme_cell_range(line, selection.0.col as f64)
                .map_or(selection.0.col.min(line_width), |range| range.start as i64);
        }
        if row == selection.1.row {
            end = if selection.1.boundary {
                selection.1.col.min(line_width)
            } else {
                get_grapheme_cell_range(line, selection.1.col as f64)
                    .map_or((selection.1.col + 1).min(line_width), |range| {
                        range.end as i64
                    })
            };
        }
        (min_column.max(start), max_column.min(end))
    }

    pub(super) fn get_active_selection_text(&self) -> Option<String> {
        let selection = self.get_selection_bounds()?;
        let source_lines: Vec<String> = match &selection.0.scroll_view {
            Some(scroll_view) => {
                let layout = self.current_layout.as_ref()?;
                let layout_box = get_scroll_view_box(layout, scroll_view)?;
                layout_box.scroll_content_lines.as_ref()?.as_ref().clone()
            }
            None => self.previous_screen.clone(),
        };
        let mut lines: Vec<String> = Vec::new();
        for row in selection.0.row..=selection.1.row {
            let line = usize::try_from(row)
                .ok()
                .and_then(|row| source_lines.get(row))
                .map_or("", String::as_str);
            let (start, end) = Self::get_selection_columns(line, row, &selection, 0, None);
            let sliced = slice_by_column(line, start as f64, (end - start).max(0) as f64, true);
            lines.push(trim_end(&strip_terminal_sequences(&sliced)).to_string());
        }
        let text = lines.join("\n");
        if text.is_empty() { None } else { Some(text) }
    }

    pub(super) fn copy_selection_to_clipboard(&mut self, core: &mut TuiCore) -> bool {
        let Some(text) = self.get_active_selection_text() else {
            return false;
        };
        self.copy_text_to_clipboard(core, &text)
    }

    pub(super) fn copy_text_to_clipboard(&mut self, core: &mut TuiCore, text: &str) -> bool {
        if let Some(copy_selection) = self.copy_selection.clone() {
            let result = copy_selection(text);
            let ok = result == CopySelectionResult::Copied;
            let message = match &result {
                CopySelectionResult::Copied => "Copied!".to_string(),
                CopySelectionResult::Error(message) => message.clone(),
                CopySelectionResult::Failed => "Copy failed".to_string(),
            };
            self.flash(
                &message,
                if ok {
                    None
                } else {
                    Some(COPY_ERROR_FLASH_DURATION_MS)
                },
            );
            return ok;
        }
        core.terminal.borrow_mut().write(&format!(
            "\x1b]52;c;{}\x07",
            base64::engine::general_purpose::STANDARD.encode(text)
        ));
        self.flash("Copied!", None);
        true
    }

    fn apply_selection_highlight(text: &str) -> String {
        let mut result = String::from("\x1b[7m");
        for part in ansi_parts(text) {
            match part {
                AnsiPart::Text(plain) => result.push_str(plain),
                AnsiPart::Code(code) => {
                    result.push_str(code);
                    if code.ends_with('m') {
                        result.push_str("\x1b[7m");
                    }
                }
            }
        }
        result.push_str("\x1b[27m");
        result
    }

    pub(super) fn apply_selection(
        &self,
        screen: Vec<String>,
        layout: Option<&LayoutFrame>,
        columns: i64,
    ) -> Vec<String> {
        let Some(selection) = self.get_selection_bounds() else {
            return screen;
        };
        let mut screen_selection = selection.clone();
        let mut min_row = 0;
        let mut max_row = screen.len() as i64 - 1;
        let mut min_column = 0;
        let mut max_column = columns;
        if let Some(scroll_view) = &selection.0.scroll_view {
            let Some(layout) = layout else {
                return screen;
            };
            let Some(layout_box) = get_scroll_view_box(layout, scroll_view) else {
                return screen;
            };
            let rect = layout_box.rect;
            let clip = layout_box.clip;
            min_row = 0.max(rect.y).max(clip.y);
            max_row = (screen.len() as i64 - 1)
                .min(rect.y + rect.height - 1)
                .min(clip.y + clip.height - 1);
            min_column = 0.max(rect.x).max(clip.x);
            max_column = columns.min(rect.x + rect.width).min(clip.x + clip.width);
            let scroll_top = scroll_view.borrow().scroll_top();
            screen_selection = (
                SelectionPoint {
                    row: rect.y + selection.0.row - scroll_top,
                    col: rect.x + selection.0.col,
                    ..selection.0.clone()
                },
                SelectionPoint {
                    row: rect.y + selection.1.row - scroll_top,
                    col: rect.x + selection.1.col,
                    ..selection.1.clone()
                },
            );
        }
        screen
            .into_iter()
            .enumerate()
            .map(|(row, line)| {
                let row = row as i64;
                if row < min_row
                    || row > max_row
                    || row < screen_selection.0.row
                    || row > screen_selection.1.row
                    || is_image_line(&line)
                {
                    return line;
                }
                let line_width = cell_width(&line);
                let (start, end) = Self::get_selection_columns(
                    &line,
                    row,
                    &screen_selection,
                    min_column,
                    Some(max_column),
                );
                if end <= start {
                    return line;
                }
                let before = slice_by_column(&line, 0.0, start as f64, true);
                let selected = slice_by_column(&line, start as f64, (end - start) as f64, true);
                let after =
                    slice_by_column(&line, end as f64, (line_width - end).max(0) as f64, true);
                format!(
                    "{before}{}{after}",
                    Self::apply_selection_highlight(&selected)
                )
            })
            .collect()
    }
}
