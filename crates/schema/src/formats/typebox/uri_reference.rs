use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};
use super::uri::{QUERY_FRAGMENT, absolute_pattern, path_pattern};

const NO_SCHEME_PATH_SEGMENT: &str = r"(?:[-a-zA-Z0-9._~!$&'()*+,;=@]|%[0-9a-fA-F]{2})";

static URI_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    let absolute = absolute_pattern();
    let relative = path_pattern(NO_SCHEME_PATH_SEGMENT);
    compile(&format!("^(?:{absolute}|{relative}){QUERY_FRAGMENT}$"), "")
});

pub fn is_uri_reference(value: &str) -> bool {
    is_match(&URI_REFERENCE, value)
}
