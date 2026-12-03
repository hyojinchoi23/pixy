pub mod ascii;
pub mod puny;
pub mod unicode;

pub(super) fn has_valid_length(value: &str) -> bool {
    (1..=63).contains(&value.encode_utf16().count())
}
