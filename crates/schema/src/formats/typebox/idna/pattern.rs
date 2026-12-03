use std::sync::LazyLock;

use regress::Regex;

fn unicode(pattern: &str) -> Regex {
    // INFALLIBLE: every caller passes a fixed ECMAScript pattern with Unicode escapes.
    Regex::with_flags(pattern, "u").expect("valid IDNA pattern")
}

pub(super) static COMBINING_MARK: LazyLock<Regex> = LazyLock::new(|| unicode(r"\p{M}"));
pub(super) static NONSPACING_MARK: LazyLock<Regex> = LazyLock::new(|| unicode(r"\p{Mn}"));
pub(super) static LETTER: LazyLock<Regex> = LazyLock::new(|| unicode(r"\p{L}"));
pub(super) static GREEK: LazyLock<Regex> = LazyLock::new(|| unicode(r"\p{Script=Greek}"));
pub(super) static HEBREW: LazyLock<Regex> = LazyLock::new(|| unicode(r"\p{Script=Hebrew}"));
pub(super) static JAPANESE: LazyLock<Regex> =
    LazyLock::new(|| unicode(r"[\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Han}]"));
pub(super) static ARABIC_LETTER: LazyLock<Regex> = LazyLock::new(|| {
    unicode(r"[\p{Script=Arabic}\p{Script=Syriac}\p{Script=Thaana}\p{Script=Mandaic}]")
});
pub(super) static VIRAMA: LazyLock<Regex> = LazyLock::new(|| {
    unicode(concat!(
        r"[\u{094d}\u{09cd}\u{0a4d}\u{0acd}\u{0b4d}\u{0bcd}\u{0c4d}\u{0ccd}\u{0d3b}\u{0d3c}",
        r"\u{0d4d}\u{0dca}\u{1b44}\u{1baa}\u{1bab}\u{a9c0}\u{11046}\u{1107f}\u{110b9}",
        r"\u{11133}\u{11134}\u{111c0}\u{11235}\u{1134d}\u{11442}\u{114c2}\u{115bf}\u{1163f}",
        r"\u{116b6}\u{11c3f}\u{11d44}\u{11d45}]",
    ))
});
pub(super) static PERMITTED_CATEGORY: LazyLock<Regex> = LazyLock::new(|| {
    unicode(concat!(
        r"[\p{L}\p{Nd}\p{Mn}\p{Mc}.,:/+\-",
        r"\u{00b7}\u{0375}\u{05f3}\u{05f4}\u{200c}\u{200d}\u{30fb}",
        r"\u{00df}\u{03c2}\u{06fd}\u{06fe}\u{0f0b}\u{3007}]",
    ))
});

pub(super) fn matches(pattern: &Regex, value: char) -> bool {
    pattern.find(value.encode_utf8(&mut [0; 4])).is_some()
}

pub(super) fn has_valid_hyphens(value: &str) -> bool {
    !value.starts_with('-')
        && !value.ends_with('-')
        && !value.chars().skip(2).take(2).eq(['-', '-'])
}

pub(super) fn is_ascii_ldh(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(super) fn has_non_ascii(value: &str) -> bool {
    !value.is_ascii()
}

pub(super) fn is_european_number(value: char) -> bool {
    value.is_ascii_digit() || matches!(value, '\u{06f0}'..='\u{06f9}')
}

pub(super) fn is_arabic_indic_digit(value: char) -> bool {
    matches!(value, '\u{0660}'..='\u{0669}')
}

pub(super) fn is_disallowed(value: char) -> bool {
    matches!(
        value,
        '\u{0640}' | '\u{07fa}' | '\u{302e}'..='\u{302f}' | '\u{3031}'..='\u{3035}' | '\u{303b}'
    )
}
