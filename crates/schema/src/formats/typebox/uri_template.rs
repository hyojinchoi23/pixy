use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

static URI_TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        concat!(
            r#"^(?:(?:[^\x00-\x20"<>%\\^`{|}\x7f]|%[0-9a-fA-F]{2})|\{[+#./;?&=,!@|]?(?:[a-zA-Z0-9_]|%[0-9a-fA-F]{2})"#,
            r"+(?:\.(?:[a-zA-Z0-9_]|%[0-9a-fA-F]{2})+)*(?::[1-9]\d{0,3}|\*)?(?:,(?:[a-zA-Z0-9_]|%[0-9a-fA-F]{2})+(?:\.(?:[a-zA-Z0-9_]",
            r"|%[0-9a-fA-F]{2})+)*(?::[1-9]\d{0,3}|\*)?)*\})*$",
        ),
        "",
    )
});

pub fn is_uri_template(value: &str) -> bool {
    is_match(&URI_TEMPLATE, value)
}
