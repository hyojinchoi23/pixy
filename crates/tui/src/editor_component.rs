//! Interface for custom editor components.

use std::rc::Rc;

use crate::autocomplete::AutocompleteProvider;
use crate::tui::Component;

pub type EditorTextCallback = Box<dyn FnMut(&str)>;
pub type BorderColor = Rc<dyn Fn(&str) -> String>;

/// Lets extensions provide their own editor while staying compatible with the core application.
/// Methods with a default body are the original's optional members and do nothing unless overridden.
pub trait EditorComponent: Component {
    fn get_text(&self) -> String;

    fn set_text(&mut self, text: &str);

    fn set_on_submit(&mut self, callback: Option<EditorTextCallback>);

    fn set_on_change(&mut self, callback: Option<EditorTextCallback>);

    fn add_to_history(&mut self, _text: &str) {}

    fn insert_text_at_cursor(&mut self, _text: &str) {}

    /// Text with any markers expanded, such as paste markers. Falls back to `get_text`.
    fn get_expanded_text(&self) -> String {
        self.get_text()
    }

    fn set_autocomplete_provider(&mut self, _provider: Rc<dyn AutocompleteProvider>) {}

    fn set_border_color(&mut self, _border_color: BorderColor) {}

    fn set_padding_x(&mut self, _padding: i64) {}

    fn set_autocomplete_max_visible(&mut self, _max_visible: i64) {}
}
