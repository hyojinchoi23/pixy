use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static JSON_POINTER_URI_FRAGMENT: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"^#(?:\/(?:[a-zA-Z0-9_\-.!$&'()*+,;:=@]|%[0-9a-fA-F]{2}|~0|~1)*)*$",
        "",
    )
});

pub fn is_json_pointer_uri_fragment(value: &str) -> bool {
    is_match(&JSON_POINTER_URI_FRAGMENT, value)
}
