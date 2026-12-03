use pixy_tui::components::editor::Cursor;
use pixy_tui::keybindings::{KeyIds, KeybindingsConfig};
use pixy_tui::tui::Component;

use crate::editor_support::*;

#[test]
fn browses_history_directly_without_first_moving_the_cursor() {
    let rig = Rig::new(80.0, 24.0);
    let mut config = KeybindingsConfig::new();
    config.insert(
        "tui.editor.historyPrevious",
        Some(KeyIds::One("ctrl+p".into())),
    );
    config.insert("tui.editor.historyNext", Some(KeyIds::One("ctrl+n".into())));
    rig.set_keybindings(config);
    let mut editor = rig.editor();
    editor.add_to_history("older prompt");
    editor.add_to_history("newer\nmultiline prompt");
    editor.set_text("draft");
    editor.handle_input("\x1b[D");
    editor.handle_input("\x1b[D");

    editor.handle_input("\x10");
    assert_eq!(editor.get_text(), "newer\nmultiline prompt");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 0 });

    editor.handle_input("\x10");
    assert_eq!(editor.get_text(), "older prompt");

    editor.handle_input("\x0e");
    assert_eq!(editor.get_text(), "newer\nmultiline prompt");
    assert_eq!(editor.get_cursor(), Cursor { line: 1, col: 16 });

    editor.handle_input("\x0e");
    assert_eq!(editor.get_text(), "draft");
    assert_eq!(editor.get_cursor(), Cursor { line: 0, col: 3 });
}
