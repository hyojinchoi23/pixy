use crate::keys::{Keyboard, TerminalEnvironment};

pub type KeyId = String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyIds {
    One(KeyId),
    Many(Vec<KeyId>),
}

impl KeyIds {
    fn normalized(&self) -> Vec<KeyId> {
        let keys: &[KeyId] = match self {
            Self::One(key) => std::slice::from_ref(key),
            Self::Many(keys) => keys,
        };
        let mut result: Vec<KeyId> = Vec::new();
        for key in keys {
            if !result.contains(key) {
                result.push(key.clone());
            }
        }
        result
    }
}

impl From<&str> for KeyIds {
    fn from(key: &str) -> Self {
        Self::One(key.to_string())
    }
}

impl From<Vec<&str>> for KeyIds {
    fn from(keys: Vec<&str>) -> Self {
        Self::Many(keys.into_iter().map(str::to_string).collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingDefinition {
    pub default_keys: KeyIds,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeybindingDefinitions(Vec<(String, KeybindingDefinition)>);

impl KeybindingDefinitions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: &str, definition: KeybindingDefinition) {
        match self.0.iter_mut().find(|(name, _)| name == id) {
            Some((_, existing)) => *existing = definition,
            None => self.0.push((id.to_string(), definition)),
        }
    }

    pub fn get(&self, id: &str) -> Option<&KeybindingDefinition> {
        self.0
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, definition)| definition)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &KeybindingDefinition)> {
        self.0
            .iter()
            .map(|(id, definition)| (id.as_str(), definition))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeybindingsConfig(Vec<(String, Option<KeyIds>)>);

impl KeybindingsConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, id: &str, keys: Option<KeyIds>) {
        match self.0.iter_mut().find(|(name, _)| name == id) {
            Some((_, existing)) => *existing = keys,
            None => self.0.push((id.to_string(), keys)),
        }
    }

    pub fn get(&self, id: &str) -> Option<&KeyIds> {
        self.0
            .iter()
            .find(|(name, _)| name == id)
            .and_then(|(_, keys)| keys.as_ref())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<&KeyIds>)> {
        self.0.iter().map(|(id, keys)| (id.as_str(), keys.as_ref()))
    }
}

const TUI_KEYBINDING_TABLE: &[(&str, &[&str], bool, &str)] = &[
    ("tui.editor.cursorUp", &["up"], true, "Move cursor up"),
    ("tui.editor.cursorDown", &["down"], true, "Move cursor down"),
    (
        "tui.editor.historyPrevious",
        &[],
        false,
        "Select previous prompt history entry",
    ),
    (
        "tui.editor.historyNext",
        &[],
        false,
        "Select next prompt history entry",
    ),
    (
        "tui.editor.cursorLeft",
        &["left", "ctrl+b"],
        false,
        "Move cursor left",
    ),
    (
        "tui.editor.cursorRight",
        &["right", "ctrl+f"],
        false,
        "Move cursor right",
    ),
    (
        "tui.editor.cursorWordLeft",
        &["alt+left", "ctrl+left", "alt+b"],
        false,
        "Move cursor word left",
    ),
    (
        "tui.editor.cursorWordRight",
        &["alt+right", "ctrl+right", "alt+f"],
        false,
        "Move cursor word right",
    ),
    (
        "tui.editor.cursorLineStart",
        &["home", "ctrl+a"],
        false,
        "Move to line start",
    ),
    (
        "tui.editor.cursorLineEnd",
        &["end", "ctrl+e"],
        false,
        "Move to line end",
    ),
    (
        "tui.editor.jumpForward",
        &["ctrl+]"],
        true,
        "Jump forward to character",
    ),
    (
        "tui.editor.jumpBackward",
        &["ctrl+alt+]"],
        true,
        "Jump backward to character",
    ),
    (
        "tui.editor.pageUp",
        &["pageUp", "ctrl+pageUp"],
        false,
        "Page up",
    ),
    (
        "tui.editor.pageDown",
        &["pageDown", "ctrl+pageDown"],
        false,
        "Page down",
    ),
    (
        "tui.editor.deleteCharBackward",
        &["backspace", "shift+backspace"],
        false,
        "Delete character backward",
    ),
    (
        "tui.editor.deleteCharForward",
        &["delete", "shift+delete", "ctrl+d"],
        false,
        "Delete character forward",
    ),
    (
        "tui.editor.deleteWordBackward",
        &["ctrl+w", "alt+backspace"],
        false,
        "Delete word backward",
    ),
    (
        "tui.editor.deleteWordForward",
        &["alt+d", "alt+delete"],
        false,
        "Delete word forward",
    ),
    (
        "tui.editor.deleteToLineStart",
        &["ctrl+u"],
        true,
        "Delete to line start",
    ),
    (
        "tui.editor.deleteToLineEnd",
        &["ctrl+k"],
        true,
        "Delete to line end",
    ),
    ("tui.editor.yank", &["ctrl+y"], true, "Yank"),
    ("tui.editor.yankPop", &["alt+y"], true, "Yank pop"),
    ("tui.editor.undo", &["ctrl+-"], true, "Undo"),
    (
        "tui.input.newLine",
        &["shift+enter", "ctrl+j"],
        false,
        "Insert newline",
    ),
    ("tui.input.submit", &["enter"], true, "Submit input"),
    ("tui.input.tab", &["tab"], true, "Tab / autocomplete"),
    ("tui.input.copy", &["ctrl+c"], true, "Copy selection"),
    ("tui.select.up", &["up"], true, "Move selection up"),
    ("tui.select.down", &["down"], true, "Move selection down"),
    ("tui.select.pageUp", &["pageUp"], true, "Selection page up"),
    (
        "tui.select.pageDown",
        &["pageDown"],
        true,
        "Selection page down",
    ),
    ("tui.select.confirm", &["enter"], true, "Confirm selection"),
    (
        "tui.select.cancel",
        &["escape", "ctrl+c"],
        false,
        "Cancel selection",
    ),
    (
        "tui.altScreen.pageUp",
        &["pageUp"],
        true,
        "Scroll viewport up one page",
    ),
    (
        "tui.altScreen.pageDown",
        &["pageDown"],
        true,
        "Scroll viewport down one page",
    ),
    (
        "tui.altScreen.halfPageUp",
        &[],
        false,
        "Scroll viewport up half a page",
    ),
    (
        "tui.altScreen.halfPageDown",
        &[],
        false,
        "Scroll viewport down half a page",
    ),
    (
        "tui.altScreen.lineUp",
        &[],
        false,
        "Scroll viewport up one line",
    ),
    (
        "tui.altScreen.lineDown",
        &[],
        false,
        "Scroll viewport down one line",
    ),
    (
        "tui.altScreen.previousPrompt",
        &["ctrl+shift+up", "ctrl+up"],
        false,
        "Jump to previous semantic prompt",
    ),
    (
        "tui.altScreen.nextPrompt",
        &["ctrl+shift+down", "ctrl+down"],
        false,
        "Jump to next semantic prompt",
    ),
    (
        "tui.altScreen.search",
        &["ctrl+shift+f"],
        true,
        "Search the primary scroll view",
    ),
    (
        "tui.altScreen.searchNext",
        &["enter", "ctrl+g"],
        false,
        "Select the next search match",
    ),
    (
        "tui.altScreen.searchPrevious",
        &["shift+enter", "ctrl+shift+g"],
        false,
        "Select the previous search match",
    ),
    (
        "tui.altScreen.searchClose",
        &["escape"],
        true,
        "Close transcript search",
    ),
    (
        "tui.altScreen.top",
        &["ctrl+home"],
        true,
        "Scroll viewport to top",
    ),
    (
        "tui.altScreen.bottom",
        &["ctrl+end"],
        true,
        "Scroll viewport to bottom",
    ),
];

pub fn tui_keybindings() -> KeybindingDefinitions {
    let mut definitions = KeybindingDefinitions::new();
    for (id, keys, single, description) in TUI_KEYBINDING_TABLE {
        let default_keys = match (single, keys) {
            (true, [key]) => KeyIds::One((*key).to_string()),
            _ => KeyIds::Many(keys.iter().map(|key| (*key).to_string()).collect()),
        };
        definitions.insert(
            id,
            KeybindingDefinition {
                default_keys,
                description: Some((*description).to_string()),
            },
        );
    }
    definitions
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingConflict {
    pub key: KeyId,
    pub keybindings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct KeybindingsManager {
    definitions: KeybindingDefinitions,
    user_bindings: KeybindingsConfig,
    keys_by_id: Vec<(String, Vec<KeyId>)>,
    conflicts: Vec<KeybindingConflict>,
}

impl KeybindingsManager {
    pub fn new(definitions: KeybindingDefinitions, user_bindings: KeybindingsConfig) -> Self {
        let mut manager = Self {
            definitions,
            user_bindings,
            keys_by_id: Vec::new(),
            conflicts: Vec::new(),
        };
        manager.rebuild();
        manager
    }

    fn rebuild(&mut self) {
        self.keys_by_id.clear();
        self.conflicts.clear();

        let mut user_claims: Vec<(KeyId, Vec<String>)> = Vec::new();
        for (keybinding, keys) in self.user_bindings.iter() {
            if self.definitions.get(keybinding).is_none() {
                continue;
            }
            let Some(keys) = keys else { continue };
            for key in keys.normalized() {
                match user_claims.iter_mut().find(|(claimed, _)| *claimed == key) {
                    Some((_, claimants)) => {
                        if !claimants.iter().any(|claimant| claimant == keybinding) {
                            claimants.push(keybinding.to_string());
                        }
                    }
                    None => user_claims.push((key, vec![keybinding.to_string()])),
                }
            }
        }

        for (key, keybindings) in user_claims {
            if keybindings.len() > 1 {
                self.conflicts.push(KeybindingConflict { key, keybindings });
            }
        }

        for (id, definition) in self.definitions.iter() {
            let keys = match self.user_bindings.get(id) {
                None => definition.default_keys.normalized(),
                Some(user_keys) => user_keys.normalized(),
            };
            self.keys_by_id.push((id.to_string(), keys));
        }
    }

    fn keys(&self, keybinding: &str) -> &[KeyId] {
        self.keys_by_id
            .iter()
            .find(|(id, _)| id == keybinding)
            .map_or(&[], |(_, keys)| keys.as_slice())
    }

    pub fn matches(
        &self,
        keyboard: &mut Keyboard,
        env: TerminalEnvironment<'_>,
        data: &str,
        keybinding: &str,
    ) -> bool {
        self.keys(keybinding)
            .iter()
            .any(|key| keyboard.matches_key(data, key, env))
    }

    pub fn get_keys(&self, keybinding: &str) -> Vec<KeyId> {
        self.keys(keybinding).to_vec()
    }

    pub fn get_definition(&self, keybinding: &str) -> Option<&KeybindingDefinition> {
        self.definitions.get(keybinding)
    }

    pub fn get_conflicts(&self) -> Vec<KeybindingConflict> {
        self.conflicts.clone()
    }

    pub fn set_user_bindings(&mut self, user_bindings: KeybindingsConfig) {
        self.user_bindings = user_bindings;
        self.rebuild();
    }

    pub fn get_user_bindings(&self) -> KeybindingsConfig {
        self.user_bindings.clone()
    }

    pub fn get_resolved_bindings(&self) -> KeybindingsConfig {
        let mut resolved = KeybindingsConfig::new();
        for (id, _) in self.definitions.iter() {
            let keys = self.keys(id);
            let value = match keys {
                [key] => KeyIds::One(key.clone()),
                _ => KeyIds::Many(keys.to_vec()),
            };
            resolved.insert(id, Some(value));
        }
        resolved
    }
}

pub fn get_select_page_index(
    keybindings: &KeybindingsManager,
    keyboard: &mut Keyboard,
    env: TerminalEnvironment<'_>,
    data: &str,
    selected_index: usize,
    item_count: usize,
    page_size: usize,
) -> Option<usize> {
    let backward = if keybindings.matches(keyboard, env, data, "tui.select.pageUp") {
        true
    } else if keybindings.matches(keyboard, env, data, "tui.select.pageDown") {
        false
    } else {
        return None;
    };
    let last = item_count.saturating_sub(1);
    let target = if backward {
        selected_index.saturating_sub(page_size)
    } else {
        selected_index.saturating_add(page_size)
    };
    Some(target.min(last))
}
