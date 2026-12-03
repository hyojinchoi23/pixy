use super::text::{
    SegmentMode, head16, index_of, is_paste_marker, last_index_of, len16, renumber_markers,
    single_marker, slice16, tail16,
};
use super::{Editor, EditorSnapshot, EditorState, JumpMode, LastAction};
use crate::kill_ring::KillRingPushOptions;
use crate::utils::{is_cjk_break, is_whitespace_char};
use crate::word_navigation::{WordNavigationOptions, find_word_backward, find_word_forward};

fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
}

fn is_typed_word_char(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

impl Editor {
    pub fn set_text(&mut self, text: &str) {
        self.cancel_autocomplete();
        self.last_action = None;
        self.exit_history_browsing();
        let normalized = normalize_text(text);
        if self.get_text() != normalized {
            self.push_undo_snapshot();
        }
        self.pastes.clear();
        self.paste_counter = 0;
        self.set_text_internal(&normalized, false);
    }

    pub fn insert_text_at_cursor(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.cancel_autocomplete();
        self.push_undo_snapshot();
        self.last_action = None;
        self.exit_history_browsing();
        self.insert_text_at_cursor_internal(text);
    }

    pub(super) fn is_editor_empty(&self) -> bool {
        self.state.lines.len() == 1 && self.state.lines[0].is_empty()
    }

    pub(super) fn exit_history_browsing(&mut self) {
        self.history_index = -1;
        self.history_draft = None;
    }

    pub(super) fn navigate_history(&mut self, direction: i64) {
        self.last_action = None;
        if self.history.is_empty() {
            return;
        }
        let new_index = self.history_index - direction;
        if new_index < -1 || new_index >= self.history.len() as i64 {
            return;
        }

        if self.history_index == -1 && new_index >= 0 {
            self.push_undo_snapshot();
            self.history_draft = Some(self.state.clone());
        }

        self.history_index = new_index;

        if self.history_index == -1 {
            match self.history_draft.take() {
                Some(draft) => {
                    self.state = draft;
                    self.preferred_visual_col = None;
                    self.snapped_from_cursor_col = None;
                    self.scroll_offset = 0;
                    self.emit_change();
                }
                None => self.set_text_internal("", false),
            }
        } else {
            let entry = self.history[self.history_index as usize].clone();
            self.set_text_internal(&entry, direction == -1);
        }
    }

    pub(super) fn set_text_internal(&mut self, text: &str, cursor_at_start: bool) {
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        self.state.lines = lines;
        self.state.cursor_line = if cursor_at_start {
            0
        } else {
            self.state.lines.len() - 1
        };
        let col = if cursor_at_start {
            0
        } else {
            len16(self.current_line())
        };
        self.set_cursor_col(col);
        self.scroll_offset = 0;
        self.emit_change();
    }

    fn insert_text_at_cursor_internal(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = normalize_text(text);
        let inserted: Vec<&str> = normalized.split('\n').collect();
        let current = self.current_line().to_string();
        let before = head16(&current, self.state.cursor_col);
        let after = tail16(&current, self.state.cursor_col);

        if inserted.len() == 1 {
            self.state.lines[self.state.cursor_line] = format!("{before}{normalized}{after}");
            self.set_cursor_col(self.state.cursor_col + len16(&normalized));
        } else {
            let mut lines: Vec<String> = self.state.lines[..self.state.cursor_line].to_vec();
            lines.push(format!("{before}{}", inserted[0]));
            for middle in &inserted[1..inserted.len() - 1] {
                lines.push((*middle).to_string());
            }
            let last = inserted[inserted.len() - 1];
            lines.push(format!("{last}{after}"));
            lines.extend_from_slice(&self.state.lines[self.state.cursor_line + 1..]);
            self.state.lines = lines;
            self.state.cursor_line += inserted.len() - 1;
            self.set_cursor_col(len16(last));
        }
        self.emit_change();
    }

    pub(super) fn insert_character(&mut self, character: &str) {
        self.exit_history_browsing();

        if is_whitespace_char(character) || self.last_action != Some(LastAction::TypeWord) {
            self.push_undo_snapshot();
        }
        self.last_action = Some(LastAction::TypeWord);

        let line = self.current_line().to_string();
        let before = head16(&line, self.state.cursor_col);
        let after = tail16(&line, self.state.cursor_col);
        self.state.lines[self.state.cursor_line] = format!("{before}{character}{after}");
        self.set_cursor_col(self.state.cursor_col + len16(character));
        self.emit_change();

        if self.autocomplete_state.is_none() {
            if character == "/" && self.is_at_start_of_message() {
                self.try_trigger_autocomplete(false);
            } else if self
                .autocomplete_trigger_characters
                .iter()
                .any(|trigger| trigger == character)
            {
                let before_cursor = self.text_before_cursor();
                if self.matches_trigger_pattern(&before_cursor) {
                    self.try_trigger_autocomplete(false);
                }
            } else if is_typed_word_char(character) || is_cjk_break(character) {
                let before_cursor = self.text_before_cursor();
                if self.is_in_slash_command_context(&before_cursor)
                    || self.matches_trigger_pattern(&before_cursor)
                {
                    self.try_trigger_autocomplete(false);
                }
            }
        } else {
            self.update_autocomplete();
        }
    }

    pub(super) fn text_before_cursor(&self) -> String {
        head16(self.current_line(), self.state.cursor_col).to_string()
    }

    fn retrigger_autocomplete_if_completable(&mut self) {
        let before_cursor = self.text_before_cursor();
        if self.is_in_slash_command_context(&before_cursor)
            || self.matches_trigger_pattern(&before_cursor)
        {
            self.try_trigger_autocomplete(false);
        }
    }

    pub(super) fn handle_paste(&mut self, pasted_text: &str) {
        self.cancel_autocomplete();
        self.exit_history_browsing();
        self.last_action = None;

        self.push_undo_snapshot();

        let decoded = decode_csi_u_controls(pasted_text);
        let clean = normalize_text(&decoded);
        let mut filtered: String = clean
            .chars()
            .filter(|c| *c == '\n' || (*c as u32) >= 32)
            .collect();

        if filtered.starts_with(['/', '~', '.']) {
            let before = if self.state.cursor_col > 0 {
                slice16(
                    self.current_line(),
                    self.state.cursor_col - 1,
                    self.state.cursor_col,
                )
            } else {
                ""
            };
            if before.len() == 1
                && before
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                filtered = format!(" {filtered}");
            }
        }

        let pasted_lines = filtered.split('\n').count();
        let total_chars = len16(&filtered);
        if pasted_lines > 10 || total_chars > 1000 {
            self.paste_counter += 1;
            let paste_id = self.paste_counter.max(0) as u64;
            self.set_paste(paste_id, filtered);
            let marker = if pasted_lines > 10 {
                format!("[paste #{paste_id} +{pasted_lines} lines]")
            } else {
                format!("[paste #{paste_id} {total_chars} chars]")
            };
            self.insert_text_at_cursor_internal(&marker);
            return;
        }

        self.insert_text_at_cursor_internal(&filtered);
    }

    pub(super) fn add_new_line(&mut self) {
        self.cancel_autocomplete();
        self.exit_history_browsing();
        self.last_action = None;

        self.push_undo_snapshot();

        let current = self.current_line().to_string();
        let before = head16(&current, self.state.cursor_col).to_string();
        let after = tail16(&current, self.state.cursor_col).to_string();

        self.state.lines[self.state.cursor_line] = before;
        self.state.lines.insert(self.state.cursor_line + 1, after);

        self.state.cursor_line += 1;
        self.set_cursor_col(0);

        self.emit_change();
    }

    pub(super) fn submit_value(&mut self) {
        self.cancel_autocomplete();
        let result = super::text::js_trim(&super::text::expand_markers(
            &self.state.lines.join("\n"),
            &self.pastes,
        ))
        .to_string();

        self.state = EditorState::empty();
        self.pastes.clear();
        self.paste_counter = 0;
        self.exit_history_browsing();
        self.scroll_offset = 0;
        self.undo_stack.clear();
        self.last_action = None;

        if let Some(callback) = self.on_change.as_mut() {
            callback("");
        }
        if let Some(callback) = self.on_submit.as_mut() {
            callback(&result);
        }
    }

    pub(super) fn handle_backspace(&mut self) {
        self.exit_history_browsing();
        self.last_action = None;

        if self.state.cursor_col > 0 {
            self.push_undo_snapshot();

            let line = self.current_line().to_string();
            let before_cursor = head16(&line, self.state.cursor_col);
            let graphemes = self.segment(before_cursor, SegmentMode::Grapheme);
            let last_grapheme = graphemes.last().map(|segment| segment.segment.clone());
            let grapheme_length = last_grapheme.as_deref().map_or(1, len16);

            if let Some(marker) = last_grapheme.as_deref().and_then(single_marker) {
                let target_id = marker.id_text.parse::<f64>().unwrap_or(f64::INFINITY);
                if target_id.is_finite() {
                    let target_id = target_id as u64;
                    self.delete_paste(target_id);
                    self.paste_counter -= 1;

                    let mut higher: Vec<u64> = self
                        .pastes
                        .iter()
                        .map(|(id, _)| *id)
                        .filter(|id| *id > target_id)
                        .collect();
                    higher.sort_unstable();
                    for id in higher {
                        if let Some(content) = self.paste_content(id) {
                            self.set_paste(id - 1, content);
                        }
                        self.delete_paste(id);
                    }

                    for line in &mut self.state.lines {
                        *line = renumber_markers(line, target_id);
                    }
                }
            }

            let line = self.current_line().to_string();
            let before = head16(&line, self.state.cursor_col - grapheme_length);
            let after = tail16(&line, self.state.cursor_col);
            self.state.lines[self.state.cursor_line] = format!("{before}{after}");
            self.set_cursor_col(self.state.cursor_col - grapheme_length);
        } else if self.state.cursor_line > 0 {
            self.push_undo_snapshot();

            let current = self.current_line().to_string();
            let previous = self.line_at(self.state.cursor_line - 1).to_string();
            self.state.lines[self.state.cursor_line - 1] = format!("{previous}{current}");
            self.state.lines.remove(self.state.cursor_line);

            self.state.cursor_line -= 1;
            self.set_cursor_col(len16(&previous));
        }

        self.emit_change();

        if self.autocomplete_state.is_some() {
            self.update_autocomplete();
        } else {
            self.retrigger_autocomplete_if_completable();
        }
    }

    pub(super) fn move_to_line_start(&mut self) {
        self.last_action = None;
        self.set_cursor_col(0);
    }

    pub(super) fn move_to_line_end(&mut self) {
        self.last_action = None;
        let length = len16(self.current_line());
        self.set_cursor_col(length);
    }

    fn kill(&mut self, text: &str, prepend: bool, accumulate: bool) {
        self.kill_ring.push(
            text,
            KillRingPushOptions {
                prepend,
                accumulate,
            },
        );
        self.last_action = Some(LastAction::Kill);
    }

    pub(super) fn delete_to_start_of_line(&mut self) {
        self.exit_history_browsing();

        let current = self.current_line().to_string();

        if self.state.cursor_col > 0 {
            self.push_undo_snapshot();

            let deleted = head16(&current, self.state.cursor_col);
            let accumulate = self.last_action == Some(LastAction::Kill);
            self.kill(deleted, true, accumulate);

            self.state.lines[self.state.cursor_line] =
                tail16(&current, self.state.cursor_col).to_string();
            self.set_cursor_col(0);
        } else if self.state.cursor_line > 0 {
            self.push_undo_snapshot();

            let accumulate = self.last_action == Some(LastAction::Kill);
            self.kill("\n", true, accumulate);

            let previous = self.line_at(self.state.cursor_line - 1).to_string();
            self.state.lines[self.state.cursor_line - 1] = format!("{previous}{current}");
            self.state.lines.remove(self.state.cursor_line);
            self.state.cursor_line -= 1;
            self.set_cursor_col(len16(&previous));
        }

        self.emit_change();
    }

    pub(super) fn delete_to_end_of_line(&mut self) {
        self.exit_history_browsing();

        let current = self.current_line().to_string();

        if self.state.cursor_col < len16(&current) {
            self.push_undo_snapshot();

            let deleted = tail16(&current, self.state.cursor_col);
            let accumulate = self.last_action == Some(LastAction::Kill);
            self.kill(deleted, false, accumulate);

            self.state.lines[self.state.cursor_line] =
                head16(&current, self.state.cursor_col).to_string();
        } else if self.state.cursor_line + 1 < self.state.lines.len() {
            self.push_undo_snapshot();

            let accumulate = self.last_action == Some(LastAction::Kill);
            self.kill("\n", false, accumulate);

            let next = self.line_at(self.state.cursor_line + 1).to_string();
            self.state.lines[self.state.cursor_line] = format!("{current}{next}");
            self.state.lines.remove(self.state.cursor_line + 1);
        }

        self.emit_change();
    }

    pub(super) fn delete_word_backwards(&mut self) {
        self.exit_history_browsing();

        let current = self.current_line().to_string();

        if self.state.cursor_col == 0 {
            if self.state.cursor_line > 0 {
                self.push_undo_snapshot();

                let accumulate = self.last_action == Some(LastAction::Kill);
                self.kill("\n", true, accumulate);

                let previous = self.line_at(self.state.cursor_line - 1).to_string();
                self.state.lines[self.state.cursor_line - 1] = format!("{previous}{current}");
                self.state.lines.remove(self.state.cursor_line);
                self.state.cursor_line -= 1;
                self.set_cursor_col(len16(&previous));
            }
        } else {
            self.push_undo_snapshot();

            let was_kill = self.last_action == Some(LastAction::Kill);

            let old_cursor_col = self.state.cursor_col;
            self.move_word_backwards();
            let delete_from = self.state.cursor_col;
            self.set_cursor_col(old_cursor_col);

            let deleted = slice16(&current, delete_from, self.state.cursor_col);
            self.kill(deleted, true, was_kill);

            self.state.lines[self.state.cursor_line] = format!(
                "{}{}",
                head16(&current, delete_from),
                tail16(&current, self.state.cursor_col)
            );
            self.set_cursor_col(delete_from);
        }

        self.emit_change();
    }

    pub(super) fn delete_word_forward(&mut self) {
        self.exit_history_browsing();

        let current = self.current_line().to_string();

        if self.state.cursor_col >= len16(&current) {
            if self.state.cursor_line + 1 < self.state.lines.len() {
                self.push_undo_snapshot();

                let accumulate = self.last_action == Some(LastAction::Kill);
                self.kill("\n", false, accumulate);

                let next = self.line_at(self.state.cursor_line + 1).to_string();
                self.state.lines[self.state.cursor_line] = format!("{current}{next}");
                self.state.lines.remove(self.state.cursor_line + 1);
            }
        } else {
            self.push_undo_snapshot();

            let was_kill = self.last_action == Some(LastAction::Kill);

            let old_cursor_col = self.state.cursor_col;
            self.move_word_forwards();
            let delete_to = self.state.cursor_col;
            self.set_cursor_col(old_cursor_col);

            let deleted = slice16(&current, self.state.cursor_col, delete_to);
            self.kill(deleted, false, was_kill);

            self.state.lines[self.state.cursor_line] = format!(
                "{}{}",
                head16(&current, self.state.cursor_col),
                tail16(&current, delete_to)
            );
        }

        self.emit_change();
    }

    pub(super) fn handle_forward_delete(&mut self) {
        self.exit_history_browsing();
        self.last_action = None;

        let current = self.current_line().to_string();

        if self.state.cursor_col < len16(&current) {
            self.push_undo_snapshot();

            let after_cursor = tail16(&current, self.state.cursor_col);
            let graphemes = self.segment(after_cursor, SegmentMode::Grapheme);
            let grapheme_length = graphemes
                .first()
                .map_or(1, |segment| len16(&segment.segment));

            let before = head16(&current, self.state.cursor_col);
            let after = tail16(&current, self.state.cursor_col + grapheme_length);
            self.state.lines[self.state.cursor_line] = format!("{before}{after}");
        } else if self.state.cursor_line + 1 < self.state.lines.len() {
            self.push_undo_snapshot();

            let next = self.line_at(self.state.cursor_line + 1).to_string();
            self.state.lines[self.state.cursor_line] = format!("{current}{next}");
            self.state.lines.remove(self.state.cursor_line + 1);
        }

        self.emit_change();

        if self.autocomplete_state.is_some() {
            self.update_autocomplete();
        } else {
            self.retrigger_autocomplete_if_completable();
        }
    }

    pub(super) fn move_word_backwards(&mut self) {
        self.last_action = None;
        let current = self.current_line().to_string();

        if self.state.cursor_col == 0 {
            if self.state.cursor_line > 0 {
                self.state.cursor_line -= 1;
                let length = len16(self.current_line());
                self.set_cursor_col(length);
            }
            return;
        }

        let ids = self.valid_paste_ids();
        let segment = |text: &str| super::text::segment_with_markers(text, SegmentMode::Word, &ids);
        let atomic = |text: &str| is_paste_marker(text);
        let options = WordNavigationOptions {
            segment: Some(&segment),
            is_atomic_segment: Some(&atomic),
        };
        let target = find_word_backward(&current, self.state.cursor_col, &options);
        self.set_cursor_col(target);
    }

    pub(super) fn move_word_forwards(&mut self) {
        self.last_action = None;
        let current = self.current_line().to_string();

        if self.state.cursor_col >= len16(&current) {
            if self.state.cursor_line + 1 < self.state.lines.len() {
                self.state.cursor_line += 1;
                self.set_cursor_col(0);
            }
            return;
        }

        let ids = self.valid_paste_ids();
        let segment = |text: &str| super::text::segment_with_markers(text, SegmentMode::Word, &ids);
        let atomic = |text: &str| is_paste_marker(text);
        let options = WordNavigationOptions {
            segment: Some(&segment),
            is_atomic_segment: Some(&atomic),
        };
        let target = find_word_forward(&current, self.state.cursor_col, &options);
        self.set_cursor_col(target);
    }

    pub(super) fn yank(&mut self) {
        if self.kill_ring.is_empty() {
            return;
        }

        self.push_undo_snapshot();

        if let Some(text) = self.kill_ring.peek().map(str::to_string) {
            self.insert_yanked_text(&text);
        }

        self.last_action = Some(LastAction::Yank);
    }

    pub(super) fn yank_pop(&mut self) {
        if self.last_action != Some(LastAction::Yank) || self.kill_ring.len() <= 1 {
            return;
        }

        self.push_undo_snapshot();

        self.delete_yanked_text();
        self.kill_ring.rotate();

        if let Some(text) = self.kill_ring.peek().map(str::to_string) {
            self.insert_yanked_text(&text);
        }

        self.last_action = Some(LastAction::Yank);
    }

    fn insert_yanked_text(&mut self, text: &str) {
        self.exit_history_browsing();
        let lines: Vec<&str> = text.split('\n').collect();
        let current = self.current_line().to_string();
        let before = head16(&current, self.state.cursor_col);
        let after = tail16(&current, self.state.cursor_col);

        if lines.len() == 1 {
            self.state.lines[self.state.cursor_line] = format!("{before}{text}{after}");
            self.set_cursor_col(self.state.cursor_col + len16(text));
        } else {
            self.state.lines[self.state.cursor_line] = format!("{before}{}", lines[0]);
            for (offset, middle) in lines[1..lines.len() - 1].iter().enumerate() {
                self.state
                    .lines
                    .insert(self.state.cursor_line + 1 + offset, (*middle).to_string());
            }
            let last_line_index = self.state.cursor_line + lines.len() - 1;
            let last = lines[lines.len() - 1];
            self.state
                .lines
                .insert(last_line_index, format!("{last}{after}"));
            self.state.cursor_line = last_line_index;
            self.set_cursor_col(len16(last));
        }

        self.emit_change();
    }

    fn delete_yanked_text(&mut self) {
        let Some(yanked) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        if yanked.is_empty() {
            return;
        }

        let yank_lines: Vec<&str> = yanked.split('\n').collect();

        if yank_lines.len() == 1 {
            let current = self.current_line().to_string();
            let delete_len = len16(&yanked);
            let start = self.state.cursor_col.saturating_sub(delete_len);
            let before = head16(&current, start);
            let after = tail16(&current, self.state.cursor_col);
            self.state.lines[self.state.cursor_line] = format!("{before}{after}");
            self.set_cursor_col(start);
        } else {
            let start_line = self.state.cursor_line.saturating_sub(yank_lines.len() - 1);
            let start_col = len16(self.line_at(start_line)).saturating_sub(len16(yank_lines[0]));

            let after_cursor = tail16(self.current_line(), self.state.cursor_col).to_string();
            let before_yank = head16(self.line_at(start_line), start_col).to_string();

            let merged = format!("{before_yank}{after_cursor}");
            let end = (start_line + yank_lines.len()).min(self.state.lines.len());
            self.state.lines.splice(start_line..end, [merged]);

            self.state.cursor_line = start_line;
            self.set_cursor_col(start_col);
        }

        self.emit_change();
    }

    pub(super) fn undo(&mut self) {
        self.exit_history_browsing();
        let Some(snapshot): Option<EditorSnapshot> = self.undo_stack.pop() else {
            return;
        };
        self.state = snapshot.state;
        self.pastes = snapshot.pastes;
        self.paste_counter = snapshot.paste_counter;
        self.last_action = None;
        self.preferred_visual_col = None;
        self.emit_change();
    }

    pub(super) fn jump_to_char(&mut self, character: &str, direction: JumpMode) {
        self.last_action = None;
        let forward = direction == JumpMode::Forward;
        let needle: Vec<u16> = character.encode_utf16().collect();

        let mut line_index = self.state.cursor_line as i64;
        let end = if forward {
            self.state.lines.len() as i64
        } else {
            -1
        };
        let step = if forward { 1 } else { -1 };

        while line_index != end {
            let line = self.line_at(line_index as usize);
            let units: Vec<u16> = line.encode_utf16().collect();
            let is_current = line_index as usize == self.state.cursor_line;

            let found = if forward {
                let from = if is_current {
                    self.state.cursor_col + 1
                } else {
                    0
                };
                index_of(&units, &needle, from)
            } else {
                let from = if is_current {
                    self.state.cursor_col.saturating_sub(1)
                } else {
                    usize::MAX
                };
                last_index_of(&units, &needle, from)
            };

            if let Some(index) = found {
                self.state.cursor_line = line_index as usize;
                self.set_cursor_col(index);
                return;
            }
            line_index += step;
        }
    }

    fn is_slash_menu_allowed(&self) -> bool {
        self.state.cursor_line == 0
    }

    pub(super) fn is_at_start_of_message(&self) -> bool {
        if !self.is_slash_menu_allowed() {
            return false;
        }
        let before = self.text_before_cursor();
        let trimmed = super::text::js_trim(&before);
        trimmed.is_empty() || trimmed == "/"
    }

    pub(super) fn is_in_slash_command_context(&self, text_before_cursor: &str) -> bool {
        self.is_slash_menu_allowed()
            && super::text::js_trim_start(text_before_cursor).starts_with('/')
    }

    pub(super) fn is_in_slash_command_name_context(&self, text_before_cursor: &str) -> bool {
        self.is_in_slash_command_context(text_before_cursor)
            && !super::text::js_trim_start(text_before_cursor).contains(' ')
    }
}

fn decode_csi_u_controls(text: &str) -> String {
    let regex = crate::js::regex!(r"\x1b\[(\d+);5u", "");
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for found in regex.find_iter(text) {
        let range = found.range();
        let Some(code) = found.group(1).map(|group| &text[group]) else {
            continue;
        };
        let codepoint = code.parse::<f64>().unwrap_or(f64::NAN);
        let replacement = if (97.0..=122.0).contains(&codepoint) {
            char::from_u32(codepoint as u32 - 96)
        } else if (65.0..=90.0).contains(&codepoint) {
            char::from_u32(codepoint as u32 - 64)
        } else {
            None
        };
        if let Some(replacement) = replacement {
            out.push_str(&text[copied..range.start]);
            out.push(replacement);
            copied = range.end;
        }
    }
    out.push_str(&text[copied..]);
    out
}
