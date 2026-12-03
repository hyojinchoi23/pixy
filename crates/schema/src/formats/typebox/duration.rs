use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        concat!(
            r"^P((\d+Y(\d+M(\d+D)?)?|\d+M(\d+D)?|\d+D)(T(\d+H(\d+M(\d+S)?)?|\d+M(\d+S)?|\d+S))?|T(\d+H(\d+M(\d+S)?)?",
            r"|\d+M(\d+S)?|\d+S)|\d+W)$",
        ),
        "",
    )
});

pub fn is_duration(value: &str) -> bool {
    is_match(&DURATION, value)
}
