use super::text::{SegmentMode, head16, len16, tail16, width_of, word_wrap_line};
use super::{Editor, VisualLine};

impl Editor {
    pub(super) fn build_visual_line_map(&self, width: usize) -> Vec<VisualLine> {
        let mut visual_lines = Vec::new();
        for (index, line) in self.state.lines.iter().enumerate() {
            if line.is_empty() {
                visual_lines.push(VisualLine {
                    logical_line: index,
                    start_col: 0,
                    length: 0,
                });
            } else if width_of(line) <= width {
                visual_lines.push(VisualLine {
                    logical_line: index,
                    start_col: 0,
                    length: len16(line),
                });
            } else {
                let segments = self.segment(line, SegmentMode::Grapheme);
                for chunk in word_wrap_line(line, width as i64, Some(&segments)) {
                    visual_lines.push(VisualLine {
                        logical_line: index,
                        start_col: chunk.start_index,
                        length: chunk.end_index - chunk.start_index,
                    });
                }
            }
        }
        visual_lines
    }

    fn find_visual_line_at(visual_lines: &[VisualLine], line: usize, col: usize) -> usize {
        for (index, visual_line) in visual_lines.iter().enumerate() {
            if visual_line.logical_line != line {
                continue;
            }
            if col < visual_line.start_col {
                continue;
            }
            let offset = col - visual_line.start_col;
            let is_last_segment = index == visual_lines.len() - 1
                || visual_lines[index + 1].logical_line != visual_line.logical_line;
            if offset < visual_line.length || (is_last_segment && offset == visual_line.length) {
                return index;
            }
        }
        visual_lines.len().saturating_sub(1)
    }

    fn find_current_visual_line(&self, visual_lines: &[VisualLine]) -> usize {
        Self::find_visual_line_at(visual_lines, self.state.cursor_line, self.state.cursor_col)
    }

    pub(super) fn is_on_first_visual_line(&self) -> bool {
        let visual_lines = self.build_visual_line_map(self.last_width);
        self.find_current_visual_line(&visual_lines) == 0
    }

    pub(super) fn is_on_last_visual_line(&self) -> bool {
        let visual_lines = self.build_visual_line_map(self.last_width);
        self.find_current_visual_line(&visual_lines) == visual_lines.len() - 1
    }

    fn move_to_visual_line(
        &mut self,
        visual_lines: &[VisualLine],
        current_visual_line: usize,
        target_visual_line: usize,
    ) {
        let (Some(current), Some(target)) = (
            visual_lines.get(current_visual_line).copied(),
            visual_lines.get(target_visual_line).copied(),
        ) else {
            return;
        };

        let current_visual_col = match self.snapped_from_cursor_col {
            Some(snapped) => {
                let index = Self::find_visual_line_at(visual_lines, current.logical_line, snapped);
                snapped.saturating_sub(visual_lines[index].start_col)
            }
            None => self.state.cursor_col.saturating_sub(current.start_col),
        };

        let is_last_source = current_visual_line == visual_lines.len() - 1
            || visual_lines[current_visual_line + 1].logical_line != current.logical_line;
        let source_max = if is_last_source {
            current.length
        } else {
            current.length.saturating_sub(1)
        };

        let is_last_target = target_visual_line == visual_lines.len() - 1
            || visual_lines[target_visual_line + 1].logical_line != target.logical_line;
        let target_max = if is_last_target {
            target.length
        } else {
            target.length.saturating_sub(1)
        };

        let move_to_col =
            self.compute_vertical_move_column(current_visual_col, source_max, target_max);

        self.state.cursor_line = target.logical_line;
        let target_col = target.start_col + move_to_col;
        let logical_line = self.line_at(target.logical_line).to_string();
        self.state.cursor_col = target_col.min(len16(&logical_line));

        let segments = self.segment(&logical_line, SegmentMode::Grapheme);
        for segment in &segments {
            if segment.index > self.state.cursor_col {
                break;
            }
            let segment_len = len16(&segment.segment);
            if segment_len <= 1 {
                continue;
            }
            if self.state.cursor_col < segment.index + segment_len {
                let is_continuation = segment.index < target.start_col;
                let is_moving_down = target_visual_line > current_visual_line;

                if is_continuation && is_moving_down {
                    let segment_end = segment.index + segment_len;
                    let mut next = target_visual_line + 1;
                    while next < visual_lines.len()
                        && visual_lines[next].logical_line == target.logical_line
                        && visual_lines[next].start_col < segment_end
                    {
                        next += 1;
                    }
                    if next < visual_lines.len() {
                        self.move_to_visual_line(visual_lines, current_visual_line, next);
                        return;
                    }
                }

                self.snapped_from_cursor_col = Some(self.state.cursor_col);
                self.state.cursor_col = segment.index;
                return;
            }
        }

        self.snapped_from_cursor_col = None;
    }

    fn compute_vertical_move_column(
        &mut self,
        current_visual_col: usize,
        source_max_visual_col: usize,
        target_max_visual_col: usize,
    ) -> usize {
        let cursor_in_middle = current_visual_col < source_max_visual_col;
        let target_too_short = target_max_visual_col < current_visual_col;

        let preferred = match self.preferred_visual_col {
            Some(preferred) if !cursor_in_middle => preferred,
            _ => {
                if target_too_short {
                    self.preferred_visual_col = Some(current_visual_col);
                    return target_max_visual_col;
                }
                self.preferred_visual_col = None;
                return current_visual_col;
            }
        };

        if target_too_short || target_max_visual_col < preferred {
            return target_max_visual_col;
        }

        self.preferred_visual_col = None;
        preferred
    }

    pub(super) fn move_cursor(&mut self, delta_line: i64, delta_col: i64) {
        self.last_action = None;
        let visual_lines = self.build_visual_line_map(self.last_width);
        let current_visual_line = self.find_current_visual_line(&visual_lines);

        if delta_line != 0 {
            let target = current_visual_line as i64 + delta_line;
            if target >= 0 && (target as usize) < visual_lines.len() {
                self.move_to_visual_line(&visual_lines, current_visual_line, target as usize);
            }
        }

        if delta_col != 0 {
            let current = self.current_line().to_string();

            if delta_col > 0 {
                if self.state.cursor_col < len16(&current) {
                    let after_cursor = tail16(&current, self.state.cursor_col);
                    let graphemes = self.segment(after_cursor, SegmentMode::Grapheme);
                    let step = graphemes
                        .first()
                        .map_or(1, |segment| len16(&segment.segment));
                    self.set_cursor_col(self.state.cursor_col + step);
                } else if self.state.cursor_line + 1 < self.state.lines.len() {
                    self.state.cursor_line += 1;
                    self.set_cursor_col(0);
                } else if let Some(visual_line) = visual_lines.get(current_visual_line) {
                    self.preferred_visual_col =
                        Some(self.state.cursor_col.saturating_sub(visual_line.start_col));
                }
            } else if self.state.cursor_col > 0 {
                let before_cursor = head16(&current, self.state.cursor_col);
                let graphemes = self.segment(before_cursor, SegmentMode::Grapheme);
                let step = graphemes
                    .last()
                    .map_or(1, |segment| len16(&segment.segment));
                self.set_cursor_col(self.state.cursor_col.saturating_sub(step));
            } else if self.state.cursor_line > 0 {
                self.state.cursor_line -= 1;
                let length = len16(self.current_line());
                self.set_cursor_col(length);
            }
        }

        if self.autocomplete_state.is_some() {
            self.update_autocomplete();
        }
    }

    pub(super) fn page_scroll(&mut self, direction: i64) {
        self.last_action = None;
        let rows = self.ctx.terminal.borrow().rows();
        let page_size = ((rows * 0.3).floor() as i64).max(5);

        let visual_lines = self.build_visual_line_map(self.last_width);
        let current_visual_line = self.find_current_visual_line(&visual_lines);
        let target = (current_visual_line as i64 + direction * page_size)
            .clamp(0, visual_lines.len() as i64 - 1) as usize;

        self.move_to_visual_line(&visual_lines, current_visual_line, target);
    }
}
