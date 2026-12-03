use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        concat!(
            r#"^(?:[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]+)*|"(?:[^"\\]|\\[\x20-\x7e])*")"#,
            r"@(?:[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*|\[(?:[Ii][Pp][Vv]6:[a-fA-F0-9:]+",
            r"|(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])(?:\.(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])){3})\])",
            r"$",
        ),
        "",
    )
});

pub fn is_email(value: &str) -> bool {
    is_match(&EMAIL, value)
}
