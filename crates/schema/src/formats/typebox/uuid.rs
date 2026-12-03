use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"^[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}$",
        "",
    )
});

pub fn is_uuid(value: &str) -> bool {
    is_match(&UUID, value)
}
