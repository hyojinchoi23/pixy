//! Multi-line prompt editor component.

use std::cell::RefCell;
use std::rc::Rc;

use regress::Regex;

use crate::autocomplete::{
    AbortController, AutocompleteItem, AutocompleteProvider, PendingSuggestions,
};
use crate::components::select_list::{SelectItem, SelectList};
use crate::editor_component::{BorderColor, EditorComponent, EditorTextCallback};
use crate::key_context::{KeyContext, SharedKeyContext};
use crate::keybindings::KeybindingsManager;
use crate::keys::Keyboard;
use crate::kill_ring::KillRing;
use crate::terminal::Terminal;
use crate::terminal_host::TerminalHost;
use crate::tui::{Component, RenderedLines, TuiEnv, TuiHandle};
use crate::undo_stack::UndoStack;

mod completion;
mod edit;
mod input;
mod menu;
mod motion;
mod render;
mod text;

pub use menu::{EditorOptions, EditorTheme};
pub use text::{TextChunk, word_wrap_line};

const DEFAULT_AUTOCOMPLETE_TRIGGER_CHARACTERS: [&str; 2] = ["@", "#"];
const DEFAULT_AUTOCOMPLETE_MAX_VISIBLE: usize = 5;

/// Everything the editor needs from the session that owns it.
#[derive(Clone)]
pub struct EditorContext {
    pub handle: TuiHandle,
    pub terminal: Rc<RefCell<dyn Terminal>>,
    pub env: TuiEnv,
    pub keybindings: Rc<RefCell<KeybindingsManager>>,
    pub clock: Rc<dyn Fn() -> f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EditorState {
    lines: Vec<String>,
    cursor_line: usize,
    cursor_col: usize,
}

impl EditorState {
    fn empty() -> Self {
        Self {
            lines: vec![String::new()],
            cursor_line: 0,
            cursor_col: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct EditorSnapshot {
    state: EditorState,
    pastes: Vec<(u64, String)>,
    paste_counter: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LastAction {
    Kill,
    Yank,
    TypeWord,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JumpMode {
    Forward,
    Backward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutocompleteMode {
    Regular,
    Force,
}

#[derive(Clone, Copy, Debug)]
struct PendingAutocomplete {
    due: f64,
    force: bool,
    explicit_tab: bool,
}

struct ActiveAutocomplete {
    controller: AbortController,
    pending: Box<dyn PendingSuggestions>,
    force: bool,
    explicit_tab: bool,
    lines: Vec<String>,
    cursor_line: usize,
    cursor_col: usize,
}

const ACTIVE_AUTOCOMPLETE_POLL_MS: f64 = 10.0;

#[derive(Clone, Copy, Debug)]
struct VisualLine {
    logical_line: usize,
    start_col: usize,
    length: usize,
}

pub struct Editor {
    ctx: EditorContext,
    theme: EditorTheme,
    state: EditorState,
    focused: bool,
    padding_x: usize,
    last_width: usize,
    rendered_visible_line_count: usize,
    rendered_autocomplete_height: usize,
    scroll_offset: usize,
    pub border_color: BorderColor,
    autocomplete_provider: Option<Rc<dyn AutocompleteProvider>>,
    autocomplete_trigger_characters: Vec<String>,
    autocomplete_trigger_pattern: Option<Regex>,
    autocomplete_debounce_pattern: Option<Regex>,
    autocomplete_list: Option<SelectList>,
    autocomplete_selection: Rc<RefCell<Option<SelectItem>>>,
    list_keyboard: Rc<RefCell<Keyboard>>,
    list_keys: SharedKeyContext,
    autocomplete_state: Option<AutocompleteMode>,
    autocomplete_prefix: String,
    autocomplete_max_visible: usize,
    pending_autocomplete: Option<PendingAutocomplete>,
    active_autocomplete: Option<ActiveAutocomplete>,
    pastes: Vec<(u64, String)>,
    paste_counter: i64,
    paste_buffer: String,
    is_in_paste: bool,
    history: Vec<String>,
    history_index: i64,
    history_draft: Option<EditorState>,
    kill_ring: KillRing,
    last_action: Option<LastAction>,
    jump_mode: Option<JumpMode>,
    preferred_visual_col: Option<usize>,
    snapped_from_cursor_col: Option<usize>,
    undo_stack: UndoStack<EditorSnapshot>,
    keyboard: Keyboard,
    on_submit: Option<EditorTextCallback>,
    on_change: Option<EditorTextCallback>,
    pub disable_submit: bool,
}

fn sanitize_padding(value: f64) -> usize {
    if value.is_finite() {
        value.floor().max(0.0) as usize
    } else {
        0
    }
}

fn sanitize_max_visible(value: f64) -> usize {
    if value.is_finite() {
        value.floor().clamp(3.0, 20.0) as usize
    } else {
        DEFAULT_AUTOCOMPLETE_MAX_VISIBLE
    }
}

impl Editor {
    pub fn new(ctx: EditorContext, theme: EditorTheme, options: EditorOptions) -> Self {
        let trigger_characters: Vec<String> = DEFAULT_AUTOCOMPLETE_TRIGGER_CHARACTERS
            .iter()
            .map(|character| (*character).to_string())
            .collect();
        let border_color = Rc::clone(&theme.border_color);
        let list_keyboard = Rc::new(RefCell::new(Keyboard::default()));
        let list_keys = Rc::new(KeyContext::new(
            Rc::clone(&ctx.keybindings),
            Rc::clone(&list_keyboard),
            Rc::clone(&ctx.env.host) as Rc<dyn TerminalHost>,
        ));
        let mut editor = Self {
            ctx,
            theme,
            state: EditorState::empty(),
            focused: false,
            padding_x: sanitize_padding(options.padding_x.unwrap_or(0.0)),
            last_width: 80,
            rendered_visible_line_count: 1,
            rendered_autocomplete_height: 0,
            scroll_offset: 0,
            border_color,
            autocomplete_provider: None,
            autocomplete_trigger_characters: Vec::new(),
            autocomplete_trigger_pattern: None,
            autocomplete_debounce_pattern: None,
            autocomplete_list: None,
            autocomplete_selection: Rc::new(RefCell::new(None)),
            list_keyboard,
            list_keys,
            autocomplete_state: None,
            autocomplete_prefix: String::new(),
            autocomplete_max_visible: sanitize_max_visible(
                options
                    .autocomplete_max_visible
                    .unwrap_or(DEFAULT_AUTOCOMPLETE_MAX_VISIBLE as f64),
            ),
            pending_autocomplete: None,
            active_autocomplete: None,
            pastes: Vec::new(),
            paste_counter: 0,
            paste_buffer: String::new(),
            is_in_paste: false,
            history: Vec::new(),
            history_index: -1,
            history_draft: None,
            kill_ring: KillRing::new(),
            last_action: None,
            jump_mode: None,
            preferred_visual_col: None,
            snapped_from_cursor_col: None,
            undo_stack: UndoStack::new(),
            keyboard: Keyboard::default(),
            on_submit: None,
            on_change: None,
            disable_submit: false,
        };
        editor.apply_trigger_characters(trigger_characters);
        editor
    }

    pub fn set_on_submit(&mut self, callback: Option<EditorTextCallback>) {
        self.on_submit = callback;
    }

    pub fn set_on_change(&mut self, callback: Option<EditorTextCallback>) {
        self.on_change = callback;
    }

    pub fn get_padding_x(&self) -> usize {
        self.padding_x
    }

    pub fn set_padding_x(&mut self, padding: f64) {
        let next = sanitize_padding(padding);
        if self.padding_x != next {
            self.padding_x = next;
            self.ctx.handle.request_render(false);
        }
    }

    pub fn get_autocomplete_max_visible(&self) -> usize {
        self.autocomplete_max_visible
    }

    pub fn set_autocomplete_max_visible(&mut self, max_visible: f64) {
        let next = sanitize_max_visible(max_visible);
        if self.autocomplete_max_visible != next {
            self.autocomplete_max_visible = next;
            self.ctx.handle.request_render(false);
        }
    }

    pub fn add_to_history(&mut self, text: &str) {
        let trimmed = text::js_trim(text);
        if trimmed.is_empty() {
            return;
        }
        if let Some(existing) = self.history.iter().position(|entry| entry == trimmed) {
            self.history.remove(existing);
        }
        self.history.insert(0, trimmed.to_string());
        if self.history.len() > 100 {
            self.history.pop();
        }
    }

    pub fn get_text(&self) -> String {
        self.state.lines.join("\n")
    }

    pub fn get_expanded_text(&self) -> String {
        text::expand_markers(&self.get_text(), &self.pastes)
    }

    pub fn get_lines(&self) -> Vec<String> {
        self.state.lines.clone()
    }

    pub fn get_cursor(&self) -> Cursor {
        Cursor {
            line: self.state.cursor_line,
            col: self.state.cursor_col,
        }
    }

    pub fn is_showing_autocomplete(&self) -> bool {
        self.autocomplete_state.is_some()
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn next_deadline(&self) -> Option<f64> {
        let debounce = self.pending_autocomplete.map(|pending| pending.due);
        let active = self
            .active_autocomplete
            .as_ref()
            .map(|_| (self.ctx.clock)() + ACTIVE_AUTOCOMPLETE_POLL_MS);
        match (debounce, active) {
            (Some(due), Some(next)) => Some(due.min(next)),
            (due, next) => due.or(next),
        }
    }

    pub fn poll(&mut self) {
        self.poll_active_autocomplete();
        let Some(pending) = self.pending_autocomplete else {
            return;
        };
        if (self.ctx.clock)() < pending.due {
            return;
        }
        self.pending_autocomplete = None;
        self.run_autocomplete_request(pending.force, pending.explicit_tab);
    }

    fn line_at(&self, index: usize) -> &str {
        self.state.lines.get(index).map_or("", String::as_str)
    }

    fn current_line(&self) -> &str {
        self.line_at(self.state.cursor_line)
    }

    fn emit_change(&mut self) {
        let text = self.get_text();
        if let Some(callback) = self.on_change.as_mut() {
            callback(&text);
        }
    }

    fn valid_paste_ids(&self) -> Vec<u64> {
        self.pastes.iter().map(|(id, _)| *id).collect()
    }

    fn segment(&self, text: &str, mode: text::SegmentMode) -> Vec<crate::word_navigation::Segment> {
        text::segment_with_markers(text, mode, &self.valid_paste_ids())
    }

    fn set_cursor_col(&mut self, col: usize) {
        self.state.cursor_col = col;
        self.preferred_visual_col = None;
        self.snapped_from_cursor_col = None;
    }

    fn push_undo_snapshot(&mut self) {
        let snapshot = EditorSnapshot {
            state: self.state.clone(),
            pastes: self.pastes.clone(),
            paste_counter: self.paste_counter,
        };
        self.undo_stack.push(&snapshot);
    }

    fn set_paste(&mut self, id: u64, content: String) {
        match self.pastes.iter_mut().find(|(existing, _)| *existing == id) {
            Some(entry) => entry.1 = content,
            None => self.pastes.push((id, content)),
        }
    }

    fn paste_content(&self, id: u64) -> Option<String> {
        self.pastes
            .iter()
            .find(|(existing, _)| *existing == id)
            .map(|(_, content)| content.clone())
    }

    fn delete_paste(&mut self, id: u64) {
        self.pastes.retain(|(existing, _)| *existing != id);
    }
}

impl Component for Editor {
    fn render(&mut self, width: i64) -> RenderedLines {
        crate::tui::rendered(self.render_lines(width))
    }

    fn handle_input(&mut self, data: &str) {
        self.input(data);
    }

    fn timer_deadline(&self) -> Option<f64> {
        self.next_deadline()
    }

    fn poll_timers(&mut self, _now: f64) {
        self.poll();
    }

    fn handles_input(&self) -> bool {
        true
    }

    fn handle_mouse(
        &mut self,
        event: &crate::tui::TuiMouseEvent,
    ) -> Option<crate::tui::MouseResponse> {
        self.mouse(event).map(crate::tui::MouseResponse::Result)
    }

    fn captures_viewport_input(&self) -> bool {
        self.autocomplete_state.is_some()
    }

    fn is_focusable(&self) -> bool {
        true
    }

    fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }
}

impl EditorComponent for Editor {
    fn get_text(&self) -> String {
        Editor::get_text(self)
    }

    fn set_text(&mut self, text: &str) {
        Editor::set_text(self, text);
    }

    fn set_on_submit(&mut self, callback: Option<EditorTextCallback>) {
        Editor::set_on_submit(self, callback);
    }

    fn set_on_change(&mut self, callback: Option<EditorTextCallback>) {
        Editor::set_on_change(self, callback);
    }

    fn add_to_history(&mut self, text: &str) {
        Editor::add_to_history(self, text);
    }

    fn insert_text_at_cursor(&mut self, text: &str) {
        Editor::insert_text_at_cursor(self, text);
    }

    fn get_expanded_text(&self) -> String {
        Editor::get_expanded_text(self)
    }

    fn set_autocomplete_provider(&mut self, provider: Rc<dyn AutocompleteProvider>) {
        Editor::set_autocomplete_provider(self, provider);
    }

    fn set_border_color(&mut self, border_color: BorderColor) {
        self.border_color = border_color;
    }

    fn set_padding_x(&mut self, padding: i64) {
        Editor::set_padding_x(self, padding as f64);
    }

    fn set_autocomplete_max_visible(&mut self, max_visible: i64) {
        Editor::set_autocomplete_max_visible(self, max_visible as f64);
    }
}

pub(crate) fn best_match_index(items: &[AutocompleteItem], prefix: &str) -> Option<usize> {
    if prefix.is_empty() {
        return None;
    }
    let mut first_prefix = None;
    for (index, item) in items.iter().enumerate() {
        if item.value == prefix {
            return Some(index);
        }
        if first_prefix.is_none() && item.value.starts_with(prefix) {
            first_prefix = Some(index);
        }
    }
    first_prefix
}
