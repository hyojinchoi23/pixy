use std::cell::RefCell;
use std::rc::Rc;

use super::text::{first_unit, len16};
use super::{Editor, JumpMode};
use crate::keybindings::KeybindingsManager;
use crate::keys::{Keyboard, TerminalEnvironment, decode_printable_key};
use crate::tui::Component;

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

struct Keys {
    keybindings: Rc<RefCell<KeybindingsManager>>,
    keyboard: Keyboard,
    wt_session: Option<String>,
    ssh_connection: Option<String>,
    ssh_client: Option<String>,
    ssh_tty: Option<String>,
}

impl Keys {
    fn matches(&mut self, data: &str, keybinding: &str) -> bool {
        let env = TerminalEnvironment {
            wt_session: self.wt_session.as_deref(),
            ssh_connection: self.ssh_connection.as_deref(),
            ssh_client: self.ssh_client.as_deref(),
            ssh_tty: self.ssh_tty.as_deref(),
        };
        self.keybindings
            .borrow()
            .matches(&mut self.keyboard, env, data, keybinding)
    }

    fn matches_key(&mut self, data: &str, key_id: &str) -> bool {
        let env = TerminalEnvironment {
            wt_session: self.wt_session.as_deref(),
            ssh_connection: self.ssh_connection.as_deref(),
            ssh_client: self.ssh_client.as_deref(),
            ssh_tty: self.ssh_tty.as_deref(),
        };
        self.keyboard.matches_key(data, key_id, env)
    }

    fn keys_of(&self, keybinding: &str) -> Vec<String> {
        self.keybindings.borrow().get_keys(keybinding)
    }
}

impl Editor {
    fn keys(&mut self) -> Keys {
        let kitty = self.ctx.terminal.borrow().kitty_protocol_active();
        self.keyboard.set_kitty_protocol_active(kitty);
        let host = &self.ctx.env.host;
        Keys {
            keybindings: Rc::clone(&self.ctx.keybindings),
            keyboard: self.keyboard,
            wt_session: host.env("WT_SESSION"),
            ssh_connection: host.env("SSH_CONNECTION"),
            ssh_client: host.env("SSH_CLIENT"),
            ssh_tty: host.env("SSH_TTY"),
        }
    }

    pub(super) fn input(&mut self, data: &str) {
        let mut keys = self.keys();
        let mut data = data.to_string();

        if let Some(mode) = self.jump_mode {
            if keys.matches(&data, "tui.editor.jumpForward")
                || keys.matches(&data, "tui.editor.jumpBackward")
            {
                self.jump_mode = None;
                return;
            }
            let printable = match decode_printable_key(&data) {
                Some(character) => Some(character.to_string()),
                None => first_unit(&data)
                    .is_some_and(|unit| unit >= 32)
                    .then(|| data.clone()),
            };
            if let Some(printable) = printable {
                self.jump_mode = None;
                self.jump_to_char(&printable, mode);
                return;
            }
            self.jump_mode = None;
        }

        if data.contains(PASTE_START) {
            self.is_in_paste = true;
            self.paste_buffer.clear();
            data = data.replacen(PASTE_START, "", 1);
        }

        if self.is_in_paste {
            self.paste_buffer.push_str(&data);
            if let Some(end) = self.paste_buffer.find(PASTE_END) {
                let paste_content = self.paste_buffer[..end].to_string();
                if !paste_content.is_empty() {
                    self.handle_paste(&paste_content);
                }
                self.is_in_paste = false;
                let remaining = self.paste_buffer[end + PASTE_END.len()..].to_string();
                self.paste_buffer.clear();
                if !remaining.is_empty() {
                    self.input(&remaining);
                }
            }
            return;
        }

        if keys.matches(&data, "tui.input.copy") {
            return;
        }

        if keys.matches(&data, "tui.editor.undo") {
            self.undo();
            return;
        }

        if self.autocomplete_state.is_some() && self.autocomplete_list.is_some() {
            if keys.matches(&data, "tui.select.cancel") {
                self.cancel_autocomplete();
                return;
            }

            if keys.matches(&data, "tui.select.up")
                || keys.matches(&data, "tui.select.down")
                || keys.matches(&data, "tui.select.pageUp")
                || keys.matches(&data, "tui.select.pageDown")
            {
                let kitty = self.ctx.terminal.borrow().kitty_protocol_active();
                self.list_keyboard
                    .borrow_mut()
                    .set_kitty_protocol_active(kitty);
                if let Some(list) = self.autocomplete_list.as_mut() {
                    list.handle_input(&data);
                }
                return;
            }

            if keys.matches(&data, "tui.input.tab") {
                if self.apply_selected_completion() {
                    self.emit_change();
                }
                return;
            }

            if keys.matches(&data, "tui.select.confirm")
                && self.confirm_autocomplete() == super::completion::Confirmation::Applied
            {
                return;
            }
        }

        if keys.matches(&data, "tui.input.tab") && self.autocomplete_state.is_none() {
            self.handle_tab_completion();
            return;
        }

        if keys.matches(&data, "tui.editor.deleteToLineEnd") {
            self.delete_to_end_of_line();
            return;
        }
        if keys.matches(&data, "tui.editor.deleteToLineStart") {
            self.delete_to_start_of_line();
            return;
        }
        if keys.matches(&data, "tui.editor.deleteWordBackward") {
            self.delete_word_backwards();
            return;
        }
        if keys.matches(&data, "tui.editor.deleteWordForward") {
            self.delete_word_forward();
            return;
        }
        if keys.matches(&data, "tui.editor.deleteCharBackward") {
            self.handle_backspace();
            return;
        }
        if keys.matches(&data, "tui.editor.deleteCharForward") {
            self.handle_forward_delete();
            return;
        }

        if keys.matches(&data, "tui.editor.yank") {
            self.yank();
            return;
        }
        if keys.matches(&data, "tui.editor.yankPop") {
            self.yank_pop();
            return;
        }

        if keys.matches(&data, "tui.editor.historyPrevious") {
            self.cancel_autocomplete();
            self.navigate_history(-1);
            return;
        }
        if keys.matches(&data, "tui.editor.historyNext") {
            self.cancel_autocomplete();
            self.navigate_history(1);
            return;
        }

        if keys.matches(&data, "tui.editor.cursorLineStart") {
            self.move_to_line_start();
            return;
        }
        if keys.matches(&data, "tui.editor.cursorLineEnd") {
            self.move_to_line_end();
            return;
        }
        if keys.matches(&data, "tui.editor.cursorWordLeft") {
            self.move_word_backwards();
            return;
        }
        if keys.matches(&data, "tui.editor.cursorWordRight") {
            self.move_word_forwards();
            return;
        }

        let data_len = len16(&data);
        if keys.matches(&data, "tui.input.newLine")
            || (first_unit(&data) == Some(10) && data_len > 1)
            || data == "\x1b\r"
            || data == "\x1b[13;2~"
            || (data_len > 1 && data.contains('\x1b') && data.contains('\r'))
            || data == "\n"
        {
            if self.should_submit_on_backslash_enter(&data, &mut keys) {
                self.handle_backspace();
                self.submit_value();
                return;
            }
            self.add_new_line();
            return;
        }

        if keys.matches(&data, "tui.input.submit") {
            if self.disable_submit {
                return;
            }
            if self.backslash_before_cursor() {
                self.handle_backspace();
                self.add_new_line();
                return;
            }
            self.submit_value();
            return;
        }

        if keys.matches(&data, "tui.editor.cursorUp") {
            if self.is_on_first_visual_line()
                && (self.is_editor_empty() || self.history_index > -1 || self.state.cursor_col == 0)
            {
                self.navigate_history(-1);
            } else if self.is_on_first_visual_line() {
                self.move_to_line_start();
            } else {
                self.move_cursor(-1, 0);
            }
            return;
        }
        if keys.matches(&data, "tui.editor.cursorDown") {
            if self.history_index > -1 && self.is_on_last_visual_line() {
                self.navigate_history(1);
            } else if self.is_on_last_visual_line() {
                self.move_to_line_end();
            } else {
                self.move_cursor(1, 0);
            }
            return;
        }
        if keys.matches(&data, "tui.editor.cursorRight") {
            self.move_cursor(0, 1);
            return;
        }
        if keys.matches(&data, "tui.editor.cursorLeft") {
            self.move_cursor(0, -1);
            return;
        }

        if keys.matches(&data, "tui.editor.pageUp") {
            self.page_scroll(-1);
            return;
        }
        if keys.matches(&data, "tui.editor.pageDown") {
            self.page_scroll(1);
            return;
        }

        if keys.matches(&data, "tui.editor.jumpForward") {
            self.jump_mode = Some(JumpMode::Forward);
            return;
        }
        if keys.matches(&data, "tui.editor.jumpBackward") {
            self.jump_mode = Some(JumpMode::Backward);
            return;
        }

        if keys.matches_key(&data, "shift+space") {
            self.insert_character(" ");
            return;
        }

        if let Some(printable) = decode_printable_key(&data) {
            self.insert_character(&printable.to_string());
            return;
        }

        if first_unit(&data).is_some_and(|unit| unit >= 32) {
            self.insert_character(&data);
        }
    }

    fn backslash_before_cursor(&self) -> bool {
        self.state.cursor_col > 0
            && super::text::slice16(
                self.current_line(),
                self.state.cursor_col - 1,
                self.state.cursor_col,
            ) == "\\"
    }

    fn should_submit_on_backslash_enter(&self, data: &str, keys: &mut Keys) -> bool {
        if self.disable_submit {
            return false;
        }
        if !keys.matches_key(data, "enter") {
            return false;
        }
        let submit_keys = keys.keys_of("tui.input.submit");
        let has_shift_enter = submit_keys
            .iter()
            .any(|key| key == "shift+enter" || key == "shift+return");
        if !has_shift_enter {
            return false;
        }
        self.backslash_before_cursor()
    }
}
