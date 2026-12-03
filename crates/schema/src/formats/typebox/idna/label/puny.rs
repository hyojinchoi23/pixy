use super::super::{format::puny, pattern};
use super::unicode::is_unicode_label;

pub fn is_puny_label(value: &str) -> bool {
    if !puny::is_ace_prefixed(value) {
        return false;
    }
    let body = value[4..].to_lowercase();
    if body.rfind('-') == Some(0) {
        return false;
    }
    puny::decode(&body)
        .is_ok_and(|decoded| pattern::has_non_ascii(&decoded) && is_unicode_label(&decoded))
}
