use std::sync::LazyLock;

use regress::Regex;
use url::Url;

use super::pattern::{compile, is_match};
use super::url::can_parse;

static INVALID_IRI_CHARS: LazyLock<Regex> =
    LazyLock::new(|| compile(r"[\x00-\x20\x7F\\]|%(?![0-9a-fA-F]{2})", ""));
static MALFORMED_SCHEME: LazyLock<Regex> =
    LazyLock::new(|| compile(r"^[a-zA-Z][a-zA-Z0-9+\-.]*\/\/", ""));
static BASE_URL: LazyLock<Url> = LazyLock::new(|| {
    // INFALLIBLE: the fixed HTTP base has a valid scheme and host.
    Url::parse("http://example.com").expect("valid IRI reference base")
});

pub fn is_iri_reference(value: &str) -> bool {
    if is_match(&INVALID_IRI_CHARS, value) || is_match(&MALFORMED_SCHEME, value) {
        return false;
    }
    if value.starts_with("///") {
        let authority = value.trim_start_matches('/');
        return can_parse(&format!("//{authority}"), Some(&BASE_URL));
    }
    can_parse(value, Some(&BASE_URL))
}
