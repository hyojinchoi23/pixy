use super::Editor;
use super::completion::selected_to_item;
use super::text::{SegmentMode, head16, len16, slice16, tail16, width_of, word_wrap_line};
use crate::tui::{
    CURSOR_MARKER, Component, MouseResponse, TuiMouseButton, TuiMouseEvent, TuiMouseEventResult,
    TuiMouseEventType, render_fake_cursor,
};
use crate::utils::slice_by_column;

struct LayoutLine {
    text: String,
    has_cursor: bool,
    cursor_pos: Option<usize>,
}

fn create_scroll_border(direction: &str, hidden_line_count: usize, width: usize) -> String {
    let label = format!(" {direction} {hidden_line_count} more ");
    let label_width = width_of(&label);
    if label_width + 2 <= width {
        let left = (width - label_width) / 2;
        return format!(
            "{}{label}{}",
            "─".repeat(left),
            "─".repeat(width - left - label_width)
        );
    }

    let indicator = format!("─── {direction} {hidden_line_count} more ");
    let indicator_width = width_of(&indicator);
    if width >= indicator_width {
        return format!("{indicator}{}", "─".repeat(width - indicator_width));
    }

    let ellipsis = &"..."[..width.min(3)];
    let available = width - width_of(ellipsis);
    format!(
        "{}{ellipsis}",
        slice_by_column(&indicator, 0.0, available as f64, true)
    )
}

impl Editor {
    fn render_top_border(&self, width: i64, hidden_line_count: usize) -> String {
        let width = width.max(0) as usize;
        let border = if hidden_line_count > 0 {
            create_scroll_border("↑", hidden_line_count, width)
        } else {
            "─".repeat(width)
        };
        (self.border_color)(&border)
    }

    fn render_bottom_border(&self, width: i64, hidden_line_count: usize) -> String {
        let width = width.max(0) as usize;
        let border = if hidden_line_count > 0 {
            create_scroll_border("↓", hidden_line_count, width)
        } else {
            "─".repeat(width)
        };
        (self.border_color)(&border)
    }

    pub(super) fn render_lines(&mut self, width: i64) -> Vec<String> {
        let max_padding = ((width - 1) / 2).max(0);
        let padding_x = (self.padding_x as i64).min(max_padding);
        let content_width = (width - padding_x * 2).max(1);
        let layout_width = (content_width - i64::from(padding_x == 0)).max(1);

        self.last_width = layout_width as usize;

        let layout_lines = self.layout_text(layout_width as usize);

        let terminal_rows = self.ctx.terminal.borrow().rows();
        let max_visible_lines = ((terminal_rows * 0.3).floor() as usize).max(5);

        let cursor_line_index = layout_lines
            .iter()
            .position(|line| line.has_cursor)
            .unwrap_or(0);

        if cursor_line_index < self.scroll_offset {
            self.scroll_offset = cursor_line_index;
        } else if cursor_line_index >= self.scroll_offset + max_visible_lines {
            self.scroll_offset = cursor_line_index + 1 - max_visible_lines;
        }

        let max_scroll_offset = layout_lines.len().saturating_sub(max_visible_lines);
        self.scroll_offset = self.scroll_offset.min(max_scroll_offset);

        let visible_end = (self.scroll_offset + max_visible_lines).min(layout_lines.len());
        let visible_lines = &layout_lines[self.scroll_offset..visible_end];
        self.rendered_visible_line_count = visible_lines.len();

        let mut result = Vec::new();
        let left_padding = " ".repeat(padding_x as usize);
        let right_padding = left_padding.clone();

        result.push(self.render_top_border(width, self.scroll_offset));

        let emit_cursor_marker = self.focused;

        for layout_line in visible_lines {
            let mut display_text = layout_line.text.clone();
            let mut line_visible_width = width_of(&layout_line.text);
            let mut cursor_in_padding = false;

            if layout_line.has_cursor
                && let Some(cursor_pos) = layout_line.cursor_pos
            {
                let before = head16(&display_text, cursor_pos).to_string();
                let after = tail16(&display_text, cursor_pos).to_string();
                let marker = if emit_cursor_marker {
                    CURSOR_MARKER
                } else {
                    ""
                };

                if !after.is_empty() {
                    let graphemes = self.segment(&after, SegmentMode::Grapheme);
                    let first = graphemes
                        .first()
                        .map(|segment| segment.segment.as_str())
                        .unwrap_or("");
                    let rest_after = tail16(&after, len16(first));
                    let cursor = render_fake_cursor(first);
                    display_text = format!("{before}{marker}{cursor}{rest_after}");
                } else {
                    let cursor = render_fake_cursor(" ");
                    display_text = format!("{before}{marker}{cursor}");
                    line_visible_width += 1;
                    if line_visible_width as i64 > content_width && padding_x > 0 {
                        cursor_in_padding = true;
                    }
                }
            }

            let padding = " ".repeat((content_width - line_visible_width as i64).max(0) as usize);
            let line_right_padding = if cursor_in_padding {
                &right_padding[1..]
            } else {
                right_padding.as_str()
            };

            result.push(format!(
                "{left_padding}{display_text}{padding}{line_right_padding}"
            ));
        }

        let lines_below = layout_lines.len() - visible_end;
        result.push(self.render_bottom_border(width, lines_below));

        self.rendered_autocomplete_height = 0;
        if self.autocomplete_state.is_some()
            && let Some(list) = self.autocomplete_list.as_mut()
        {
            let menu_lines = list.render(content_width);
            self.rendered_autocomplete_height = menu_lines.len();
            for line in menu_lines.iter() {
                let line_width = width_of(line) as i64;
                let line_padding = " ".repeat((content_width - line_width).max(0) as usize);
                result.push(format!("{left_padding}{line}{line_padding}{right_padding}"));
            }
        }

        result
    }

    fn layout_text(&self, content_width: usize) -> Vec<LayoutLine> {
        if self.is_editor_empty() || self.state.lines.is_empty() {
            return vec![LayoutLine {
                text: String::new(),
                has_cursor: true,
                cursor_pos: Some(0),
            }];
        }

        let mut layout_lines = Vec::new();

        for (index, line) in self.state.lines.iter().enumerate() {
            let is_current_line = index == self.state.cursor_line;

            if width_of(line) <= content_width {
                layout_lines.push(LayoutLine {
                    text: line.clone(),
                    has_cursor: is_current_line,
                    cursor_pos: is_current_line.then_some(self.state.cursor_col),
                });
                continue;
            }

            let segments = self.segment(line, SegmentMode::Grapheme);
            let chunks = word_wrap_line(line, content_width as i64, Some(&segments));

            for (chunk_index, chunk) in chunks.iter().enumerate() {
                let cursor_pos = self.state.cursor_col;
                let is_last_chunk = chunk_index == chunks.len() - 1;

                let mut has_cursor_in_chunk = false;
                let mut adjusted_cursor_pos = 0;

                if is_current_line {
                    if is_last_chunk {
                        has_cursor_in_chunk = cursor_pos >= chunk.start_index;
                        adjusted_cursor_pos = cursor_pos.saturating_sub(chunk.start_index);
                    } else {
                        has_cursor_in_chunk =
                            cursor_pos >= chunk.start_index && cursor_pos < chunk.end_index;
                        if has_cursor_in_chunk {
                            adjusted_cursor_pos =
                                (cursor_pos - chunk.start_index).min(len16(&chunk.text));
                        }
                    }
                }

                layout_lines.push(LayoutLine {
                    text: chunk.text.clone(),
                    has_cursor: has_cursor_in_chunk,
                    cursor_pos: has_cursor_in_chunk.then_some(adjusted_cursor_pos),
                });
            }
        }

        layout_lines
    }

    pub(super) fn mouse(&mut self, event: &TuiMouseEvent) -> Option<TuiMouseEventResult> {
        let autocomplete_start_row = self.rendered_visible_line_count as i64 + 2;
        if self.autocomplete_state.is_some()
            && self.autocomplete_list.is_some()
            && event.y >= autocomplete_start_row
            && event.y < autocomplete_start_row + self.rendered_autocomplete_height as i64
        {
            let max_padding = ((event.width - 1) / 2).max(0);
            let padding_x = (self.padding_x as i64).min(max_padding);
            let content_width = (event.width - padding_x * 2).max(1);
            let forwarded = TuiMouseEvent {
                x: event.x - padding_x,
                y: event.y - autocomplete_start_row,
                width: content_width,
                height: self.rendered_autocomplete_height as i64,
                ..event.clone()
            };
            let response = self.autocomplete_list.as_mut()?.handle_mouse(&forwarded);
            let selected = self.autocomplete_selection.borrow_mut().take();
            if let Some(item) = selected {
                self.apply_completion_item(&selected_to_item(&item));
                self.emit_change();
            }
            return match response {
                Some(MouseResponse::Result(result)) => Some(TuiMouseEventResult {
                    focus: true,
                    ..result
                }),
                _ => None,
            };
        }

        if event.kind != TuiMouseEventType::Click || event.button != TuiMouseButton::Left {
            return None;
        }
        let handled = Some(TuiMouseEventResult {
            handled: true,
            focus: true,
            ..TuiMouseEventResult::default()
        });
        if event.y <= 0 || event.y > self.rendered_visible_line_count as i64 {
            return handled;
        }

        let visual_lines = self.build_visual_line_map(self.last_width);
        let visual_line_index = self.scroll_offset + event.y as usize - 1;
        let Some(visual_line) = visual_lines.get(visual_line_index).copied() else {
            return handled;
        };
        let logical_line = self.line_at(visual_line.logical_line).to_string();
        let chunk_end = visual_line.start_col + visual_line.length;
        let chunk = slice16(&logical_line, visual_line.start_col, chunk_end).to_string();
        let max_padding = ((event.width - 1) / 2).max(0);
        let padding_x = (self.padding_x as i64).min(max_padding);
        let target_column = (event.x - padding_x).max(0) as usize;
        let chunk_len = len16(&chunk);
        let mut visible_column = 0usize;
        let mut target_index = chunk_len;
        let mut last_grapheme_index = 0usize;
        for grapheme in self.segment(&chunk, SegmentMode::Grapheme) {
            let next_column = visible_column + width_of(&grapheme.segment);
            last_grapheme_index = grapheme.index;
            if target_column < next_column {
                target_index = grapheme.index;
                break;
            }
            visible_column = next_column;
        }
        let is_last_segment = visual_line_index == visual_lines.len() - 1
            || visual_lines[visual_line_index + 1].logical_line != visual_line.logical_line;
        if !is_last_segment && target_index == chunk_len && chunk_len > 0 {
            target_index = last_grapheme_index;
        }

        self.state.cursor_line = visual_line.logical_line;
        self.set_cursor_col(visual_line.start_col + target_index);
        self.last_action = None;
        self.exit_history_browsing();
        if self.autocomplete_state.is_some() {
            self.update_autocomplete();
        }
        handled
    }
}
