//! Keybinding lookups for components. The original reads a process-wide keybindings manager and
//! kitty-protocol flag; here the owner of the session hands components one shared context.

use std::cell::RefCell;
use std::rc::Rc;

use crate::keybindings::KeybindingsManager;
use crate::keys::{Keyboard, TerminalEnvironment};
use crate::terminal_host::TerminalHost;

pub struct KeyContext {
    keybindings: Rc<RefCell<KeybindingsManager>>,
    keyboard: Rc<RefCell<Keyboard>>,
    host: Rc<dyn TerminalHost>,
}

pub type SharedKeyContext = Rc<KeyContext>;

impl KeyContext {
    pub fn new(
        keybindings: Rc<RefCell<KeybindingsManager>>,
        keyboard: Rc<RefCell<Keyboard>>,
        host: Rc<dyn TerminalHost>,
    ) -> Self {
        Self {
            keybindings,
            keyboard,
            host,
        }
    }

    pub fn keybindings(&self) -> Rc<RefCell<KeybindingsManager>> {
        Rc::clone(&self.keybindings)
    }

    pub fn keyboard(&self) -> Rc<RefCell<Keyboard>> {
        Rc::clone(&self.keyboard)
    }

    pub fn matches(&self, data: &str, keybinding: &str) -> bool {
        let wt_session = self.host.env("WT_SESSION");
        let ssh_connection = self.host.env("SSH_CONNECTION");
        let ssh_client = self.host.env("SSH_CLIENT");
        let ssh_tty = self.host.env("SSH_TTY");
        let env = TerminalEnvironment {
            wt_session: wt_session.as_deref(),
            ssh_connection: ssh_connection.as_deref(),
            ssh_client: ssh_client.as_deref(),
            ssh_tty: ssh_tty.as_deref(),
        };
        self.keybindings
            .borrow()
            .matches(&mut self.keyboard.borrow_mut(), env, data, keybinding)
    }

    pub fn get_keys(&self, keybinding: &str) -> Vec<String> {
        self.keybindings.borrow().get_keys(keybinding)
    }

    /// Target index of a page-up or page-down key, clamped to the list, or `None` for other keys.
    pub fn select_page_index(
        &self,
        data: &str,
        selected_index: i64,
        item_count: i64,
        page_size: i64,
    ) -> Option<i64> {
        let direction = if self.matches(data, "tui.select.pageUp") {
            -1
        } else if self.matches(data, "tui.select.pageDown") {
            1
        } else {
            return None;
        };
        Some(
            (item_count - 1)
                .min(selected_index + direction * page_size)
                .max(0),
        )
    }
}
