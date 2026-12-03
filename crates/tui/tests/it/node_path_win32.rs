use pixy_tui::node_path::join_win32;

#[test]
fn keeps_unc_share_roots() {
    assert_eq!(
        join_win32(&["\\\\server\\share\\dir", "..", "native.node"]),
        "\\\\server\\share\\native.node"
    );
    assert_eq!(
        join_win32(&["\\\\server\\share", "..", "..", "x"]),
        "\\\\server\\share\\x"
    );
}

#[test]
fn keeps_drive_roots() {
    assert_eq!(join_win32(&["C:\\", "..", "..", "x"]), "C:\\x");
    assert_eq!(join_win32(&["C:\\app\\bin", "..", "lib"]), "C:\\app\\lib");
    assert_eq!(join_win32(&["C:app", "..", ".."]), "C:..");
    assert_eq!(join_win32(&["a/b", "..", "c"]), "a\\c");
}
