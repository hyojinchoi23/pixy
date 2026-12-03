use std::rc::Rc;

use regress::Regex;

use super::text::len16;
use super::{ActiveAutocomplete, AutocompleteMode, Editor, PendingAutocomplete, best_match_index};
use crate::autocomplete::{
    AbortController, AutocompleteItem, AutocompleteProvider, AutocompleteSuggestions,
    SuggestionOptions, SuggestionRequest,
};
use crate::components::select_list::{SelectItem, SelectList, SelectListLayoutOptions};
use crate::utils::{
    AUTOCOMPLETE_BOUNDARY_PATTERN, AUTOCOMPLETE_SEPARATOR_PATTERN, is_whitespace_char,
};

const ATTACHMENT_AUTOCOMPLETE_DEBOUNCE_MS: f64 = 20.0;

fn slash_command_layout() -> SelectListLayoutOptions {
    SelectListLayoutOptions {
        min_primary_column_width: Some(12),
        max_primary_column_width: Some(32),
        truncate_primary: None,
    }
}

pub(super) fn selected_to_item(item: &SelectItem) -> AutocompleteItem {
    AutocompleteItem {
        value: item.value.clone(),
        label: item.label.clone(),
        description: item.description.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirmation {
    None,
    Applied,
    Submit,
}

fn escape_character_class(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        if matches!(
            character,
            '\\' | '^'
                | '$'
                | '.'
                | '*'
                | '+'
                | '?'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '|'
                | '-'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn token_start() -> String {
    format!("{AUTOCOMPLETE_BOUNDARY_PATTERN}[([{{<`]*")
}

fn unquoted_suffix() -> String {
    format!("(?:(?!{AUTOCOMPLETE_SEPARATOR_PATTERN}).)*")
}

fn build_trigger_pattern(trigger_characters: &[String]) -> Option<Regex> {
    let class: String = trigger_characters
        .iter()
        .map(|character| escape_character_class(character))
        .collect();
    let pattern = format!(
        "{}(?:@\"[^\"]*|[{class}]{})$",
        token_start(),
        unquoted_suffix()
    );
    Regex::with_flags(&pattern, "u").ok()
}

fn build_debounce_pattern(trigger_characters: &[String]) -> Option<Regex> {
    let class: String = trigger_characters
        .iter()
        .filter(|character| character.as_str() != "@")
        .map(|character| escape_character_class(character))
        .collect();
    let suffix = unquoted_suffix();
    let pattern = format!(
        "{}(?:@(?:\"[^\"]*|{suffix})|[{class}]{suffix})$",
        token_start()
    );
    Regex::with_flags(&pattern, "u").ok()
}

impl Editor {
    pub fn set_autocomplete_provider(&mut self, provider: Rc<dyn AutocompleteProvider>) {
        self.cancel_autocomplete();
        let triggers = provider.trigger_characters().to_vec();
        self.autocomplete_provider = Some(provider);
        let mut next: Vec<String> = super::DEFAULT_AUTOCOMPLETE_TRIGGER_CHARACTERS
            .iter()
            .map(|character| (*character).to_string())
            .collect();
        for character in triggers {
            if len16(&character) != 1
                || character == "/"
                || is_whitespace_char(&character)
                || next.contains(&character)
            {
                continue;
            }
            next.push(character);
        }
        self.apply_trigger_characters(next);
    }

    pub(super) fn apply_trigger_characters(&mut self, characters: Vec<String>) {
        self.autocomplete_trigger_pattern = build_trigger_pattern(&characters);
        self.autocomplete_debounce_pattern = build_debounce_pattern(&characters);
        self.autocomplete_trigger_characters = characters;
    }

    pub(super) fn matches_trigger_pattern(&self, text: &str) -> bool {
        self.autocomplete_trigger_pattern
            .as_ref()
            .is_some_and(|pattern| pattern.find(text).is_some())
    }

    fn autocomplete_debounce_ms(&self, force: bool, explicit_tab: bool) -> f64 {
        if explicit_tab || force {
            return 0.0;
        }
        let before_cursor = self.text_before_cursor();
        let debounced = self
            .autocomplete_debounce_pattern
            .as_ref()
            .is_some_and(|pattern| pattern.find(&before_cursor).is_some());
        if debounced {
            ATTACHMENT_AUTOCOMPLETE_DEBOUNCE_MS
        } else {
            0.0
        }
    }

    pub(super) fn try_trigger_autocomplete(&mut self, explicit_tab: bool) {
        self.request_autocomplete(false, explicit_tab);
    }

    pub(super) fn handle_tab_completion(&mut self) {
        if self.autocomplete_provider.is_none() {
            return;
        }
        let before_cursor = self.text_before_cursor();
        if self.is_in_slash_command_name_context(&before_cursor) {
            self.request_autocomplete(false, true);
        } else {
            self.request_autocomplete(true, true);
        }
    }

    fn request_autocomplete(&mut self, force: bool, explicit_tab: bool) {
        let Some(provider) = self.autocomplete_provider.clone() else {
            return;
        };

        if force {
            let should_trigger = provider
                .should_trigger_file_completion(
                    &self.state.lines,
                    self.state.cursor_line,
                    self.state.cursor_col,
                )
                .unwrap_or(true);
            if !should_trigger {
                return;
            }
        }

        self.cancel_autocomplete_request();

        let debounce_ms = self.autocomplete_debounce_ms(force, explicit_tab);
        if debounce_ms > 0.0 {
            self.pending_autocomplete = Some(PendingAutocomplete {
                due: (self.ctx.clock)() + debounce_ms,
                force,
                explicit_tab,
            });
            return;
        }

        self.run_autocomplete_request(force, explicit_tab);
    }

    pub(super) fn run_autocomplete_request(&mut self, force: bool, explicit_tab: bool) {
        let Some(provider) = self.autocomplete_provider.clone() else {
            return;
        };

        let controller = AbortController::new();
        let request = provider.request_suggestions(
            &self.state.lines,
            self.state.cursor_line,
            self.state.cursor_col,
            &SuggestionOptions {
                signal: controller.signal(),
                force,
            },
        );

        match request {
            SuggestionRequest::Ready(suggestions) => {
                self.finish_autocomplete_request(provider, suggestions, force, explicit_tab);
            }
            SuggestionRequest::Pending(pending) => {
                self.active_autocomplete = Some(ActiveAutocomplete {
                    controller,
                    pending,
                    force,
                    explicit_tab,
                    lines: self.state.lines.clone(),
                    cursor_line: self.state.cursor_line,
                    cursor_col: self.state.cursor_col,
                });
            }
        }
    }

    pub(super) fn poll_active_autocomplete(&mut self) {
        let Some(mut active) = self.active_autocomplete.take() else {
            return;
        };
        let Some(suggestions) = active.pending.poll() else {
            self.active_autocomplete = Some(active);
            return;
        };
        let current = !active.controller.signal().aborted()
            && active.lines == self.state.lines
            && active.cursor_line == self.state.cursor_line
            && active.cursor_col == self.state.cursor_col;
        if !current {
            return;
        }
        let Some(provider) = self.autocomplete_provider.clone() else {
            return;
        };
        self.finish_autocomplete_request(provider, suggestions, active.force, active.explicit_tab);
    }

    fn finish_autocomplete_request(
        &mut self,
        provider: Rc<dyn AutocompleteProvider>,
        suggestions: Option<AutocompleteSuggestions>,
        force: bool,
        explicit_tab: bool,
    ) {
        let Some(suggestions) = suggestions.filter(|found| !found.items.is_empty()) else {
            self.cancel_autocomplete();
            self.ctx.handle.request_render(false);
            return;
        };

        if force && explicit_tab && suggestions.items.len() == 1 {
            self.push_undo_snapshot();
            self.last_action = None;
            let result = provider.apply_completion(
                &self.state.lines,
                self.state.cursor_line,
                self.state.cursor_col,
                &suggestions.items[0],
                &suggestions.prefix,
            );
            self.state.lines = result.lines;
            self.state.cursor_line = result.cursor_line;
            self.set_cursor_col(result.cursor_col);
            self.emit_change();
            self.ctx.handle.request_render(false);
            return;
        }

        self.apply_autocomplete_suggestions(
            suggestions,
            if force {
                AutocompleteMode::Force
            } else {
                AutocompleteMode::Regular
            },
        );
        self.ctx.handle.request_render(false);
    }

    fn apply_autocomplete_suggestions(
        &mut self,
        suggestions: AutocompleteSuggestions,
        mode: AutocompleteMode,
    ) {
        let best = best_match_index(&suggestions.items, &suggestions.prefix);
        let layout = if suggestions.prefix.starts_with('/') {
            slash_command_layout()
        } else {
            SelectListLayoutOptions::default()
        };
        let items = suggestions
            .items
            .into_iter()
            .map(|item| SelectItem {
                value: item.value,
                label: item.label,
                description: item.description,
            })
            .collect();
        let mut list = SelectList::new(
            Rc::clone(&self.list_keys),
            items,
            self.autocomplete_max_visible as i64,
            self.theme.select_list.clone(),
            layout,
        );
        let selection = Rc::clone(&self.autocomplete_selection);
        list.on_select = Some(Box::new(move |selected| {
            *selection.borrow_mut() = Some(selected.clone());
        }));
        if let Some(index) = best {
            list.set_selected_index(index as i64);
        }
        self.autocomplete_prefix = suggestions.prefix;
        self.autocomplete_list = Some(list);
        self.autocomplete_state = Some(mode);
    }

    pub(super) fn cancel_autocomplete_request(&mut self) {
        self.pending_autocomplete = None;
        if let Some(active) = self.active_autocomplete.take() {
            active.controller.abort();
        }
    }

    fn clear_autocomplete_ui(&mut self) {
        self.autocomplete_state = None;
        self.autocomplete_list = None;
        self.autocomplete_prefix.clear();
    }

    pub(super) fn cancel_autocomplete(&mut self) {
        self.cancel_autocomplete_request();
        self.clear_autocomplete_ui();
    }

    pub(super) fn confirm_autocomplete(&mut self) -> Confirmation {
        let before_cursor = self.text_before_cursor();
        let submits_command = self.autocomplete_prefix.starts_with('/')
            && self.is_in_slash_command_name_context(&before_cursor);
        if !self.apply_selected_completion() {
            return Confirmation::None;
        }
        if submits_command {
            return Confirmation::Submit;
        }
        self.emit_change();
        Confirmation::Applied
    }

    pub(super) fn apply_selected_completion(&mut self) -> bool {
        if self.autocomplete_state.is_none() || self.autocomplete_provider.is_none() {
            return false;
        }
        let Some(selected) = self
            .autocomplete_list
            .as_ref()
            .and_then(|list| list.get_selected_item())
        else {
            return false;
        };
        self.apply_completion_item(&selected_to_item(&selected))
    }

    pub(super) fn apply_completion_item(&mut self, item: &AutocompleteItem) -> bool {
        let Some(provider) = self.autocomplete_provider.clone() else {
            return false;
        };
        self.push_undo_snapshot();
        self.last_action = None;
        let result = provider.apply_completion(
            &self.state.lines,
            self.state.cursor_line,
            self.state.cursor_col,
            item,
            &self.autocomplete_prefix,
        );
        self.state.lines = result.lines;
        self.state.cursor_line = result.cursor_line;
        self.set_cursor_col(result.cursor_col);
        self.cancel_autocomplete();
        true
    }

    pub(super) fn update_autocomplete(&mut self) {
        let Some(mode) = self.autocomplete_state else {
            return;
        };
        if self.autocomplete_provider.is_none() {
            return;
        }
        self.request_autocomplete(mode == AutocompleteMode::Force, false);
    }
}
