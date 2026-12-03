use pixy_tui::keybindings::{
    KeyIds, KeybindingConflict, KeybindingsConfig, KeybindingsManager, get_select_page_index,
    tui_keybindings,
};
use pixy_tui::keys::{Keyboard, TerminalEnvironment};

fn defaults() -> KeybindingsManager {
    KeybindingsManager::new(tui_keybindings(), KeybindingsConfig::new())
}

fn with_user(entries: &[(&str, KeyIds)]) -> KeybindingsManager {
    let mut user = KeybindingsConfig::new();
    for (id, keys) in entries {
        user.insert(id, Some(keys.clone()));
    }
    KeybindingsManager::new(tui_keybindings(), user)
}

fn keys(manager: &KeybindingsManager, id: &str) -> Vec<String> {
    manager.get_keys(id)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn matches(manager: &KeybindingsManager, data: &str, id: &str) -> bool {
    manager.matches(
        &mut Keyboard::default(),
        TerminalEnvironment::default(),
        data,
        id,
    )
}

#[test]
fn binds_ctrl_j_as_a_default_newline_alias() {
    let keybindings = defaults();
    assert_eq!(
        keys(&keybindings, "tui.input.newLine"),
        strings(&["shift+enter", "ctrl+j"])
    );
    assert!(matches(&keybindings, "\n", "tui.input.newLine"));
    assert!(matches(&keybindings, "\x1b[106;5u", "tui.input.newLine"));
}

#[test]
fn binds_modified_and_unmodified_editor_viewport_navigation() {
    let keybindings = defaults();
    assert_eq!(
        keys(&keybindings, "tui.editor.cursorLineStart"),
        strings(&["home", "ctrl+a"])
    );
    assert_eq!(
        keys(&keybindings, "tui.editor.cursorLineEnd"),
        strings(&["end", "ctrl+e"])
    );
    assert_eq!(
        keys(&keybindings, "tui.editor.pageUp"),
        strings(&["pageUp", "ctrl+pageUp"])
    );
    assert_eq!(
        keys(&keybindings, "tui.editor.pageDown"),
        strings(&["pageDown", "ctrl+pageDown"])
    );
}

#[test]
fn leaves_dedicated_prompt_history_navigation_unbound_by_default() {
    let keybindings = defaults();
    assert!(keys(&keybindings, "tui.editor.historyPrevious").is_empty());
    assert!(keys(&keybindings, "tui.editor.historyNext").is_empty());
}

#[test]
fn binds_unmodified_terminal_viewport_shortcuts_to_alternate_screen_navigation() {
    let keybindings = defaults();
    let expected: [(&str, &[&str]); 14] = [
        ("tui.altScreen.pageUp", &["pageUp"]),
        ("tui.altScreen.pageDown", &["pageDown"]),
        ("tui.altScreen.halfPageUp", &[]),
        ("tui.altScreen.halfPageDown", &[]),
        ("tui.altScreen.lineUp", &[]),
        ("tui.altScreen.lineDown", &[]),
        (
            "tui.altScreen.previousPrompt",
            &["ctrl+shift+up", "ctrl+up"],
        ),
        (
            "tui.altScreen.nextPrompt",
            &["ctrl+shift+down", "ctrl+down"],
        ),
        ("tui.altScreen.search", &["ctrl+shift+f"]),
        ("tui.altScreen.searchNext", &["enter", "ctrl+g"]),
        (
            "tui.altScreen.searchPrevious",
            &["shift+enter", "ctrl+shift+g"],
        ),
        ("tui.altScreen.searchClose", &["escape"]),
        ("tui.altScreen.top", &["ctrl+home"]),
        ("tui.altScreen.bottom", &["ctrl+end"]),
    ];
    for (id, expected_keys) in expected {
        assert_eq!(keys(&keybindings, id), strings(expected_keys), "{id}");
    }
}

#[test]
fn does_not_evict_selector_confirm_when_input_submit_is_rebound() {
    let keybindings = with_user(&[(
        "tui.input.submit",
        KeyIds::Many(strings(&["enter", "ctrl+enter"])),
    )]);
    assert_eq!(
        keys(&keybindings, "tui.input.submit"),
        strings(&["enter", "ctrl+enter"])
    );
    assert_eq!(
        keys(&keybindings, "tui.select.confirm"),
        strings(&["enter"])
    );
}

#[test]
fn does_not_evict_cursor_bindings_when_another_action_reuses_the_same_key() {
    let keybindings = with_user(&[("tui.select.up", KeyIds::Many(strings(&["up", "ctrl+p"])))]);
    assert_eq!(
        keys(&keybindings, "tui.select.up"),
        strings(&["up", "ctrl+p"])
    );
    assert_eq!(keys(&keybindings, "tui.editor.cursorUp"), strings(&["up"]));
}

#[test]
fn still_reports_direct_user_binding_conflicts_without_evicting_defaults() {
    let keybindings = with_user(&[
        ("tui.input.submit", KeyIds::One("ctrl+x".into())),
        ("tui.select.confirm", KeyIds::One("ctrl+x".into())),
    ]);
    assert_eq!(
        keybindings.get_conflicts(),
        vec![KeybindingConflict {
            key: "ctrl+x".into(),
            keybindings: strings(&["tui.input.submit", "tui.select.confirm"]),
        }]
    );
    assert_eq!(
        keys(&keybindings, "tui.editor.cursorLeft"),
        strings(&["left", "ctrl+b"])
    );
}

#[test]
fn resolved_bindings_collapse_single_keys_and_keep_lists() {
    let resolved = defaults().get_resolved_bindings();
    assert_eq!(
        resolved.get("tui.input.submit"),
        Some(&KeyIds::One("enter".into()))
    );
    assert_eq!(
        resolved.get("tui.editor.cursorLeft"),
        Some(&KeyIds::Many(strings(&["left", "ctrl+b"])))
    );
    assert_eq!(
        resolved.get("tui.editor.historyNext"),
        Some(&KeyIds::Many(Vec::new()))
    );
}

#[test]
fn page_index_moves_by_page_size_and_clamps_to_the_list() {
    let keybindings = defaults();
    let mut keyboard = Keyboard::default();
    let env = TerminalEnvironment::default();
    let mut page = |data: &str, selected: usize, count: usize, size: usize| {
        get_select_page_index(
            &keybindings,
            &mut keyboard,
            env,
            data,
            selected,
            count,
            size,
        )
    };
    assert_eq!(page("\x1b[6~", 3, 20, 5), Some(8));
    assert_eq!(page("\x1b[6~", 18, 20, 5), Some(19));
    assert_eq!(page("\x1b[5~", 3, 20, 5), Some(0));
    assert_eq!(page("\x1b[5~", 12, 20, 5), Some(7));
    assert_eq!(page("\x1b[6~", 0, 0, 5), Some(0));
    assert_eq!(page("a", 3, 20, 5), None);
}
