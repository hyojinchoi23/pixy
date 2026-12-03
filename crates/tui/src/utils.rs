use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;

use crate::js;
use ansi::{Part, Tracker, parts};

mod ansi;
pub mod east_asian_width;

pub fn graphemes(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordSegment<'a> {
    pub index: usize,
    pub segment: &'a str,
    pub is_word_like: bool,
}

pub fn word_segments(text: &str) -> impl Iterator<Item = WordSegment<'_>> {
    let mut start = 0;
    let mut utf16_index = 0;
    icu_segmenter::WordSegmenter::new_dictionary(Default::default())
        .segment_str(text)
        .iter_with_word_type()
        .skip(1)
        .map(move |(end, word_type)| {
            let segment = &text[start..end];
            let index = utf16_index;
            start = end;
            utf16_index += segment.encode_utf16().count();
            WordSegment {
                index,
                segment,
                is_word_like: word_type.is_word_like(),
            }
        })
}

fn ascii(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b' '..=b'~'))
}

macro_rules! cjk_scripts {
    () => {
        r"[\p{Script_Extensions=Han}\p{Script_Extensions=Hiragana}\p{Script_Extensions=Katakana}\p{Script_Extensions=Hangul}\p{Script_Extensions=Bopomofo}]"
    };
}

macro_rules! cjk_punctuation {
    () => {
        concat!(
            r"(?:(?=\p{Punctuation})",
            cjk_scripts!(),
            r"|[，．：；！？（）［］｛｝“”‘’…—])"
        )
    };
}

macro_rules! autocomplete_separator {
    () => {
        concat!(r"(?:\s|", cjk_punctuation!(), ")")
    };
}

pub const CJK_BREAK_PATTERN: &str = cjk_scripts!();
pub const CJK_PUNCTUATION_PATTERN: &str = cjk_punctuation!();
pub const AUTOCOMPLETE_SEPARATOR_PATTERN: &str = autocomplete_separator!();
pub const AUTOCOMPLETE_BOUNDARY_PATTERN: &str = concat!(r"(?:^|", autocomplete_separator!(), ")");
pub const PUNCTUATION_PATTERN: &str = r#"[(){}[\]<>.,;:'"!?+\-=*/\\|&%^$#@~`]"#;

const MARKS: &str = r"(?:[\p{Spacing_Mark}--[\u1734\u302E\u302F]]|[\u065F\u0F7F\u102B\u102C\u1031\u1033-\u1035\u1038\u103A-\u103E])";

pub fn is_cjk_break(text: &str) -> bool {
    js::regex!(CJK_BREAK_PATTERN, "u").find(text).is_some()
}

pub fn is_cjk_punctuation(text: &str) -> bool {
    js::regex!(CJK_PUNCTUATION_PATTERN, "u")
        .find(text)
        .is_some()
}

pub fn is_autocomplete_separator(text: &str) -> bool {
    is_whitespace_char(text) || is_cjk_punctuation(text)
}

fn could_be_emoji(segment: &str, first: char) -> bool {
    matches!(first as u32, 0x1f000..=0x1fbff | 0x2300..=0x23ff | 0x2600..=0x27bf | 0x2b50..=0x2b55)
        || segment.contains('\u{fe0f}')
        || segment.encode_utf16().take(3).count() > 2
}

fn grapheme_width(segment: &str) -> f64 {
    if ascii(segment) {
        return segment.len() as f64;
    }
    if segment == "\t" {
        return 3.0;
    }
    let Some(first) = segment.chars().next() else {
        return 0.0;
    };
    let spacing = js::regex!(&format!("^{MARKS}+$"), "v");
    if spacing.find(segment).is_some() {
        return segment.chars().count() as f64;
    }
    if js::regex!(
        r"^(?:\p{Default_Ignorable_Code_Point}|\p{Control}|\p{Mark}|\p{Surrogate})+$",
        "v"
    )
    .find(segment)
    .is_some()
    {
        return 0.0;
    }
    if could_be_emoji(segment, first) && js::regex!(r"^\p{RGI_Emoji}$", "v").find(segment).is_some()
    {
        return 2.0;
    }
    let nonprinting = js::regex!(
        r"^[\p{Default_Ignorable_Code_Point}\p{Control}\p{Format}\p{Mark}\p{Surrogate}]+",
        "v"
    );
    let start = nonprinting.find(segment).map_or(0, |matched| matched.end());
    let mut remaining = segment[start..].chars();
    let Some(first) = remaining.next() else {
        return 0.0;
    };
    if matches!(first as u32, 0x1f1e6..=0x1f1ff) {
        return 2.0;
    }

    let mut width = east_asian_width::width(first as u32, false);
    let mut follows_mark = false;
    for ch in remaining {
        let mut buffer = [0; 4];
        let ch_text = ch.encode_utf8(&mut buffer);
        if spacing.find(ch_text).is_some() {
            width += 1.0;
            follows_mark = false;
        } else if js::regex!(r"^\p{Mark}$", "v").find(ch_text).is_some() {
            follows_mark = true;
        } else if nonprinting.find(ch_text).is_none() {
            if follows_mark || matches!(ch as u32, 0xff00..=0xffef) {
                width += east_asian_width::width(ch as u32, false);
            } else if matches!(ch, '\u{0e33}' | '\u{0eb3}') {
                width += 1.0;
            }
            follows_mark = false;
        }
    }
    width
}

/// Calculate the visible width of a string in terminal columns.
pub fn visible_width(text: &str) -> f64 {
    let mut ascii_width = 0.0;
    for part in parts(text) {
        if let Part::Text(chunk) = part {
            let subtotal = chunk.bytes().try_fold(0.0, |width, byte| match byte {
                b' '..=b'~' => Some(width + 1.0),
                b'\t' => Some(width + 3.0),
                _ => None,
            });
            let Some(width) = subtotal else {
                let clean = strip_terminal_sequences(text);
                let clean = if clean.contains('\t') {
                    Cow::Owned(clean.replace('\t', "   "))
                } else {
                    clean
                };
                return graphemes(&clean).map(grapheme_width).sum();
            };
            ascii_width += width;
        }
    }
    ascii_width
}

/// Remove ANSI, OSC, and APC control sequences while preserving visible text.
pub fn strip_terminal_sequences(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        parts(text)
            .filter_map(|part| match part {
                Part::Text(chunk) => Some(chunk),
                Part::Code(_) => None,
            })
            .collect(),
    )
}

pub fn is_whitespace_char(text: &str) -> bool {
    text.chars().any(js::whitespace)
}

pub fn is_punctuation_char(text: &str) -> bool {
    js::regex!(PUNCTUATION_PATTERN, "").find(text).is_some()
}

/// Replace each run of C0 and C1 control characters with one space.
pub fn replace_control_characters(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut previous_control = false;
    for ch in text.chars() {
        let is_control = ch.is_control();
        if !is_control {
            output.push(ch);
        } else if !previous_control {
            output.push(' ');
        }
        previous_control = is_control;
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphemeCellRange {
    pub start: f64,
    pub end: f64,
}

/// Return the terminal-cell range occupied by the grapheme at a visible column.
pub fn get_grapheme_cell_range(line: &str, column: f64) -> Option<GraphemeCellRange> {
    let mut col = 0.0;
    for part in parts(line) {
        let Part::Text(chunk) = part else { continue };
        if ascii(chunk) {
            let end = col + chunk.len() as f64;
            if column >= col && column < end {
                return Some(GraphemeCellRange {
                    start: column,
                    end: column + 1.0,
                });
            }
            col = end;
        } else {
            for segment in graphemes(chunk) {
                let end = col + grapheme_width(segment);
                if column >= col && column < end {
                    return Some(GraphemeCellRange { start: col, end });
                }
                col = end;
            }
        }
    }
    None
}

/// Return the OSC 8 hyperlink covering a visible terminal column.
pub fn get_osc8_link_at_column(line: &str, column: f64) -> Option<&str> {
    let mut active = None;
    let mut col = 0.0;
    let pattern = js::regex!(r"^\x1b\]8;[^;]*;([^\x07\x1b]*)(?:\x07|\x1b\\)$", "");
    for part in parts(line) {
        match part {
            Part::Code(code) => {
                if let Some(url) = pattern.find(code).and_then(|found| found.group(1)) {
                    active = (!url.is_empty()).then(|| &code[url]);
                }
            }
            Part::Text(chunk) => {
                for segment in graphemes(chunk) {
                    let end = col + grapheme_width(segment);
                    if column >= col && column < end {
                        return active;
                    }
                    col = end;
                }
            }
        }
    }
    None
}

/// Decompose Thai and Lao AM vowels and expand visible tabs to three cells.
pub fn normalize_terminal_output(text: &str) -> Cow<'_, str> {
    let normalized = if text.contains(['\u{0e33}', '\u{0eb3}']) {
        Cow::Owned(
            text.replace('\u{0e33}', "\u{0e4d}\u{0e32}")
                .replace('\u{0eb3}', "\u{0ecd}\u{0eb2}"),
        )
    } else {
        Cow::Borrowed(text)
    };
    if !normalized.contains('\t') {
        return normalized;
    }
    let mut result = String::with_capacity(normalized.len());
    for part in parts(&normalized) {
        match part {
            Part::Code(code) => result.push_str(code),
            Part::Text(chunk) => {
                for (index, piece) in chunk.split('\t').enumerate() {
                    if index > 0 {
                        result.push_str("   ");
                    }
                    result.push_str(piece);
                }
            }
        }
    }
    Cow::Owned(result)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnsiCode<'a> {
    pub code: &'a str,
    pub length: usize,
}

/// Extract an ANSI sequence at a UTF-16 code-unit index.
pub fn extract_ansi_code(text: &str, pos: f64) -> Option<AnsiCode<'_>> {
    if pos < 0.0 || pos.fract() != 0.0 || pos >= text.len() as f64 {
        return None;
    }
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units == pos as usize {
            let code = ansi::code_at(&text[index..])?;
            return Some(AnsiCode {
                code,
                length: code.encode_utf16().count(),
            });
        }
        units += ch.len_utf16();
        if units > pos as usize {
            return None;
        }
    }
    None
}

/// Return only the background color active at the end of an ANSI-styled string.
pub fn get_active_background_ansi(text: &str) -> String {
    let mut tracker = Tracker::default();
    tracker.update(text);
    tracker.active_background_code()
}

fn whitespace_token(token: &str) -> bool {
    parts(token).all(|part| match part {
        Part::Code(_) => true,
        Part::Text(chunk) => chunk.chars().all(js::whitespace),
    })
}

fn split_into_tokens(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut pending = String::new();
    let mut current_is_space = false;

    for part in parts(text) {
        let chunk = match part {
            Part::Code(code) => {
                pending.push_str(code);
                continue;
            }
            Part::Text(text) => text,
        };
        let ascii = ascii(chunk);
        for segment in graphemes(chunk) {
            let is_space = segment == " ";
            let split_cjk = !ascii && !is_space && is_cjk_break(segment);
            if !current.is_empty() && (split_cjk || is_space != current_is_space) {
                tokens.push(std::mem::take(&mut current));
            }
            current.push_str(&pending);
            pending.clear();
            current.push_str(segment);
            current_is_space = is_space;
            if split_cjk {
                tokens.push(std::mem::take(&mut current));
            }
        }
    }

    if current.is_empty()
        && let Some(last) = tokens.last_mut()
    {
        last.push_str(&pending);
    } else {
        current.push_str(&pending);
        if !current.is_empty() {
            tokens.push(current);
        }
    }
    tokens
}

fn break_long_word<'a>(word: &'a str, width: f64, tracker: &mut Tracker<'a>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = tracker.active_codes();
    let mut current_width = 0.0;
    for part in parts(word) {
        match part {
            Part::Code(code) => {
                current.push_str(code);
                tracker.process(code);
            }
            Part::Text(text) => {
                for grapheme in graphemes(text) {
                    let w = visible_width(grapheme);
                    if current_width + w > width {
                        current.push_str(&tracker.line_end_reset());
                        lines.push(current);
                        current = tracker.active_codes();
                        current_width = 0.0;
                    }
                    current.push_str(grapheme);
                    current_width += w;
                }
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn trim_end(text: &mut String) {
    text.truncate(text.trim_end_matches(js::whitespace).len());
}

fn wrap_single_line(line: &str, width: f64) -> Vec<String> {
    if line.is_empty() || visible_width(line) <= width {
        return vec![line.into()];
    }

    let tokens = split_into_tokens(line);
    let mut tracker = Tracker::default();
    let mut wrapped = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0;

    for token in &tokens {
        let token_width = visible_width(token);
        let is_whitespace = whitespace_token(token);

        if token_width > width && !is_whitespace {
            if !current.is_empty() {
                trim_end(&mut current);
                current.push_str(&tracker.line_end_reset());
                wrapped.push(std::mem::take(&mut current));
            }
            let mut broken = break_long_word(token, width, &mut tracker);
            current = broken.pop().unwrap_or_default();
            current_width = visible_width(&current);
            wrapped.extend(broken);
            continue;
        }

        let needed = current_width + token_width;
        if needed > width && current_width > 0.0 {
            trim_end(&mut current);
            if is_whitespace {
                current.extend(ansi::codes(token));
                tracker.update(token);
            }
            current.push_str(&tracker.line_end_reset());
            wrapped.push(current);
            current = tracker.active_codes();
            if is_whitespace {
                current_width = 0.0;
                continue;
            }
            current.push_str(token);
            current_width = token_width;
        } else if is_whitespace && needed > width && token.contains('\x1b') {
            current.extend(ansi::codes(token));
        } else {
            current.push_str(token);
            current_width += token_width;
        }

        tracker.update(token);
    }

    if !current.is_empty() || wrapped.is_empty() {
        wrapped.push(current);
    }
    for line in &mut wrapped {
        trim_end(line);
    }
    wrapped
}

/// Wrap lines at visible columns, carrying terminal styling to the next line.
pub fn wrap_text_with_ansi(text: &str, width: f64) -> Vec<String> {
    let mut result = Vec::new();
    let mut tracker = Tracker::default();
    let pattern = js::regex!(r"\r\n|\r|\n", "");
    let mut start = 0;
    let line_ends = pattern
        .find_iter(text)
        .map(|end| (end.start(), end.end()))
        .chain(std::iter::once((text.len(), text.len())));
    for (end, next) in line_ends {
        let line = &text[start..end];
        let prefix = tracker.active_codes();
        if prefix.is_empty() {
            result.extend(wrap_single_line(line, width));
        } else {
            result.extend(wrap_single_line(&(prefix + line), width));
        }
        tracker.update(line);
        start = next;
    }
    result
}

/// Rust strings own contiguous bytes and need no flattening before they are cached.
pub fn flatten_lines(_lines: &[String]) {}

fn pad(output: &mut String, count: f64) -> Result<(), String> {
    let count = count.trunc();
    if count == f64::INFINITY {
        return Err("RangeError: Invalid count value: Infinity".into());
    }
    if count < 1.0 || count.is_nan() {
        return Ok(());
    }
    const MAX_STRING_UNITS: usize = (1 << 29) - 24;
    if count > MAX_STRING_UNITS.saturating_sub(output.encode_utf16().count()) as f64 {
        return Err("RangeError: Invalid string length".into());
    }
    let count = count as usize;
    output
        .try_reserve(count)
        .map_err(|_| "RangeError: Invalid string length".to_owned())?;
    output.extend(std::iter::repeat_n(' ', count));
    Ok(())
}

/// Apply a background formatter to a line padded to the requested width.
pub fn apply_background_to_line(
    line: &str,
    width: f64,
    formatter: impl FnOnce(&str) -> String,
) -> Result<String, String> {
    let mut padded = line.to_owned();
    pad(&mut padded, width - visible_width(line))?;
    Ok(formatter(&padded))
}

fn truncate_fragment(text: &str, max_width: f64) -> ColumnSlice {
    if max_width <= 0.0 || text.is_empty() {
        return ColumnSlice::default();
    }
    if ascii(text) {
        let clipped = &text[..(max_width as usize).min(text.len())];
        return ColumnSlice {
            text: clipped.to_owned(),
            width: clipped.len() as f64,
        };
    }

    let mut result = ColumnSlice::default();
    let mut pending = String::new();
    for part in parts(text) {
        match part {
            Part::Code(code) => pending.push_str(code),
            Part::Text(chunk) => {
                for segment in graphemes(chunk) {
                    let w = grapheme_width(segment);
                    if result.width + w > max_width {
                        return result;
                    }
                    result.text.push_str(&pending);
                    pending.clear();
                    result.text.push_str(segment);
                    result.width += w;
                }
            }
        }
    }
    result
}

fn finalize_truncation(
    mut prefix: ColumnSlice,
    ellipsis: &str,
    ellipsis_width: f64,
    max_width: f64,
    padded: bool,
) -> Result<String, String> {
    let close = ansi::active_hyperlink_close(&prefix.text);
    prefix.text.push_str(&close);
    prefix.text.push_str("\x1b[0m");
    if !ellipsis.is_empty() {
        prefix.text.push_str(ellipsis);
        prefix.text.push_str("\x1b[0m");
    }
    if padded {
        pad(
            &mut prefix.text,
            max_width - (prefix.width + ellipsis_width),
        )?;
    }
    Ok(prefix.text)
}

fn maybe_pad(text: &str, width: f64, padded: bool) -> Result<String, String> {
    let mut result = text.to_owned();
    if padded {
        pad(&mut result, width)?;
    }
    Ok(result)
}

/// Truncate to the requested visible width, optionally adding an ellipsis and padding.
pub fn truncate_to_width(
    text: &str,
    max_width: f64,
    ellipsis: &str,
    padded: bool,
) -> Result<String, String> {
    if max_width <= 0.0 {
        return Ok(String::new());
    }
    if text.is_empty() {
        return maybe_pad("", max_width, padded);
    }

    let ellipsis_width = visible_width(ellipsis);
    if ellipsis_width >= max_width {
        let text_width = visible_width(text);
        if text_width <= max_width {
            return maybe_pad(text, max_width - text_width, padded);
        }
        let clipped = truncate_fragment(ellipsis, max_width);
        if clipped.width == 0.0 {
            return maybe_pad("", max_width, padded);
        }
        return finalize_truncation(
            ColumnSlice::default(),
            &clipped.text,
            clipped.width,
            max_width,
            padded,
        );
    }

    if ascii(text) {
        let width = text.len() as f64;
        if width <= max_width {
            return maybe_pad(text, max_width - width, padded);
        }
        let width = max_width - ellipsis_width;
        let prefix = ColumnSlice {
            text: text[..(width as usize).min(text.len())].to_owned(),
            width,
        };
        return finalize_truncation(prefix, ellipsis, ellipsis_width, max_width, padded);
    }

    let target = max_width - ellipsis_width;
    let mut prefix = ColumnSlice::default();
    let mut pending = String::new();
    let mut visible = 0.0;
    let mut contiguous = true;
    for part in parts(text) {
        match part {
            Part::Code(code) => pending.push_str(code),
            Part::Text(chunk) => {
                for segment in graphemes(chunk) {
                    let w = grapheme_width(segment);
                    if contiguous && prefix.width + w <= target {
                        prefix.text.push_str(&pending);
                        prefix.text.push_str(segment);
                        prefix.width += w;
                    } else {
                        contiguous = false;
                    }
                    pending.clear();
                    visible += w;
                    if visible > max_width {
                        return finalize_truncation(
                            prefix,
                            ellipsis,
                            ellipsis_width,
                            max_width,
                            padded,
                        );
                    }
                }
            }
        }
    }
    maybe_pad(text, max_width - visible, padded)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnSlice {
    pub text: String,
    pub width: f64,
}

/// Extract a range of visible columns. Strict slicing omits graphemes crossing the right boundary.
pub fn slice_by_column(line: &str, start: f64, length: f64, strict: bool) -> String {
    slice_with_width(line, start, length, strict).text
}

pub fn slice_with_width(line: &str, start: f64, length: f64, strict: bool) -> ColumnSlice {
    let mut result = ColumnSlice::default();
    if length <= 0.0 {
        return result;
    }
    let end = start + length;
    let mut column = 0.0;
    let mut pending = String::new();
    for part in parts(line) {
        match part {
            Part::Code(code) => {
                if column >= start && column < end {
                    result.text.push_str(&pending);
                    result.text.push_str(code);
                    pending.clear();
                } else if column < start && !code.starts_with("\x1b_") {
                    pending.push_str(code);
                }
            }
            Part::Text(chunk) => {
                if ascii(chunk) {
                    let from = if start.is_nan() {
                        start
                    } else {
                        (start - column).max(0.0)
                    };
                    let to = if end.is_nan() {
                        end
                    } else {
                        (end - column).min(chunk.len() as f64)
                    };
                    if to > from {
                        result.text.push_str(&pending);
                        result.text.push_str(&chunk[from as usize..to as usize]);
                        pending.clear();
                        result.width += to - from;
                    }
                    column += chunk.len() as f64;
                } else {
                    for segment in graphemes(chunk) {
                        let width = grapheme_width(segment);
                        if column >= start && column < end && (!strict || column + width <= end) {
                            result.text.push_str(&pending);
                            result.text.push_str(segment);
                            result.width += width;
                            pending.clear();
                        }
                        column += width;
                        if column >= end {
                            break;
                        }
                    }
                }
                if column >= end {
                    break;
                }
            }
        }
    }
    result
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segments {
    pub before: String,
    pub before_width: f64,
    pub after: String,
    pub after_width: f64,
}

/// Extract the column segments on either side of an overlay in one pass.
pub fn extract_segments(
    line: &str,
    before_end: f64,
    after_start: f64,
    after_len: f64,
    strict_after: bool,
) -> Segments {
    let mut result = Segments::default();
    let mut tracker = Tracker::default();
    let mut col = 0.0;
    let mut before_ansi = String::new();
    let mut after_started = false;
    let after_end = after_start + after_len;
    let stop = if after_len <= 0.0 {
        before_end
    } else {
        after_end
    };
    for part in parts(line) {
        match part {
            Part::Code(code) => {
                tracker.process(code);
                if col < before_end {
                    before_ansi.push_str(code);
                } else if col >= after_start
                    && col < after_end
                    && (after_started || code.starts_with("\x1b_"))
                {
                    result.after.push_str(code);
                }
            }
            Part::Text(chunk) => {
                for segment in graphemes(chunk) {
                    let width = grapheme_width(segment);
                    if col < before_end && col + width <= before_end {
                        result.before.push_str(&before_ansi);
                        result.before.push_str(segment);
                        result.before_width += width;
                        before_ansi.clear();
                    } else if col >= after_start
                        && col < after_end
                        && (!strict_after || col + width <= after_end)
                    {
                        if !after_started {
                            result.after.push_str(&tracker.active_codes());
                            after_started = true;
                        }
                        result.after.push_str(segment);
                        result.after_width += width;
                    }
                    col += width;
                    if col >= stop {
                        return result;
                    }
                }
            }
        }
    }
    result
}
