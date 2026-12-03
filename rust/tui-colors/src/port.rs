#![forbid(unsafe_code)]

use pixy_tui::colors::bridge;
use serde_json::Value;

pub fn indexed_color(index: f64) -> Result<Value, String> {
    bridge::indexed_color(index)
}

pub fn rgb_color(
    red: serde_json::Value,
    green: serde_json::Value,
    blue: serde_json::Value,
) -> Result<Value, String> {
    bridge::rgb_color(red, green, blue)
}

pub fn oklch_color(l: f64, c: f64, h: f64) -> Result<Value, String> {
    bridge::oklch_color(l, c, h)
}

pub fn okhsl_color(h: f64, s: f64, l: f64) -> Result<Value, String> {
    bridge::okhsl_color(h, s, l)
}

pub fn color_to_okhsl(color: Value) -> Result<Value, String> {
    bridge::color_to_okhsl(color)
}

pub fn parse_color(value: Value) -> Result<Value, String> {
    bridge::parse_color(value)
}

pub fn color_to_rgb(color: Value) -> Result<bridge::RgbResponse, String> {
    bridge::color_to_rgb(color)
}

pub fn color_to_oklch(color: Value) -> Result<Value, String> {
    bridge::color_to_oklch(color)
}

pub fn color_to_hex(color: Value) -> Result<String, String> {
    bridge::color_to_hex(color)
}

pub fn mix_colors(
    first: Value,
    second: Value,
    amount: f64,
    space: Option<String>,
) -> Result<Value, String> {
    bridge::mix_colors(first, second, amount, space.as_deref())
}

pub fn foreground_ansi(color: Value, mode: String) -> Result<String, String> {
    bridge::foreground_ansi(color, &mode)
}

pub fn background_ansi(color: Value, mode: String) -> Result<String, String> {
    bridge::background_ansi(color, &mode)
}

pub fn style_text(text: String, options: Value, mode: String) -> Result<String, String> {
    bridge::style_text(&text, options, &mode)
}

pub fn style_text_with_ansi(
    text: String,
    fg_ansi: Option<String>,
    bg_ansi: Option<String>,
    options: Value,
) -> Result<String, String> {
    bridge::style_text_with_ansi(&text, fg_ansi.as_deref(), bg_ansi.as_deref(), options)
}
