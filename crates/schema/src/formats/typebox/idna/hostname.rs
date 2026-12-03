use super::label::{ascii::is_ascii_label, has_valid_length, puny::is_puny_label};

pub fn is_hostname(value: &str) -> bool {
    if value.is_empty() || value.encode_utf16().count() > 253 || value.ends_with('.') {
        return false;
    }
    value
        .split('.')
        .all(|label| has_valid_length(label) && (is_puny_label(label) || is_ascii_label(label)))
}
