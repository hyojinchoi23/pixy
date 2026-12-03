use crate::js::{utf16_len, utf16_slice};
use crate::utils::{graphemes, is_cjk_break, is_whitespace_char, visible_width, word_segments};
use crate::word_navigation::Segment;

pub(super) fn len16(text: &str) -> usize {
    utf16_len(text)
}

pub(super) fn slice16(text: &str, start: usize, end: usize) -> &str {
    utf16_slice(text, start, end)
}

pub(super) fn tail16(text: &str, start: usize) -> &str {
    utf16_slice(text, start, usize::MAX)
}

pub(super) fn head16(text: &str, end: usize) -> &str {
    utf16_slice(text, 0, end)
}

pub(super) fn width_of(text: &str) -> usize {
    visible_width(text) as usize
}

pub(super) fn js_trim(text: &str) -> &str {
    text.trim_matches(crate::js::whitespace)
}

pub(super) fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(crate::js::whitespace)
}

pub(super) fn first_unit(text: &str) -> Option<u16> {
    text.encode_utf16().next()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SegmentMode {
    Word,
    Grapheme,
}

pub(super) fn grapheme_segments(text: &str) -> Vec<Segment> {
    let mut index = 0;
    graphemes(text)
        .map(|grapheme| {
            let segment = Segment {
                segment: grapheme.to_string(),
                index,
                is_word_like: false,
            };
            index += utf16_len(grapheme);
            segment
        })
        .collect()
}

pub(super) fn base_word_segments(text: &str) -> Vec<Segment> {
    word_segments(text)
        .map(|segment| Segment {
            segment: segment.segment.to_string(),
            index: segment.index,
            is_word_like: segment.is_word_like,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MarkerMatch {
    pub start: usize,
    pub end: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    pub id: Option<u64>,
    pub id_text: String,
    pub suffix: Option<String>,
}

fn digits_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    at
}

fn expect(bytes: &[u8], at: usize, literal: &str) -> Option<usize> {
    let end = at + literal.len();
    (bytes.get(at..end)? == literal.as_bytes()).then_some(end)
}

fn parse_marker_at(text: &str, at: usize) -> Option<MarkerMatch> {
    let bytes = text.as_bytes();
    let id_start = expect(bytes, at, "[paste #")?;
    let id_end = digits_end(bytes, id_start);
    if id_end == id_start {
        return None;
    }
    let id_text = &text[id_start..id_end];
    let (end, suffix) = if bytes.get(id_end) == Some(&b']') {
        (id_end + 1, None)
    } else {
        let suffix_start = expect(bytes, id_end, " ")?;
        let (suffix_end, close) = if bytes.get(suffix_start) == Some(&b'+') {
            let number_end = digits_end(bytes, suffix_start + 1);
            if number_end == suffix_start + 1 {
                return None;
            }
            let after = expect(bytes, number_end, " lines")?;
            (after, after)
        } else {
            let number_end = digits_end(bytes, suffix_start);
            if number_end == suffix_start {
                return None;
            }
            let after = expect(bytes, number_end, " chars")?;
            (after, after)
        };
        let end = expect(bytes, close, "]")?;
        (end, Some(text[id_end..suffix_end].to_string()))
    };
    Some(MarkerMatch {
        start: utf16_len(&text[..at]),
        end: utf16_len(&text[..end]),
        byte_start: at,
        byte_end: end,
        id: id_text.parse::<u64>().ok(),
        id_text: id_text.to_string(),
        suffix,
    })
}

pub(super) fn find_markers(text: &str) -> Vec<MarkerMatch> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("[paste #") {
        let at = from + offset;
        match parse_marker_at(text, at) {
            Some(marker) => {
                from = marker.byte_end;
                found.push(marker);
            }
            None => from = at + 1,
        }
    }
    found
}

pub(super) fn is_paste_marker(segment: &str) -> bool {
    len16(segment) >= 10
        && parse_marker_at(segment, 0).is_some_and(|marker| marker.byte_end == segment.len())
}

pub(super) fn single_marker(segment: &str) -> Option<MarkerMatch> {
    parse_marker_at(segment, 0).filter(|marker| marker.byte_end == segment.len())
}

pub(super) fn segment_with_markers(
    text: &str,
    mode: SegmentMode,
    valid_ids: &[u64],
) -> Vec<Segment> {
    let base = match mode {
        SegmentMode::Word => base_word_segments(text),
        SegmentMode::Grapheme => grapheme_segments(text),
    };
    if valid_ids.is_empty() || !text.contains("[paste #") {
        return base;
    }
    let markers: Vec<MarkerMatch> = find_markers(text)
        .into_iter()
        .filter(|marker| marker.id.is_some_and(|id| valid_ids.contains(&id)))
        .collect();
    if markers.is_empty() {
        return base;
    }
    let mut result = Vec::new();
    let mut marker_index = 0;
    for segment in base {
        while marker_index < markers.len() && markers[marker_index].end <= segment.index {
            marker_index += 1;
        }
        match markers.get(marker_index) {
            Some(marker) if segment.index >= marker.start && segment.index < marker.end => {
                if segment.index == marker.start {
                    result.push(Segment {
                        segment: text[marker.byte_start..marker.byte_end].to_string(),
                        index: marker.start,
                        is_word_like: false,
                    });
                }
            }
            _ => result.push(segment),
        }
    }
    result
}

pub(super) fn expand_markers(text: &str, pastes: &[(u64, String)]) -> String {
    let mut result = text.to_string();
    for (paste_id, content) in pastes {
        let id_text = paste_id.to_string();
        let mut out = String::with_capacity(result.len());
        let mut copied = 0;
        for marker in find_markers(&result) {
            if marker.id_text != id_text {
                continue;
            }
            out.push_str(&result[copied..marker.byte_start]);
            out.push_str(content);
            copied = marker.byte_end;
        }
        out.push_str(&result[copied..]);
        result = out;
    }
    result
}

pub(super) fn renumber_markers(line: &str, removed_id: u64) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    for marker in find_markers(line) {
        let number = marker.id_text.parse::<f64>().unwrap_or(f64::INFINITY);
        if number <= removed_id as f64 {
            continue;
        }
        out.push_str(&line[copied..marker.byte_start]);
        out.push_str(&format!(
            "[paste #{}{}]",
            crate::js::number_string(number - 1.0),
            marker.suffix.as_deref().unwrap_or("")
        ));
        copied = marker.byte_end;
    }
    out.push_str(&line[copied..]);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChunk {
    pub text: String,
    pub start_index: usize,
    pub end_index: usize,
}

fn chunk(line: &str, start: usize, end: usize) -> TextChunk {
    TextChunk {
        text: slice16(line, start, end).to_string(),
        start_index: start,
        end_index: end,
    }
}

/// Split a line into word-wrapped chunks, breaking at word boundaries when possible and
/// falling back to character-level wrapping for words longer than the available width.
/// `pre_segmented` carries graphemes that are already marker-aware.
pub fn word_wrap_line(
    line: &str,
    max_width: i64,
    pre_segmented: Option<&[Segment]>,
) -> Vec<TextChunk> {
    if line.is_empty() || max_width <= 0 {
        return vec![TextChunk {
            text: String::new(),
            start_index: 0,
            end_index: 0,
        }];
    }
    let max_width = max_width as usize;
    let line_len = len16(line);
    if width_of(line) <= max_width {
        return vec![chunk(line, 0, line_len)];
    }

    let owned;
    let segments: &[Segment] = match pre_segmented {
        Some(segments) => segments,
        None => {
            owned = grapheme_segments(line);
            &owned
        }
    };
    let mut chunks = Vec::new();
    let mut current_width = 0usize;
    let mut chunk_start = 0usize;
    let mut wrap_opp_index: Option<usize> = None;
    let mut wrap_opp_width = 0usize;

    for (i, seg) in segments.iter().enumerate() {
        let grapheme = seg.segment.as_str();
        let g_width = width_of(grapheme);
        let char_index = seg.index;
        let is_ws = !is_paste_marker(grapheme) && is_whitespace_char(grapheme);

        if current_width + g_width > max_width {
            match wrap_opp_index {
                Some(opp) if current_width - wrap_opp_width + g_width <= max_width => {
                    chunks.push(chunk(line, chunk_start, opp));
                    chunk_start = opp;
                    current_width -= wrap_opp_width;
                }
                _ if chunk_start < char_index => {
                    chunks.push(chunk(line, chunk_start, char_index));
                    chunk_start = char_index;
                    current_width = 0;
                }
                _ => {}
            }
            wrap_opp_index = None;
        }

        if g_width > max_width {
            let sub_chunks = word_wrap_line(grapheme, max_width as i64, None);
            if let Some((last, rest)) = sub_chunks.split_last() {
                for sub in rest {
                    chunks.push(TextChunk {
                        text: sub.text.clone(),
                        start_index: char_index + sub.start_index,
                        end_index: char_index + sub.end_index,
                    });
                }
                chunk_start = char_index + last.start_index;
                current_width = width_of(&last.text);
            }
            wrap_opp_index = None;
            continue;
        }

        current_width += g_width;

        if let Some(next) = segments.get(i + 1) {
            let next_text = next.segment.as_str();
            if is_ws && (is_paste_marker(next_text) || !is_whitespace_char(next_text)) {
                wrap_opp_index = Some(next.index);
                wrap_opp_width = current_width;
            } else if !is_ws && !is_whitespace_char(next_text) {
                let is_cjk = !is_paste_marker(grapheme) && is_cjk_break(grapheme);
                let next_is_cjk = !is_paste_marker(next_text) && is_cjk_break(next_text);
                if is_cjk || next_is_cjk {
                    wrap_opp_index = Some(next.index);
                    wrap_opp_width = current_width;
                }
            }
        }
    }

    chunks.push(chunk(line, chunk_start, line_len));
    chunks
}

pub(super) fn index_of(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    let from = from.min(haystack.len());
    if needle.is_empty() {
        return Some(from);
    }
    (from..=haystack.len().checked_sub(needle.len())?)
        .find(|&at| &haystack[at..at + needle.len()] == needle)
}

pub(super) fn last_index_of(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    let last = haystack.len().checked_sub(needle.len())?;
    (0..=from.min(last))
        .rev()
        .find(|&at| &haystack[at..at + needle.len()] == needle)
}
