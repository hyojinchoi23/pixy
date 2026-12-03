//! Shared truncation utilities for tool outputs.
//!
//! Truncation is based on two independent limits, whichever is hit first wins: a line limit (default 2000
//! lines) and a byte limit (default 50KB). Complete lines only, except the bash tail truncation edge case.

use std::collections::VecDeque;

use serde::Serialize;

pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
pub const GREP_MAX_LINE_LENGTH: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TruncatedBy {
    Lines,
    Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TruncationResult {
    pub content: String,
    pub truncated: bool,
    pub truncated_by: Option<TruncatedBy>,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub output_lines: usize,
    pub output_bytes: usize,
    pub last_line_partial: bool,
    pub first_line_exceeds_limit: bool,
    pub max_lines: usize,
    pub max_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TruncationOptions {
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
}

fn split_lines_for_counting(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn is_blank_line(line: &str) -> bool {
    crate::utils::text::trim_js(line).is_empty()
}

/// Format bytes as human-readable size.
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{}KB", to_fixed_1(bytes as f64 / 1024.0))
    } else {
        format!("{}MB", to_fixed_1(bytes as f64 / (1024.0 * 1024.0)))
    }
}

fn to_fixed_1(value: f64) -> String {
    format!("{:.1}", (value * 10.0 + 0.5).floor() / 10.0)
}

fn untruncated(
    content: &str,
    total_lines: usize,
    total_bytes: usize,
    max_lines: usize,
    max_bytes: usize,
) -> TruncationResult {
    TruncationResult {
        content: content.to_owned(),
        truncated: false,
        truncated_by: None,
        total_lines,
        total_bytes,
        output_lines: total_lines,
        output_bytes: total_bytes,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// Truncate content from the head (keep the first N lines/bytes). Suitable for file reads.
///
/// Never returns partial lines. If the first line exceeds the byte limit, returns empty content with
/// `first_line_exceeds_limit` set.
pub fn truncate_head(content: &str, options: TruncationOptions) -> TruncationResult {
    let max_lines = options.max_lines.unwrap_or(DEFAULT_MAX_LINES);
    let max_bytes = options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);

    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return untruncated(content, total_lines, total_bytes, max_lines, max_bytes);
    }

    let first_line_bytes = lines.first().map_or(0, |line| line.len());
    if first_line_bytes > max_bytes {
        return TruncationResult {
            content: String::new(),
            truncated: true,
            truncated_by: Some(TruncatedBy::Bytes),
            total_lines,
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
            max_lines,
            max_bytes,
        };
    }

    let mut output_lines: Vec<&str> = Vec::new();
    let mut output_bytes_count = 0usize;
    let mut truncated_by = TruncatedBy::Lines;

    for (index, line) in lines.iter().enumerate() {
        if index >= max_lines {
            break;
        }
        let line_bytes = line.len() + usize::from(index > 0);
        if output_bytes_count + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            break;
        }
        output_lines.push(line);
        output_bytes_count += line_bytes;
    }

    if output_lines.len() >= max_lines && output_bytes_count <= max_bytes {
        truncated_by = TruncatedBy::Lines;
    }

    let output_content = output_lines.join("\n");
    let final_output_bytes = output_content.len();

    TruncationResult {
        content: output_content,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: output_lines.len(),
        output_bytes: final_output_bytes,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// Truncate content from the tail (keep the last N lines/bytes). Suitable for bash output.
///
/// May return a partial first line if the last line of the original content exceeds the byte limit.
pub fn truncate_tail(content: &str, options: TruncationOptions) -> TruncationResult {
    let max_lines = options.max_lines.unwrap_or(DEFAULT_MAX_LINES);
    let max_bytes = options.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);

    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return untruncated(content, total_lines, total_bytes, max_lines, max_bytes);
    }

    let mut output_lines: VecDeque<&str> = VecDeque::new();
    let mut partial_line: Option<String> = None;
    let mut output_bytes_count = 0usize;
    let mut truncated_by = TruncatedBy::Lines;
    let mut last_line_partial = false;

    for line in lines.iter().rev() {
        let count = output_lines.len() + usize::from(partial_line.is_some());
        if count >= max_lines {
            break;
        }
        let newline = usize::from(count > 0);
        let line_bytes = line.len() + newline;

        if output_bytes_count + line_bytes > max_bytes {
            truncated_by = TruncatedBy::Bytes;
            let remaining_bytes = max_bytes as i64 - output_bytes_count as i64 - newline as i64;
            if count == 0
                || (!is_blank_line(line)
                    && output_lines.iter().all(|line| is_blank_line(line))
                    && remaining_bytes > 0)
            {
                let truncated_line =
                    truncate_string_to_bytes_from_end(line, remaining_bytes.max(0) as usize);
                output_bytes_count =
                    output_bytes_count + line_bytes - line.len() + truncated_line.len();
                partial_line = Some(truncated_line);
                last_line_partial = true;
            }
            break;
        }

        output_lines.push_front(line);
        output_bytes_count += line_bytes;
    }

    if output_lines.len() + usize::from(partial_line.is_some()) >= max_lines
        && output_bytes_count <= max_bytes
    {
        truncated_by = TruncatedBy::Lines;
    }

    let mut parts: Vec<&str> = Vec::with_capacity(output_lines.len() + 1);
    if let Some(partial) = &partial_line {
        parts.push(partial);
    }
    parts.extend(output_lines.iter().copied());
    let output_content = parts.join("\n");
    let final_output_bytes = output_content.len();

    TruncationResult {
        content: output_content,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: parts.len(),
        output_bytes: final_output_bytes,
        last_line_partial,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// Truncate a string to fit within a byte limit, keeping the end. Never splits a UTF-8 character.
fn truncate_string_to_bytes_from_end(text: &str, max_bytes: usize) -> String {
    let bytes = text.as_bytes();
    if bytes.len() <= max_bytes {
        return text.to_owned();
    }
    let mut start = bytes.len() - max_bytes;
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TruncatedLine {
    pub text: String,
    pub was_truncated: bool,
}

/// Truncate a single line to `max_chars` UTF-16 code units, adding a `[truncated]` suffix.
pub fn truncate_line(line: &str, max_chars: usize) -> TruncatedLine {
    if line.encode_utf16().count() <= max_chars {
        return TruncatedLine {
            text: line.to_owned(),
            was_truncated: false,
        };
    }
    TruncatedLine {
        text: format!("{}... [truncated]", slice_head(line, max_chars)),
        was_truncated: true,
    }
}

/// At most the first `max_units` UTF-16 code units of `text`, without splitting a surrogate pair.
pub fn slice_head(text: &str, max_units: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut end = max_units.min(units.len());
    let splits_pair = end > 0
        && end < units.len()
        && (0xd800..=0xdbff).contains(&units[end - 1])
        && (0xdc00..=0xdfff).contains(&units[end]);
    if splits_pair {
        end -= 1;
    }
    String::from_utf16_lossy(&units[..end])
}

/// At most the last `max_units` UTF-16 code units of `text`, without splitting a surrogate pair.
pub fn slice_tail(text: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut start = units.len().saturating_sub(max_units);
    let splits_pair = start > 0
        && start < units.len()
        && (0xdc00..=0xdfff).contains(&units[start])
        && (0xd800..=0xdbff).contains(&units[start - 1]);
    if splits_pair {
        start += 1;
    }
    String::from_utf16_lossy(&units[start..])
}
