use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static IPV4: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$",
        "",
    )
});

pub fn is_ipv4(value: &str) -> bool {
    is_match(&IPV4, value)
}
