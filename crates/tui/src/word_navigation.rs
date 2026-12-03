use crate::js::{utf16_len, utf16_slice};
use crate::utils::{is_punctuation_char, is_whitespace_char, word_segments};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub segment: String,
    pub index: usize,
    pub is_word_like: bool,
}

type SegmentFn<'a> = &'a dyn Fn(&str) -> Vec<Segment>;
type AtomicFn<'a> = &'a dyn Fn(&str) -> bool;

#[derive(Clone, Copy, Default)]
pub struct WordNavigationOptions<'a> {
    pub segment: Option<SegmentFn<'a>>,
    pub is_atomic_segment: Option<AtomicFn<'a>>,
}

fn default_segments(text: &str) -> Vec<Segment> {
    word_segments(text)
        .map(|segment| Segment {
            segment: segment.segment.to_string(),
            index: segment.index,
            is_word_like: segment.is_word_like,
        })
        .collect()
}

fn segments_of(text: &str, options: &WordNavigationOptions<'_>) -> Vec<Segment> {
    match options.segment {
        Some(segment) => segment(text),
        None => default_segments(text),
    }
}

fn is_atomic(options: &WordNavigationOptions<'_>, segment: &str) -> bool {
    options
        .is_atomic_segment
        .is_some_and(|atomic| atomic(segment))
}

fn punctuation_offsets(segment: &str) -> Vec<(usize, usize)> {
    let mut offsets = Vec::new();
    let mut position = 0;
    for ch in segment.chars() {
        let width = ch.len_utf16();
        let mut buffer = [0; 4];
        if is_punctuation_char(ch.encode_utf8(&mut buffer)) {
            offsets.push((position, width));
        }
        position += width;
    }
    offsets
}

pub fn find_word_backward(text: &str, cursor: usize, options: &WordNavigationOptions<'_>) -> usize {
    if cursor == 0 {
        return 0;
    }

    let text_before_cursor = utf16_slice(text, 0, cursor);
    let mut segments = segments_of(text_before_cursor, options);
    let mut new_cursor = cursor;

    while let Some(last) = segments.last() {
        if is_atomic(options, &last.segment) || !is_whitespace_char(&last.segment) {
            break;
        }
        new_cursor -= utf16_len(&last.segment);
        segments.pop();
    }

    let Some(last) = segments.last() else {
        return new_cursor;
    };

    if is_atomic(options, &last.segment) {
        new_cursor -= utf16_len(&last.segment);
    } else if last.is_word_like {
        let length = utf16_len(&last.segment);
        match punctuation_offsets(&last.segment).last() {
            None => new_cursor -= length,
            Some((index, width)) => new_cursor -= length - (index + width),
        }
    } else {
        while let Some(last) = segments.last() {
            if is_atomic(options, &last.segment)
                || last.is_word_like
                || is_whitespace_char(&last.segment)
            {
                break;
            }
            new_cursor -= utf16_len(&last.segment);
            segments.pop();
        }
    }

    new_cursor
}

pub fn find_word_forward(text: &str, cursor: usize, options: &WordNavigationOptions<'_>) -> usize {
    let length = utf16_len(text);
    if cursor >= length {
        return length;
    }

    let text_after_cursor = utf16_slice(text, cursor, length);
    let segments = segments_of(text_after_cursor, options);
    let mut iterator = segments.iter().peekable();
    let mut new_cursor = cursor;

    while let Some(next) = iterator.peek() {
        if is_atomic(options, &next.segment) || !is_whitespace_char(&next.segment) {
            break;
        }
        new_cursor += utf16_len(&next.segment);
        iterator.next();
    }

    let Some(next) = iterator.peek() else {
        return new_cursor;
    };

    if is_atomic(options, &next.segment) {
        new_cursor += utf16_len(&next.segment);
    } else if next.is_word_like {
        new_cursor += punctuation_offsets(&next.segment)
            .first()
            .map_or_else(|| utf16_len(&next.segment), |(index, _)| *index);
    } else {
        while let Some(next) = iterator.peek() {
            if is_atomic(options, &next.segment)
                || next.is_word_like
                || is_whitespace_char(&next.segment)
            {
                break;
            }
            new_cursor += utf16_len(&next.segment);
            iterator.next();
        }
    }

    new_cursor
}
