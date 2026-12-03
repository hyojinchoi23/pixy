use super::super::{
    format::{bidi, puny},
    pattern,
};

fn valid_context(value: char, previous: Option<char>, next: Option<char>) -> bool {
    match value {
        '\u{00b7}' => previous == Some('l') && next == Some('l'),
        '\u{0375}' => next.is_some_and(|ch| pattern::matches(&pattern::GREEK, ch)),
        '\u{05f3}' | '\u{05f4}' => {
            previous.is_some_and(|ch| pattern::matches(&pattern::HEBREW, ch))
        }
        '\u{200c}' => {
            previous.is_some_and(|ch| !ch.is_ascii() || pattern::matches(&pattern::VIRAMA, ch))
        }
        '\u{200d}' => previous.is_some_and(|ch| pattern::matches(&pattern::VIRAMA, ch)),
        _ => true,
    }
}

pub fn is_unicode_label(value: &str) -> bool {
    if pattern::has_non_ascii(value) && puny::encode(value).encode_utf16().count() + 4 > 63 {
        return false;
    }
    if bidi::has_right_to_left_characters(value) && !bidi::satisfies_bidi_rule(value) {
        return false;
    }
    if !pattern::has_valid_hyphens(value) {
        return false;
    }

    let mut chars = value.chars().peekable();
    if chars
        .peek()
        .is_some_and(|&ch| pattern::matches(&pattern::COMBINING_MARK, ch))
    {
        return false;
    }
    let mut previous = None;
    let mut has_japanese = false;
    while let Some(ch) = chars.next() {
        if pattern::is_disallowed(ch)
            || !pattern::matches(&pattern::PERMITTED_CATEGORY, ch)
            || !valid_context(ch, previous, chars.peek().copied())
        {
            return false;
        }
        has_japanese |= pattern::matches(&pattern::JAPANESE, ch);
        previous = Some(ch);
    }
    !value.contains('\u{30fb}') || has_japanese
}
