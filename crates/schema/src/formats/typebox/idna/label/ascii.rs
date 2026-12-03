use super::super::pattern;

pub fn is_ascii_label(value: &str) -> bool {
    pattern::is_ascii_ldh(value) && pattern::has_valid_hyphens(value)
}
