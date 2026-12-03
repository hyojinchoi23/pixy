use pixy_tui_os::modes;

#[test]
fn raw_input_mode_has_window_and_virtual_terminal_input_only() {
    assert_eq!(modes::windows_raw_input_mode(), 0x0008 | 0x0200);
}

#[test]
fn virtual_terminal_output_mode_keeps_existing_flags() {
    assert_eq!(
        modes::windows_vt_output_mode(0x0002),
        0x0002 | 0x0001 | 0x0004
    );
}

#[test]
fn window_size_counts_both_edges() {
    assert_eq!(modes::window_size(0, 5, 79, 28), (80.0, 24.0));
}
