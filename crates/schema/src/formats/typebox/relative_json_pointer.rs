use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static RELATIVE_JSON_POINTER: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^(?:0|[1-9][0-9]*)(?:#|(?:\/(?:[^~/]|~0|~1)*)*)$", ""));

pub fn is_relative_json_pointer(value: &str) -> bool {
    is_match(&RELATIVE_JSON_POINTER, value)
}
