use std::sync::LazyLock;

use regress::Regex;
use unicode_normalization::UnicodeNormalization;

use super::pattern::compile;

static IDN_EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        concat!(
            r"^(?:[A-Za-z0-9!#$%&'*+/=?^_`{|}~\u{0080}-\u{10FFFF}-]+(?:\.[A-Za-z0-9!#$%&'*+/=?^_`{",
            r#"|}~\u{0080}-\u{10FFFF}-]+)*|"(?:[^"\\]|\\.)*")@[\p{L}\p{N}](?:[\p{L}\p{N}-]{0,62})(?<!-)"#,
            r"(?:\.[\p{L}\p{N}](?:[\p{L}\p{N}-]{0,62})(?<!-))*$",
        ),
        "iu",
    )
});

pub fn is_idn_email(value: &str) -> bool {
    let normalized: String = value.nfc().collect();
    IDN_EMAIL.find(&normalized).is_some()
}
