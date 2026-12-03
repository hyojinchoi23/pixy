pub const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
pub const ENABLE_WINDOW_INPUT: u32 = 0x0008;
pub const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;

/// Console input mode for raw input: no echo, no line editing, no Ctrl+C processing, window size
/// events delivered, and keys reported as virtual terminal sequences.
pub const fn windows_raw_input_mode() -> u32 {
    ENABLE_WINDOW_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT
}

/// Console output mode that lets the terminal interpret escape sequences.
pub const fn windows_vt_output_mode(current: u32) -> u32 {
    current | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
}

/// Window size from a console screen buffer window rectangle, which is inclusive on both ends.
pub fn window_size(left: i32, top: i32, right: i32, bottom: i32) -> (f64, f64) {
    (f64::from(right - left + 1), f64::from(bottom - top + 1))
}
