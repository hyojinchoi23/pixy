use crate::alt_screen_search::SearchInput;
use crate::js::{utf16_len, utf16_slice};
use crate::key_context::SharedKeyContext;
use crate::keys::decode_printable_key;
use crate::kill_ring::{KillRing, KillRingPushOptions};
use crate::tui::{
    CURSOR_MARKER, Component, MouseResponse, RenderedLines, TuiMouseButton, TuiMouseEvent,
    TuiMouseEventResult, TuiMouseEventType, render_fake_cursor, rendered,
};
use crate::undo_stack::UndoStack;
use crate::utils::{
    graphemes, is_whitespace_char, slice_by_column, truncate_to_width, visible_width,
};
use crate::word_navigation::{WordNavigationOptions, find_word_backward, find_word_forward};

use super::text::StyleFn;

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

pub type SubmitCallback = Box<dyn FnMut(&str)>;

#[derive(Clone)]
struct InputState {
    value: String,
    cursor: usize,
}

#[derive(Default)]
pub struct InputOptions {
    pub prompt: Option<String>,
    pub placeholder: Option<String>,
    pub placeholder_style: Option<StyleFn>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LastAction {
    Kill,
    Yank,
    TypeWord,
}

fn utf16_graphemes_len(text: &str) -> Option<usize> {
    graphemes(text).last().map(utf16_len)
}

fn first_grapheme_len(text: &str) -> Option<usize> {
    graphemes(text).next().map(utf16_len)
}

fn truncate(text: &str, width: i64) -> String {
    truncate_to_width(text, width as f64, "", false).unwrap_or_default()
}

/// Input component - single-line text input with horizontal scrolling
pub struct Input {
    value: String,
    cursor: usize,
    prompt: String,
    placeholder: String,
    placeholder_style: StyleFn,
    rendered_start_column: i64,
    keys: SharedKeyContext,
    pub on_submit: Option<SubmitCallback>,
    pub on_escape: Option<Box<dyn FnMut()>>,
    pub focused: bool,
    paste_buffer: String,
    is_in_paste: bool,
    kill_ring: KillRing,
    last_action: Option<LastAction>,
    undo_stack: UndoStack<InputState>,
}

impl Input {
    pub fn new(keys: SharedKeyContext, options: InputOptions) -> Self {
        Self {
            value: String::new(),
            cursor: 0,
            prompt: options.prompt.unwrap_or_else(|| "> ".to_string()),
            placeholder: options.placeholder.unwrap_or_default(),
            placeholder_style: options
                .placeholder_style
                .unwrap_or_else(|| std::rc::Rc::new(|text| text.to_string())),
            rendered_start_column: 0,
            keys,
            on_submit: None,
            on_escape: None,
            focused: false,
            paste_buffer: String::new(),
            is_in_paste: false,
            kill_ring: KillRing::new(),
            last_action: None,
            undo_stack: UndoStack::new(),
        }
    }

    pub fn get_value(&self) -> String {
        self.value.clone()
    }

    /// Replace the value and put the cursor after it, as `Editor.setText` does, so typing continues a prefilled value.
    /// The change is one undo step, and typing, kills and yank-pop after it do not continue edits from before it.
    pub fn set_value(&mut self, value: &str) {
        self.last_action = None;
        if value != self.value {
            self.push_undo();
        }
        self.value = value.to_string();
        self.cursor = utf16_len(value);
    }

    fn len(&self) -> usize {
        utf16_len(&self.value)
    }

    fn before_cursor(&self) -> &str {
        utf16_slice(&self.value, 0, self.cursor)
    }

    fn after_cursor(&self) -> &str {
        utf16_slice(&self.value, self.cursor, self.len())
    }

    fn splice(&mut self, start: usize, end: usize, insert: &str) {
        let len = self.len();
        self.value = format!(
            "{}{insert}{}",
            utf16_slice(&self.value, 0, start),
            utf16_slice(&self.value, end, len)
        );
    }

    fn insert_character(&mut self, text: &str) {
        if is_whitespace_char(text) || self.last_action != Some(LastAction::TypeWord) {
            self.push_undo();
        }
        self.last_action = Some(LastAction::TypeWord);
        self.splice(self.cursor, self.cursor, text);
        self.cursor += utf16_len(text);
    }

    fn handle_backspace(&mut self) {
        self.last_action = None;
        if self.cursor > 0 {
            self.push_undo();
            let grapheme_length = utf16_graphemes_len(self.before_cursor()).unwrap_or(1);
            self.splice(self.cursor - grapheme_length, self.cursor, "");
            self.cursor -= grapheme_length;
        }
    }

    fn handle_forward_delete(&mut self) {
        self.last_action = None;
        if self.cursor < self.len() {
            self.push_undo();
            let grapheme_length = first_grapheme_len(self.after_cursor()).unwrap_or(1);
            self.splice(self.cursor, self.cursor + grapheme_length, "");
        }
    }

    fn delete_to_line_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.push_undo();
        let deleted_text = self.before_cursor().to_string();
        self.kill_ring.push(
            &deleted_text,
            KillRingPushOptions {
                prepend: true,
                accumulate: self.last_action == Some(LastAction::Kill),
            },
        );
        self.last_action = Some(LastAction::Kill);
        self.value = self.after_cursor().to_string();
        self.cursor = 0;
    }

    fn delete_to_line_end(&mut self) {
        if self.cursor >= self.len() {
            return;
        }
        self.push_undo();
        let deleted_text = self.after_cursor().to_string();
        self.kill_ring.push(
            &deleted_text,
            KillRingPushOptions {
                prepend: false,
                accumulate: self.last_action == Some(LastAction::Kill),
            },
        );
        self.last_action = Some(LastAction::Kill);
        self.value = self.before_cursor().to_string();
    }

    fn delete_word_backwards(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let was_kill = self.last_action == Some(LastAction::Kill);
        self.push_undo();

        let old_cursor = self.cursor;
        self.move_word_backwards();
        let delete_from = self.cursor;
        self.cursor = old_cursor;

        let deleted_text = utf16_slice(&self.value, delete_from, self.cursor).to_string();
        self.kill_ring.push(
            &deleted_text,
            KillRingPushOptions {
                prepend: true,
                accumulate: was_kill,
            },
        );
        self.last_action = Some(LastAction::Kill);

        self.splice(delete_from, self.cursor, "");
        self.cursor = delete_from;
    }

    fn delete_word_forward(&mut self) {
        if self.cursor >= self.len() {
            return;
        }
        let was_kill = self.last_action == Some(LastAction::Kill);
        self.push_undo();

        let old_cursor = self.cursor;
        self.move_word_forwards();
        let delete_to = self.cursor;
        self.cursor = old_cursor;

        let deleted_text = utf16_slice(&self.value, self.cursor, delete_to).to_string();
        self.kill_ring.push(
            &deleted_text,
            KillRingPushOptions {
                prepend: false,
                accumulate: was_kill,
            },
        );
        self.last_action = Some(LastAction::Kill);

        self.splice(self.cursor, delete_to, "");
    }

    fn yank(&mut self) {
        let Some(text) = self.kill_ring.peek().filter(|text| !text.is_empty()) else {
            return;
        };
        let text = text.to_string();
        self.push_undo();
        self.splice(self.cursor, self.cursor, &text);
        self.cursor += utf16_len(&text);
        self.last_action = Some(LastAction::Yank);
    }

    fn yank_pop(&mut self) {
        if self.last_action != Some(LastAction::Yank) || self.kill_ring.len() <= 1 {
            return;
        }
        self.push_undo();

        let previous_length = self.kill_ring.peek().map_or(0, utf16_len);
        self.splice(self.cursor - previous_length, self.cursor, "");
        self.cursor -= previous_length;

        self.kill_ring.rotate();
        let text = self.kill_ring.peek().unwrap_or_default().to_string();
        self.splice(self.cursor, self.cursor, &text);
        self.cursor += utf16_len(&text);
        self.last_action = Some(LastAction::Yank);
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(&InputState {
            value: self.value.clone(),
            cursor: self.cursor,
        });
    }

    fn undo(&mut self) {
        let Some(snapshot) = self.undo_stack.pop() else {
            return;
        };
        self.value = snapshot.value;
        self.cursor = snapshot.cursor;
        self.last_action = None;
    }

    fn move_word_backwards(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.last_action = None;
        self.cursor =
            find_word_backward(&self.value, self.cursor, &WordNavigationOptions::default());
    }

    fn move_word_forwards(&mut self) {
        if self.cursor >= self.len() {
            return;
        }
        self.last_action = None;
        self.cursor =
            find_word_forward(&self.value, self.cursor, &WordNavigationOptions::default());
    }

    fn handle_paste(&mut self, pasted_text: &str) {
        self.last_action = None;
        self.push_undo();
        let clean_text = pasted_text
            .replace("\r\n", "")
            .replace(['\r', '\n'], "")
            .replace('\t', "    ");
        self.splice(self.cursor, self.cursor, &clean_text);
        self.cursor += utf16_len(&clean_text);
    }

    fn submit(&mut self) {
        let value = self.value.clone();
        if let Some(on_submit) = &mut self.on_submit {
            on_submit(&value);
        }
    }

    fn handle_key(&mut self, data: &str) {
        let keys = self.keys.clone();
        if keys.matches(data, "tui.select.cancel") {
            if let Some(on_escape) = &mut self.on_escape {
                on_escape();
            }
            return;
        }
        if keys.matches(data, "tui.editor.undo") {
            self.undo();
            return;
        }
        if keys.matches(data, "tui.input.submit") || data == "\n" {
            self.submit();
            return;
        }
        if keys.matches(data, "tui.editor.deleteCharBackward") {
            self.handle_backspace();
            return;
        }
        if keys.matches(data, "tui.editor.deleteCharForward") {
            self.handle_forward_delete();
            return;
        }
        if keys.matches(data, "tui.editor.deleteWordBackward") {
            self.delete_word_backwards();
            return;
        }
        if keys.matches(data, "tui.editor.deleteWordForward") {
            self.delete_word_forward();
            return;
        }
        if keys.matches(data, "tui.editor.deleteToLineStart") {
            self.delete_to_line_start();
            return;
        }
        if keys.matches(data, "tui.editor.deleteToLineEnd") {
            self.delete_to_line_end();
            return;
        }
        if keys.matches(data, "tui.editor.yank") {
            self.yank();
            return;
        }
        if keys.matches(data, "tui.editor.yankPop") {
            self.yank_pop();
            return;
        }
        if keys.matches(data, "tui.editor.cursorLeft") {
            self.last_action = None;
            if self.cursor > 0 {
                self.cursor -= utf16_graphemes_len(self.before_cursor()).unwrap_or(1);
            }
            return;
        }
        if keys.matches(data, "tui.editor.cursorRight") {
            self.last_action = None;
            if self.cursor < self.len() {
                self.cursor += first_grapheme_len(self.after_cursor()).unwrap_or(1);
            }
            return;
        }
        if keys.matches(data, "tui.editor.cursorLineStart") {
            self.last_action = None;
            self.cursor = 0;
            return;
        }
        if keys.matches(data, "tui.editor.cursorLineEnd") {
            self.last_action = None;
            self.cursor = self.len();
            return;
        }
        if keys.matches(data, "tui.editor.cursorWordLeft") {
            self.move_word_backwards();
            return;
        }
        if keys.matches(data, "tui.editor.cursorWordRight") {
            self.move_word_forwards();
            return;
        }

        if let Some(printable) = decode_printable_key(data) {
            self.insert_character(&printable.to_string());
            return;
        }

        let has_control_chars = data.chars().any(|ch| {
            let code = ch as u32;
            code < 32 || code == 0x7f || (0x80..=0x9f).contains(&code)
        });
        if !has_control_chars {
            self.insert_character(data);
        }
    }

    fn render_line(&mut self, width: i64) -> String {
        let available_width = width - visible_width(&self.prompt) as i64;

        if available_width <= 0 {
            return truncate(&self.prompt, width);
        }

        if self.value.is_empty() && !self.placeholder.is_empty() {
            let placeholder = truncate(&self.placeholder, available_width);
            let at_cursor = graphemes(&placeholder).next().unwrap_or(" ");
            let after_cursor = placeholder.get(at_cursor.len()..).unwrap_or_default();
            let marker = if self.focused { CURSOR_MARKER } else { "" };
            let cursor_char = render_fake_cursor(&(self.placeholder_style)(at_cursor));
            let text_with_cursor = format!(
                "{marker}{cursor_char}{}",
                (self.placeholder_style)(after_cursor)
            );
            let padding = " ".repeat(
                (available_width as f64 - visible_width(&text_with_cursor)).max(0.0) as usize,
            );
            return format!("{}{text_with_cursor}{padding}", self.prompt);
        }

        let visible_text: String;
        let mut cursor_display = self.cursor;
        self.rendered_start_column = 0;
        let total_width = visible_width(&self.value) as i64;

        if total_width < available_width {
            visible_text = self.value.clone();
        } else {
            let scroll_width = if self.cursor == self.len() {
                available_width - 1
            } else {
                available_width
            };
            let cursor_col = visible_width(self.before_cursor()) as i64;

            if scroll_width > 0 {
                let half_width = scroll_width.div_euclid(2);
                let start_col = if cursor_col < half_width {
                    0
                } else if cursor_col > total_width - half_width {
                    0.max(total_width - scroll_width)
                } else {
                    0.max(cursor_col - half_width)
                };

                self.rendered_start_column = start_col;
                visible_text =
                    slice_by_column(&self.value, start_col as f64, scroll_width as f64, true);
                let before = slice_by_column(
                    &self.value,
                    start_col as f64,
                    0.max(cursor_col - start_col) as f64,
                    true,
                );
                cursor_display = utf16_len(&before);
            } else {
                visible_text = String::new();
                cursor_display = 0;
            }
        }

        let visible_len = utf16_len(&visible_text);
        let rest = utf16_slice(&visible_text, cursor_display, visible_len);
        let at_cursor = graphemes(rest).next().unwrap_or(" ");
        let before_cursor = utf16_slice(&visible_text, 0, cursor_display);
        let after_cursor = utf16_slice(
            &visible_text,
            cursor_display + utf16_len(at_cursor),
            visible_len,
        );

        let marker = if self.focused { CURSOR_MARKER } else { "" };
        let cursor_char = render_fake_cursor(at_cursor);
        let text_with_cursor = format!("{before_cursor}{marker}{cursor_char}{after_cursor}");

        let padding = " "
            .repeat((available_width as f64 - visible_width(&text_with_cursor)).max(0.0) as usize);
        format!("{}{text_with_cursor}{padding}", self.prompt)
    }
}

impl Component for Input {
    fn render(&mut self, width: i64) -> RenderedLines {
        rendered(vec![self.render_line(width)])
    }

    fn handle_input(&mut self, data: &str) {
        let mut data = data.to_string();
        if data.contains(PASTE_START) {
            self.is_in_paste = true;
            self.paste_buffer.clear();
            data = data.replacen(PASTE_START, "", 1);
        }

        if self.is_in_paste {
            self.paste_buffer.push_str(&data);
            if let Some(end_index) = self.paste_buffer.find(PASTE_END) {
                let paste_content = self.paste_buffer[..end_index].to_string();
                self.handle_paste(&paste_content);
                self.is_in_paste = false;
                let remaining = self.paste_buffer[end_index + PASTE_END.len()..].to_string();
                self.paste_buffer.clear();
                if !remaining.is_empty() {
                    Component::handle_input(self, &remaining);
                }
            }
            return;
        }

        self.handle_key(&data);
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn handle_mouse(&mut self, event: &TuiMouseEvent) -> Option<MouseResponse> {
        if event.kind != TuiMouseEventType::Press
            || event.button != TuiMouseButton::Left
            || event.y != 0
        {
            return None;
        }
        let visible_column = 0.max(event.x - 2);
        let target_column = self.rendered_start_column + visible_column;
        let mut current_column = 0;
        self.cursor = self.len();
        let mut index = 0;
        for grapheme in graphemes(&self.value) {
            let next_column = current_column + visible_width(grapheme) as i64;
            if target_column < next_column {
                self.cursor = index;
                break;
            }
            current_column = next_column;
            index += utf16_len(grapheme);
        }
        self.last_action = None;
        Some(MouseResponse::Result(TuiMouseEventResult {
            handled: true,
            focus: true,
            ..TuiMouseEventResult::default()
        }))
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
}

impl SearchInput for Input {
    fn get_value(&self) -> String {
        Input::get_value(self)
    }

    fn handle_input(&mut self, data: &str) {
        Component::handle_input(self, data);
    }

    fn render(&mut self, width: i64) -> Vec<String> {
        Component::render(self, width).as_ref().clone()
    }

    fn invalidate(&mut self) {
        Component::invalidate(self);
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
}
