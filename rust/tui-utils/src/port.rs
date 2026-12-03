#![forbid(unsafe_code)]

use pixy_tui::utils;
use serde_json::{Value, json};

pub fn visible_width(text: String) -> Result<f64, String> {
    Ok(utils::visible_width(&text))
}

pub fn strip_terminal_sequences(text: String) -> Result<String, String> {
    Ok(utils::strip_terminal_sequences(&text).into_owned())
}

pub fn replace_control_characters(text: String) -> Result<String, String> {
    Ok(utils::replace_control_characters(&text))
}

pub fn get_grapheme_cell_range(line: String, column: f64) -> Result<Option<Value>, String> {
    Ok(utils::get_grapheme_cell_range(&line, column)
        .map(|range| json!({ "start": range.start, "end": range.end })))
}

pub fn get_osc8_link_at_column(line: String, column: f64) -> Result<Option<String>, String> {
    Ok(utils::get_osc8_link_at_column(&line, column).map(str::to_owned))
}

pub fn normalize_terminal_output(text: String) -> Result<String, String> {
    Ok(utils::normalize_terminal_output(&text).into_owned())
}

pub fn extract_ansi_code(text: String, pos: f64) -> Result<Option<Value>, String> {
    Ok(utils::extract_ansi_code(&text, pos)
        .map(|code| json!({ "code": code.code, "length": code.length })))
}

pub fn get_active_background_ansi(text: String) -> Result<String, String> {
    Ok(utils::get_active_background_ansi(&text))
}

pub fn wrap_text_with_ansi(text: String, width: f64) -> Result<Vec<String>, String> {
    Ok(utils::wrap_text_with_ansi(&text, width))
}

pub fn is_whitespace_char(text: String) -> Result<bool, String> {
    Ok(utils::is_whitespace_char(&text))
}

pub fn is_punctuation_char(text: String) -> Result<bool, String> {
    Ok(utils::is_punctuation_char(&text))
}

pub fn truncate_to_width(
    text: String,
    max_width: f64,
    ellipsis: Option<String>,
    pad: Option<bool>,
) -> Result<String, String> {
    utils::truncate_to_width(
        &text,
        max_width,
        ellipsis.as_deref().unwrap_or("..."),
        pad.unwrap_or(false),
    )
}

pub fn slice_by_column(
    line: String,
    start_col: f64,
    length: f64,
    strict: Option<bool>,
) -> Result<String, String> {
    Ok(utils::slice_by_column(
        &line,
        start_col,
        length,
        strict.unwrap_or(false),
    ))
}

pub fn slice_with_width(
    line: String,
    start_col: f64,
    length: f64,
    strict: Option<bool>,
) -> Result<Value, String> {
    let result = utils::slice_with_width(&line, start_col, length, strict.unwrap_or(false));
    Ok(json!({ "text": result.text, "width": result.width }))
}

pub fn extract_segments(
    line: String,
    before_end: f64,
    after_start: f64,
    after_len: f64,
    strict_after: Option<bool>,
) -> Result<Value, String> {
    let result = utils::extract_segments(
        &line,
        before_end,
        after_start,
        after_len,
        strict_after.unwrap_or(false),
    );
    Ok(json!({
        "before": result.before,
        "beforeWidth": result.before_width,
        "after": result.after,
        "afterWidth": result.after_width,
    }))
}
