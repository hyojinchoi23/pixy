pub mod jsdiff;

use std::{borrow::Cow, path::Path};

use unicode_normalization::UnicodeNormalization;

use super::path_utils::{FileError, resolve_to_cwd};
use crate::utils::text::{is_js_whitespace, split_bom};
use jsdiff::{Change, StructuredHunk, create_two_files_patch, diff_lines, format_patch};

pub fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReplacement {
    pub match_index: usize,
    pub match_length: usize,
    pub new_text: String,
}

fn find_from(content: &str, needle: &str, from: usize) -> Option<usize> {
    content
        .get(from..)
        .and_then(|rest| rest.find(needle))
        .map(|index| index + from)
}

fn find_byte_from(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes
        .get(from..)
        .and_then(|rest| rest.iter().position(|byte| *byte == needle))
        .map(|index| index + from)
}

pub fn apply_replacements_to_original(
    original_content: &str,
    replacements: &[TextReplacement],
) -> String {
    let mut crlf_before = 0usize;
    let mut next_crlf = original_content.find("\r\n");
    let mut to_original = |offset: usize| -> usize {
        while let Some(position) = next_crlf {
            if position - crlf_before >= offset {
                break;
            }
            crlf_before += 1;
            next_crlf = find_from(original_content, "\r\n", position + 2);
        }
        offset + crlf_before
    };

    let mut result = String::with_capacity(original_content.len());
    let mut ends_with_cr = false;
    let mut push = |part: &str| {
        if part.is_empty() {
            return;
        }
        if ends_with_cr && part.starts_with('\n') {
            result.push('\n');
        }
        result.push_str(part);
        ends_with_cr = part.ends_with('\r');
    };
    let mut position = 0;
    for replacement in replacements {
        let start = to_original(replacement.match_index);
        push(&original_content[position..start]);
        let ending = get_line_ending_at(original_content, start);
        if ending == "\n" {
            push(&replacement.new_text);
        } else {
            push(&replacement.new_text.replace('\n', ending));
        }
        position = to_original(replacement.match_index + replacement.match_length);
    }
    push(&original_content[position..]);
    result
}

fn get_line_ending_at(content: &str, offset: usize) -> &'static str {
    let bytes = content.as_bytes();
    let line_feed = find_byte_from(bytes, b'\n', offset).or_else(|| {
        let end = (offset + 1).min(bytes.len());
        bytes[..end].iter().rposition(|byte| *byte == b'\n')
    });
    match line_feed {
        None if content.contains('\r') => "\r",
        None => "\n",
        Some(index) if index > 0 && bytes[index - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
    }
}

fn fuzzy_replacement(ch: char) -> char {
    match ch {
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        other => other,
    }
}

pub fn normalize_for_fuzzy_match(text: &str) -> String {
    let composed: String = text.nfkc().collect();
    composed
        .split('\n')
        .map(|line| line.trim_end_matches(is_js_whitespace))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(fuzzy_replacement)
        .collect()
}

#[derive(Clone, Copy)]
struct LineSpan {
    start: usize,
    end: usize,
}

struct MatchedEdit {
    edit_index: usize,
    match_index: usize,
    match_length: usize,
    new_text: String,
}

fn get_line_spans(content: &str) -> Vec<LineSpan> {
    let mut offset = 0;
    content
        .split_inclusive('\n')
        .map(|line| {
            let span = LineSpan {
                start: offset,
                end: offset + line.len(),
            };
            offset = span.end;
            span
        })
        .collect()
}

const OUTSIDE_BASE: &str = "Replacement range is outside the base content.";

fn get_replacement_line_range(
    lines: &[LineSpan],
    replacement: &TextReplacement,
) -> Result<(usize, usize), String> {
    let replacement_start = replacement.match_index;
    let replacement_end = replacement.match_index + replacement.match_length;
    let start_line = lines
        .iter()
        .position(|line| replacement_start >= line.start && replacement_start < line.end)
        .ok_or_else(|| OUTSIDE_BASE.to_owned())?;
    let mut end_line = start_line;
    while end_line < lines.len() && lines[end_line].end < replacement_end {
        end_line += 1;
    }
    if end_line >= lines.len() {
        return Err(OUTSIDE_BASE.to_owned());
    }
    Ok((start_line, end_line + 1))
}

fn apply_replacements(content: &str, replacements: &[TextReplacement], offset: usize) -> String {
    let mut result = String::with_capacity(content.len());
    let mut position = 0;
    for replacement in replacements {
        let match_index = replacement.match_index - offset;
        result.push_str(&content[position..match_index]);
        result.push_str(&replacement.new_text);
        position = match_index + replacement.match_length;
    }
    result.push_str(&content[position..]);
    result
}

fn widen_replacements_to_lines(
    original_content: &str,
    base_content: &str,
    replacements: &[TextReplacement],
) -> Result<Vec<TextReplacement>, String> {
    let original_lines = get_line_spans(original_content);
    let base_lines = get_line_spans(base_content);
    if original_lines.len() != base_lines.len() {
        return Err(
            "Cannot preserve unchanged lines because the base content has a different line count."
                .to_owned(),
        );
    }

    struct Group<'a> {
        start_line: usize,
        end_line: usize,
        replacements: Vec<&'a TextReplacement>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut sorted: Vec<&TextReplacement> = replacements.iter().collect();
    sorted.sort_by_key(|replacement| replacement.match_index);
    for replacement in sorted {
        let (start_line, end_line) = get_replacement_line_range(&base_lines, replacement)?;
        match groups.last_mut() {
            Some(current) if start_line < current.end_line => {
                current.end_line = current.end_line.max(end_line);
                current.replacements.push(replacement);
            }
            _ => groups.push(Group {
                start_line,
                end_line,
                replacements: vec![replacement],
            }),
        }
    }

    Ok(groups
        .into_iter()
        .map(|group| {
            let group_start_offset = base_lines[group.start_line].start;
            let group_end_offset = base_lines[group.end_line - 1].end;
            let original_start = original_lines[group.start_line].start;
            let owned: Vec<TextReplacement> = group.replacements.into_iter().cloned().collect();
            TextReplacement {
                match_index: original_start,
                match_length: original_lines[group.end_line - 1].end - original_start,
                new_text: apply_replacements(
                    &base_content[group_start_offset..group_end_offset],
                    &owned,
                    group_start_offset,
                ),
            }
        })
        .collect())
}

#[derive(Clone, Debug)]
pub struct FuzzyMatchResult<'a> {
    pub index: usize,
    pub match_length: usize,
    pub used_fuzzy_match: bool,
    pub content_for_replacement: Cow<'a, str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old_text: String,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedEditsResult {
    pub new_content: String,
    pub replacements: Vec<TextReplacement>,
}

pub fn fuzzy_find_text<'a>(content: &'a str, old_text: &str) -> Option<FuzzyMatchResult<'a>> {
    if let Some(index) = content.find(old_text) {
        return Some(FuzzyMatchResult {
            index,
            match_length: old_text.len(),
            used_fuzzy_match: false,
            content_for_replacement: Cow::Borrowed(content),
        });
    }
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old_text = normalize_for_fuzzy_match(old_text);
    let index = fuzzy_content.find(&fuzzy_old_text)?;
    Some(FuzzyMatchResult {
        index,
        match_length: fuzzy_old_text.len(),
        used_fuzzy_match: true,
        content_for_replacement: Cow::Owned(fuzzy_content),
    })
}

fn count_occurrences(content: &str, old_text: &str) -> i64 {
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old_text = normalize_for_fuzzy_match(old_text);
    if fuzzy_old_text.is_empty() {
        return fuzzy_content.encode_utf16().count() as i64 - 1;
    }
    fuzzy_content.matches(fuzzy_old_text.as_str()).count() as i64
}

fn get_not_found_error(path: &str, edit_index: usize, total_edits: usize) -> String {
    if total_edits == 1 {
        return format!(
            "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines."
        );
    }
    format!(
        "Could not find edits[{edit_index}] in {path}. The oldText must match exactly including all whitespace and newlines."
    )
}

fn get_duplicate_error(
    path: &str,
    edit_index: usize,
    total_edits: usize,
    occurrences: i64,
) -> String {
    if total_edits == 1 {
        return format!(
            "Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
        );
    }
    format!(
        "Found {occurrences} occurrences of edits[{edit_index}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
    )
}

fn get_empty_old_text_error(path: &str, edit_index: usize, total_edits: usize) -> String {
    if total_edits == 1 {
        return format!("oldText must not be empty in {path}.");
    }
    format!("edits[{edit_index}].oldText must not be empty in {path}.")
}

fn get_no_change_error(path: &str, total_edits: usize) -> String {
    if total_edits == 1 {
        return format!(
            "No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
        );
    }
    format!("No changes made to {path}. The replacements produced identical content.")
}

pub fn apply_edits_to_normalized_content(
    normalized_content: &str,
    edits: &[Edit],
    path: &str,
) -> Result<AppliedEditsResult, String> {
    let normalized_edits: Vec<Edit> = edits
        .iter()
        .map(|edit| Edit {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();

    for (index, edit) in normalized_edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(get_empty_old_text_error(
                path,
                index,
                normalized_edits.len(),
            ));
        }
    }

    let used_fuzzy_match = normalized_edits.iter().any(|edit| {
        fuzzy_find_text(normalized_content, &edit.old_text)
            .is_some_and(|found| found.used_fuzzy_match)
    });
    let replacement_base_content: Cow<str> = if used_fuzzy_match {
        Cow::Owned(normalize_for_fuzzy_match(normalized_content))
    } else {
        Cow::Borrowed(normalized_content)
    };

    let mut matched_edits: Vec<MatchedEdit> = Vec::new();
    for (index, edit) in normalized_edits.iter().enumerate() {
        let found = fuzzy_find_text(&replacement_base_content, &edit.old_text)
            .ok_or_else(|| get_not_found_error(path, index, normalized_edits.len()))?;
        let occurrences = count_occurrences(&replacement_base_content, &edit.old_text);
        if occurrences > 1 {
            return Err(get_duplicate_error(
                path,
                index,
                normalized_edits.len(),
                occurrences,
            ));
        }
        matched_edits.push(MatchedEdit {
            edit_index: index,
            match_index: found.index,
            match_length: found.match_length,
            new_text: edit.new_text.clone(),
        });
    }

    matched_edits.sort_by_key(|edit| edit.match_index);
    for pair in matched_edits.windows(2) {
        let (previous, current) = (&pair[0], &pair[1]);
        if previous.match_index + previous.match_length > current.match_index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                previous.edit_index, current.edit_index
            ));
        }
    }

    let matched: Vec<TextReplacement> = matched_edits
        .into_iter()
        .map(|edit| TextReplacement {
            match_index: edit.match_index,
            match_length: edit.match_length,
            new_text: edit.new_text,
        })
        .collect();
    let replacements = if used_fuzzy_match {
        widen_replacements_to_lines(normalized_content, &replacement_base_content, &matched)?
    } else {
        matched
    };
    let new_content = apply_replacements(normalized_content, &replacements, 0);

    if normalized_content == new_content {
        return Err(get_no_change_error(path, normalized_edits.len()));
    }

    Ok(AppliedEditsResult {
        new_content,
        replacements,
    })
}

pub fn generate_unified_patch(
    path: &str,
    old_content: &str,
    new_content: &str,
    context_lines: usize,
) -> String {
    create_two_files_patch(path, path, old_content, new_content, context_lines)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffString {
    pub diff: String,
    pub first_changed_line: Option<usize>,
}

pub const DEFAULT_CONTEXT_LINES: usize = 4;

pub fn generate_diff_string(
    old_content: &str,
    new_content: &str,
    context_lines: usize,
) -> DiffString {
    let line_num_width = count_lines(old_content)
        .max(count_lines(new_content))
        .to_string()
        .len();
    let (output, first_changed_line) = format_display_diff(
        &diff_lines(old_content, new_content),
        1,
        1,
        line_num_width,
        context_lines,
    );
    DiffString {
        diff: output.join("\n"),
        first_changed_line,
    }
}

fn count_lines(text: &str) -> usize {
    count_line_feeds(text, 0, text.len()) + 1
}

fn count_line_feeds(text: &str, start: usize, end: usize) -> usize {
    text.as_bytes()[start..end]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

fn numbered(prefix: char, line_num: usize, width: usize, line: &str) -> String {
    format!("{prefix}{line_num:>width$} {line}")
}

fn show_context(
    lines: &[&str],
    output: &mut Vec<String>,
    old_line_num: &mut usize,
    new_line_num: &mut usize,
    width: usize,
) {
    for line in lines {
        output.push(numbered(' ', *old_line_num, width, line));
        *old_line_num += 1;
        *new_line_num += 1;
    }
}

fn format_display_diff(
    parts: &[Change],
    old_start_line: usize,
    new_start_line: usize,
    line_num_width: usize,
    context_lines: usize,
) -> (Vec<String>, Option<usize>) {
    let mut output: Vec<String> = Vec::new();
    let mut old_line_num = old_start_line;
    let mut new_line_num = new_start_line;
    let mut last_was_change = false;
    let mut first_changed_line: Option<usize> = None;
    let skip_marker = format!(" {} ...", " ".repeat(line_num_width));

    for (index, part) in parts.iter().enumerate() {
        let mut raw: Vec<&str> = part.value.split('\n').collect();
        if raw.last() == Some(&"") {
            raw.pop();
        }

        if part.is_change() {
            first_changed_line.get_or_insert(new_line_num);
            for line in &raw {
                if part.added {
                    output.push(numbered('+', new_line_num, line_num_width, line));
                    new_line_num += 1;
                } else {
                    output.push(numbered('-', old_line_num, line_num_width, line));
                    old_line_num += 1;
                }
            }
            last_was_change = true;
        } else {
            let has_trailing_change = parts.get(index + 1).is_some_and(Change::is_change);
            let has_leading_change = last_was_change;
            if has_leading_change && has_trailing_change {
                if raw.len() <= context_lines * 2 {
                    show_context(
                        &raw,
                        &mut output,
                        &mut old_line_num,
                        &mut new_line_num,
                        line_num_width,
                    );
                } else {
                    let leading = &raw[..context_lines];
                    let trailing = &raw[raw.len() - context_lines..];
                    let skipped = raw.len() - leading.len() - trailing.len();
                    show_context(
                        leading,
                        &mut output,
                        &mut old_line_num,
                        &mut new_line_num,
                        line_num_width,
                    );
                    output.push(skip_marker.clone());
                    old_line_num += skipped;
                    new_line_num += skipped;
                    show_context(
                        trailing,
                        &mut output,
                        &mut old_line_num,
                        &mut new_line_num,
                        line_num_width,
                    );
                }
            } else if has_leading_change {
                let shown = &raw[..context_lines.min(raw.len())];
                let skipped = raw.len() - shown.len();
                show_context(
                    shown,
                    &mut output,
                    &mut old_line_num,
                    &mut new_line_num,
                    line_num_width,
                );
                if skipped > 0 {
                    output.push(skip_marker.clone());
                    old_line_num += skipped;
                    new_line_num += skipped;
                }
            } else if has_trailing_change {
                let skipped = raw.len().saturating_sub(context_lines);
                if skipped > 0 {
                    output.push(skip_marker.clone());
                    old_line_num += skipped;
                    new_line_num += skipped;
                }
                show_context(
                    &raw[skipped..],
                    &mut output,
                    &mut old_line_num,
                    &mut new_line_num,
                    line_num_width,
                );
            } else {
                old_line_num += raw.len();
                new_line_num += raw.len();
            }
            last_was_change = false;
        }
    }

    (output, first_changed_line)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDiff {
    pub diff: String,
    pub patch: String,
    pub first_changed_line: Option<usize>,
}

const DIFF_WINDOW_MARGIN_LINES: usize = 32;

pub fn generate_edit_diff(
    path: &str,
    base_content: &str,
    new_content: &str,
    replacements: &[TextReplacement],
    context_lines: usize,
) -> EditDiff {
    let line_num_width = count_lines(base_content)
        .max(count_lines(new_content))
        .to_string()
        .len();
    let skip_marker = format!(" {} ...", " ".repeat(line_num_width));
    let mut output: Vec<String> = Vec::new();
    let mut hunks: Vec<StructuredHunk> = Vec::new();
    let mut first_changed_line: Option<usize> = None;
    for window in get_diff_windows(base_content, replacements) {
        let old_text = &base_content[window.old_start..window.old_end];
        let new_text = &new_content[window.new_start..window.new_end];
        let parts = diff_lines(old_text, new_text);
        let (mut shown, shown_first) = format_display_diff(
            &parts,
            window.old_line + 1,
            window.new_line + 1,
            line_num_width,
            context_lines,
        );
        if first_changed_line.is_none() {
            first_changed_line = shown_first;
        }
        if output.last() == Some(&skip_marker) && shown.first() == Some(&skip_marker) {
            shown.remove(0);
        }
        output.extend(shown);
        for mut hunk in jsdiff::structured_patch_hunks(&parts, context_lines) {
            hunk.old_start += window.old_line as i64;
            hunk.new_start += window.new_line as i64;
            hunks.push(hunk);
        }
    }
    EditDiff {
        diff: output.join("\n"),
        patch: format_patch(path, path, &hunks),
        first_changed_line,
    }
}

struct DiffWindow {
    old_start: usize,
    old_end: usize,
    old_line: usize,
    new_start: usize,
    new_end: usize,
    new_line: usize,
}

fn line_start_before(text: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let end = offset.min(text.len());
    text.as_bytes()[..end]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1)
}

fn signed_add(base: usize, delta: i64) -> usize {
    (base as i64 + delta) as usize
}

fn get_diff_windows(base_content: &str, replacements: &[TextReplacement]) -> Vec<DiffWindow> {
    let bytes = base_content.as_bytes();
    let mut windows: Vec<DiffWindow> = Vec::new();
    let mut offset_delta: i64 = 0;
    let mut line_delta: i64 = 0;
    let mut cursor_offset = 0usize;
    let mut cursor_line = 0usize;
    for replacement in replacements {
        let match_end = replacement.match_index + replacement.match_length;
        let mut start = line_start_before(base_content, replacement.match_index);
        let mut steps = 0;
        while steps < DIFF_WINDOW_MARGIN_LINES && start > 0 {
            start = line_start_before(base_content, start - 1);
            steps += 1;
        }
        let mut end = match_end;
        let mut steps = 0;
        while steps <= DIFF_WINDOW_MARGIN_LINES && end < base_content.len() {
            let from = if steps == 0 {
                match_end.saturating_sub(1).max(replacement.match_index)
            } else {
                end
            };
            end = find_byte_from(bytes, b'\n', from).map_or(base_content.len(), |index| index + 1);
            steps += 1;
        }
        let replacement_offset_delta =
            replacement.new_text.len() as i64 - replacement.match_length as i64;
        let replacement_line_delta =
            count_line_feeds(&replacement.new_text, 0, replacement.new_text.len()) as i64
                - count_line_feeds(base_content, replacement.match_index, match_end) as i64;
        match windows.last_mut() {
            Some(previous) if start <= previous.old_end => {
                previous.old_end = previous.old_end.max(end);
                previous.new_end =
                    signed_add(previous.old_end, offset_delta + replacement_offset_delta);
            }
            _ => {
                cursor_line += count_line_feeds(base_content, cursor_offset, start);
                cursor_offset = start;
                windows.push(DiffWindow {
                    old_start: start,
                    old_end: end,
                    old_line: cursor_line,
                    new_start: signed_add(start, offset_delta),
                    new_end: signed_add(end, offset_delta + replacement_offset_delta),
                    new_line: signed_add(cursor_line, line_delta),
                });
            }
        }
        offset_delta += replacement_offset_delta;
        line_delta += replacement_line_delta;
    }
    windows
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDiffResult {
    pub diff: String,
    pub first_changed_line: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDiffError {
    pub error: String,
}

pub async fn compute_edits_diff(
    path: &str,
    edits: &[Edit],
    cwd: &Path,
    home_dir: &Path,
) -> Result<EditDiffResult, EditDiffError> {
    let fail = |error: String| EditDiffError { error };
    let absolute_path =
        resolve_to_cwd(path, cwd, home_dir).map_err(|error| fail(error.to_string()))?;

    if let Err(error) = tokio::fs::File::open(&absolute_path).await {
        let error = FileError::from_io(&error, "access", &absolute_path);
        return Err(fail(format!(
            "Could not edit file: {path}. {}.",
            error.describe()
        )));
    }
    let bytes = tokio::fs::read(&absolute_path)
        .await
        .map_err(|error| fail(FileError::from_io(&error, "read", &absolute_path).message))?;
    let raw_content = String::from_utf8_lossy(&bytes);
    let (_, content) = split_bom(&raw_content);
    let normalized_content = normalize_to_lf(content);
    let applied =
        apply_edits_to_normalized_content(&normalized_content, edits, path).map_err(fail)?;
    let diff = generate_edit_diff(
        path,
        &normalized_content,
        &applied.new_content,
        &applied.replacements,
        DEFAULT_CONTEXT_LINES,
    );
    Ok(EditDiffResult {
        diff: diff.diff,
        first_changed_line: diff.first_changed_line,
    })
}

pub async fn compute_edit_diff(
    path: &str,
    old_text: &str,
    new_text: &str,
    cwd: &Path,
    home_dir: &Path,
) -> Result<EditDiffResult, EditDiffError> {
    compute_edits_diff(
        path,
        &[Edit {
            old_text: old_text.to_owned(),
            new_text: new_text.to_owned(),
        }],
        cwd,
        home_dir,
    )
    .await
}
