use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::autocomplete::{
    AppliedCompletion, AutocompleteItem, AutocompleteProvider, AutocompleteSuggestions,
    CombinedAutocompleteProvider, SuggestionOptions,
};
use pixy_tui::components::editor::{Editor, EditorContext, EditorOptions, EditorTheme};
use pixy_tui::components::select_list::SelectListTheme;
use pixy_tui::keybindings::{KeybindingsConfig, KeybindingsManager, tui_keybindings};
use pixy_tui::terminal_image::TerminalImages;
use pixy_tui::tui::{
    Component, TuiEnv, TuiHandle, TuiMouseButton, TuiMouseEvent, TuiMouseEventType,
};
use pixy_tui::utils::strip_terminal_sequences;

use crate::virtual_terminal::{FakeHost, VirtualTerminal};

pub fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

pub fn slice16(text: &str, start: usize, end: usize) -> String {
    let all: Vec<u16> = text.encode_utf16().collect();
    let start = start.min(all.len());
    let end = end.min(all.len()).max(start);
    String::from_utf16_lossy(&all[start..end])
}

pub fn plain(text: &str) -> String {
    strip_terminal_sequences(text).into_owned()
}

pub struct Rig {
    pub terminal: Rc<RefCell<VirtualTerminal>>,
    pub clock: Rc<Cell<f64>>,
    pub keybindings: Rc<RefCell<KeybindingsManager>>,
    pub handle: TuiHandle,
    env: TuiEnv,
}

impl Rig {
    pub fn new(columns: f64, rows: f64) -> Self {
        let host = Rc::new(FakeHost::new());
        let images = Rc::new(RefCell::new(TerminalImages::new()));
        Self {
            terminal: Rc::new(RefCell::new(VirtualTerminal::new(columns, rows))),
            clock: Rc::new(Cell::new(0.0)),
            keybindings: Rc::new(RefCell::new(KeybindingsManager::new(
                tui_keybindings(),
                KeybindingsConfig::new(),
            ))),
            handle: TuiHandle::default(),
            env: TuiEnv { host, images },
        }
    }

    pub fn context(&self) -> EditorContext {
        let clock = Rc::clone(&self.clock);
        EditorContext {
            handle: self.handle.clone(),
            terminal: self.terminal.clone(),
            env: self.env.clone(),
            keybindings: Rc::clone(&self.keybindings),
            clock: Rc::new(move || clock.get()),
        }
    }

    pub fn theme(&self) -> EditorTheme {
        EditorTheme {
            border_color: Rc::new(|text: &str| format!("\x1b[2m{text}\x1b[22m")),
            select_list: SelectListTheme {
                selected_prefix: Rc::new(|text: &str| text.to_string()),
                selected_text: Rc::new(|text: &str| format!("\x1b[1m{text}\x1b[22m")),
                description: Rc::new(|text: &str| text.to_string()),
                scroll_info: Rc::new(|text: &str| format!("\x1b[2m{text}\x1b[22m")),
                no_match: Rc::new(|text: &str| format!("\x1b[2m{text}\x1b[22m")),
            },
        }
    }

    pub fn editor(&self) -> Editor {
        Editor::new(self.context(), self.theme(), EditorOptions::default())
    }

    pub fn editor_with(&self, theme: EditorTheme, options: EditorOptions) -> Editor {
        Editor::new(self.context(), theme, options)
    }

    pub fn advance(&self, milliseconds: f64) {
        self.clock.set(self.clock.get() + milliseconds);
    }

    pub fn set_keybindings(&self, config: KeybindingsConfig) {
        *self.keybindings.borrow_mut() = KeybindingsManager::new(tui_keybindings(), config);
    }
}

pub fn editor() -> Editor {
    Rig::new(80.0, 24.0).editor()
}

pub fn editor_sized(columns: f64, rows: f64) -> Editor {
    Rig::new(columns, rows).editor()
}

pub fn apply_completion(
    lines: &[String],
    cursor_line: usize,
    cursor_col: usize,
    item: &AutocompleteItem,
    prefix: &str,
) -> AppliedCompletion {
    let line = lines.get(cursor_line).cloned().unwrap_or_default();
    let before = slice16(&line, 0, cursor_col - units(prefix));
    let after = slice16(&line, cursor_col, usize::MAX);
    let mut new_lines = lines.to_vec();
    new_lines[cursor_line] = format!("{before}{}{after}", item.value);
    AppliedCompletion {
        lines: new_lines,
        cursor_line,
        cursor_col: cursor_col - units(prefix) + units(&item.value),
    }
}

pub type SuggestFn =
    dyn Fn(&[String], usize, usize, &SuggestionOptions) -> Option<AutocompleteSuggestions>;

pub struct MockProvider {
    pub triggers: Vec<String>,
    pub suggest: Box<SuggestFn>,
    pub delegate: Option<CombinedAutocompleteProvider>,
}

impl MockProvider {
    pub fn new(
        suggest: impl Fn(&[String], usize, usize, &SuggestionOptions) -> Option<AutocompleteSuggestions>
        + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            triggers: Vec::new(),
            suggest: Box::new(suggest),
            delegate: None,
        })
    }

    pub fn delegating(
        delegate: CombinedAutocompleteProvider,
        suggest: impl Fn(&[String], usize, usize, &SuggestionOptions) -> Option<AutocompleteSuggestions>
        + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            triggers: Vec::new(),
            suggest: Box::new(suggest),
            delegate: Some(delegate),
        })
    }

    pub fn with_triggers(
        triggers: &[&str],
        suggest: impl Fn(&[String], usize, usize, &SuggestionOptions) -> Option<AutocompleteSuggestions>
        + 'static,
    ) -> Rc<Self> {
        Rc::new(Self {
            triggers: triggers.iter().map(|t| (*t).to_string()).collect(),
            suggest: Box::new(suggest),
            delegate: None,
        })
    }
}

impl AutocompleteProvider for MockProvider {
    fn trigger_characters(&self) -> &[String] {
        &self.triggers
    }

    fn get_suggestions(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        options: &SuggestionOptions,
    ) -> Option<AutocompleteSuggestions> {
        (self.suggest)(lines, cursor_line, cursor_col, options)
    }

    fn apply_completion(
        &self,
        lines: &[String],
        cursor_line: usize,
        cursor_col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> AppliedCompletion {
        match &self.delegate {
            Some(delegate) => {
                delegate.apply_completion(lines, cursor_line, cursor_col, item, prefix)
            }
            None => apply_completion(lines, cursor_line, cursor_col, item, prefix),
        }
    }
}

pub fn item(value: &str, label: &str) -> AutocompleteItem {
    AutocompleteItem {
        value: value.to_string(),
        label: label.to_string(),
        description: None,
    }
}

pub fn before_cursor(lines: &[String], cursor_line: usize, cursor_col: usize) -> String {
    slice16(
        lines.get(cursor_line).map_or("", String::as_str),
        0,
        cursor_col,
    )
}

pub fn capture_submit(editor: &mut Editor) -> Rc<RefCell<String>> {
    let submitted = Rc::new(RefCell::new(String::new()));
    let sink = Rc::clone(&submitted);
    editor.set_on_submit(Some(Box::new(move |text: &str| {
        *sink.borrow_mut() = text.to_string();
    })));
    submitted
}

pub fn capture_submits(editor: &mut Editor) -> Rc<RefCell<Vec<String>>> {
    let submitted = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&submitted);
    editor.set_on_submit(Some(Box::new(move |text: &str| {
        sink.borrow_mut().push(text.to_string());
    })));
    submitted
}

pub fn paste_with_marker(editor: &mut Editor) -> String {
    let big_content = "line\n".repeat(20);
    editor.handle_input(&format!("\x1b[200~{}\x1b[201~", big_content.trim_end()));
    editor.get_text()
}

pub fn big_paste(tag: &str) -> String {
    (0..12)
        .map(|index| format!("{tag}{index}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn marker_in(text: &str) -> String {
    let start = text.find("[paste #").expect("paste marker");
    let end = start + text[start..].find(']').expect("marker end") + 1;
    text[start..end].to_string()
}

pub fn suggestions(prefix: &str, items: Vec<AutocompleteItem>) -> Option<AutocompleteSuggestions> {
    Some(AutocompleteSuggestions {
        items,
        prefix: prefix.to_string(),
    })
}

pub fn command_argument(before_cursor: &str, command: &str) -> Option<String> {
    let rest = before_cursor.strip_prefix(command)?;
    let argument = rest.trim_start_matches(char::is_whitespace);
    if argument.len() == rest.len() || argument.is_empty() || argument.contains(char::is_whitespace)
    {
        return None;
    }
    Some(argument.to_string())
}

pub fn type_chars(editor: &mut Editor, text: &str) {
    for ch in text.chars() {
        editor.handle_input(&ch.to_string());
    }
}

pub fn click(x: i64, y: i64, width: i64) -> TuiMouseEvent {
    TuiMouseEvent {
        kind: TuiMouseEventType::Click,
        button: TuiMouseButton::Left,
        x,
        y,
        screen_x: x,
        screen_y: y,
        width,
        height: 24,
        shift: false,
        alt: false,
        ctrl: false,
        wheel_delta: None,
        click_count: None,
    }
}
