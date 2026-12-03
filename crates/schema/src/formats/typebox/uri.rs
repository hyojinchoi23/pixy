use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, is_match};

const SCHEME: &str = r"[a-zA-Z][a-zA-Z0-9+\-.]*:";
const AUTHORITY: &str = concat!(
    r"\/\/(?:(?:[-a-zA-Z0-9._~!$&'()*+,;=:]|%[0-9a-fA-F]{2})*@)?(?:\[(?:(?:(?:[\da-fA-F]{1,4}:){6}(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}",
    r"|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))|::(?:[\da-fA-F]{1,4}:)",
    r"{5}(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))",
    r"|(?:[\da-fA-F]{1,4})?::(?:[\da-fA-F]{1,4}:){4}(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.)",
    r"{3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))|(?:(?:[\da-fA-F]{1,4}:){0,1}[\da-fA-F]{1,4})?::(?:[\da-fA-F]{1,4}:)",
    r"{3}(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))",
    r"|(?:(?:[\da-fA-F]{1,4}:){0,2}[\da-fA-F]{1,4})?::(?:[\da-fA-F]{1,4}:){2}(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d",
    r"|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))|(?:(?:[\da-fA-F]{1,4}:){0,3}[\da-fA-F]{1,4})",
    r"?::[\da-fA-F]{1,4}:(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d",
    r"|[1-9]?\d))|(?:(?:[\da-fA-F]{1,4}:){0,4}[\da-fA-F]{1,4})?::(?:[\da-fA-F]{1,4}:[\da-fA-F]{1,4}|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)",
    r"\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d))|(?:(?:[\da-fA-F]{1,4}:){0,5}[\da-fA-F]{1,4})?::[\da-fA-F]{1,4}|(?:(?:[\da-fA-F]{1,4}:)",
    r"{0,6}[\da-fA-F]{1,4})?::)|[vV][0-9a-fA-F]+\.[-a-zA-Z0-9._~!$&'()*+,;=:]+)\]|(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]",
    r"|2[0-4]\d|1\d\d|[1-9]?\d)|(?:[-a-zA-Z0-9._~!$&'()*+,;=]|%[0-9a-fA-F]{2})*)(?::\d*)?",
);
const PATH_SEGMENT: &str = r"(?:[-a-zA-Z0-9._~!$&'()*+,;=:@]|%[0-9a-fA-F]{2})";
pub(super) const QUERY_FRAGMENT: &str = r"(?:\?(?:[-a-zA-Z0-9._~!$&'()*+,;=:@/?]|%[0-9a-fA-F]{2})*)?(?:#(?:[-a-zA-Z0-9._~!$&'()*+,;=:@/?]|%[0-9a-fA-F]{2})*)?";

static URI: LazyLock<Regex> = LazyLock::new(|| {
    let absolute = absolute_pattern();
    compile(&format!("^{absolute}{QUERY_FRAGMENT}$"), "")
});

pub(super) fn absolute_pattern() -> String {
    format!("{SCHEME}{}", path_pattern(PATH_SEGMENT))
}

pub(super) fn path_pattern(first_segment: &str) -> String {
    let tail = format!(r"(?:\/{PATH_SEGMENT}*)*");
    format!(r"(?:{AUTHORITY}{tail}|\/(?:{PATH_SEGMENT}+{tail})?|{first_segment}+{tail})?")
}

pub fn is_uri(value: &str) -> bool {
    is_match(&URI, value)
}
