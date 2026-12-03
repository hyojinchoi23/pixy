use std::borrow::Cow;
use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};
use super::url::is_url;

const IPV_FUTURE_MATCH_MAX_LENGTH: usize = 2048;

static IPV_FUTURE: LazyLock<Regex> = LazyLock::new(|| compile(r"\[[vV][0-9a-fA-F]+\.[^\]]+\]", ""));
static INVALID_IRI_CHARS: LazyLock<Regex> = LazyLock::new(|| compile(r"[\x00-\x20<>^`{|}\\]", ""));
static INVALID_PERCENT_ENCODING: LazyLock<Regex> =
    LazyLock::new(|| compile(r"%(?![0-9a-fA-F]{2})", ""));

pub fn is_iri(value: &str) -> bool {
    !is_match(&INVALID_IRI_CHARS, value)
        && !is_match(&INVALID_PERCENT_ENCODING, value)
        && is_url(&narrow_ipv_future(value))
}

fn narrow_ipv_future(value: &str) -> Cow<'_, str> {
    if value
        .encode_utf16()
        .take(IPV_FUTURE_MATCH_MAX_LENGTH)
        .count()
        == IPV_FUTURE_MATCH_MAX_LENGTH
    {
        return Cow::Borrowed(value);
    }

    let Some(matched) = IPV_FUTURE.find(value) else {
        return Cow::Borrowed(value);
    };
    let mut narrowed = String::with_capacity(value.len());
    narrowed.push_str(&value[..matched.start()]);
    narrowed.push_str("[::1]");
    narrowed.push_str(&value[matched.end()..]);
    Cow::Owned(narrowed)
}
