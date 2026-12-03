#![forbid(unsafe_code)]

use pixy_tui::terminal_colors::bridge;
use serde_json::Value;

pub fn parse_osc_color_response(data: String) -> Result<Option<Value>, String> {
    bridge::parse_osc_color_response(data)
}

pub fn parse_terminal_color_scheme_report(data: String) -> Result<Option<String>, String> {
    bridge::parse_terminal_color_scheme_report(data)
}
