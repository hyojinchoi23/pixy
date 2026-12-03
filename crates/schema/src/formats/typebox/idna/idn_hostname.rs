use unicode_normalization::UnicodeNormalization;

use super::{
    format::bidi,
    label::{has_valid_length, puny::is_puny_label, unicode::is_unicode_label},
};

fn normalize_hostname(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '\u{ff01}'..='\u{ff5e}' => char::from((u32::from(ch) - 0xfee0) as u8),
            _ => ch,
        })
        .nfc()
        .filter(|ch| {
            !matches!(
                ch,
                '\u{00ad}'
                    | '\u{034f}'
                    | '\u{180b}'..='\u{180d}'
                    | '\u{200b}'
                    | '\u{fe00}'..='\u{fe0f}'
                    | '\u{e0100}'..='\u{e01ef}'
            )
        })
        .map(|ch| match ch {
            '\u{3002}' | '\u{ff0e}' | '\u{ff61}' => '.',
            _ => ch,
        })
        .collect()
}

pub fn is_idn_hostname(value: &str) -> bool {
    if value.is_empty() || value.contains(' ') {
        return false;
    }
    let normalized = normalize_hostname(value);
    if normalized.encode_utf16().count() > 253 {
        return false;
    }
    let labels = normalized.split('.');
    let has_bidi_chars = labels.clone().any(bidi::has_bidi_chars);
    labels.into_iter().all(|label| {
        has_valid_length(label)
            && (is_puny_label(label) || is_unicode_label(label))
            && (!has_bidi_chars || bidi::satisfies_bidi_rule(label))
    })
}
