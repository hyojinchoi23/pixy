use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static JSON_POINTER: LazyLock<Regex> = LazyLock::new(|| compile(r"^(?:\/(?:[^~/]|~0|~1)*)*$", ""));

pub fn is_json_pointer(value: &str) -> bool {
    is_match(&JSON_POINTER, value)
}
