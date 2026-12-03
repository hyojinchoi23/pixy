use std::{borrow::Cow, sync::LazyLock};

use regress::Regex;

const ST: &str = r"(?:\u0007|\u001B\u005C|\u009C)";
const OSC_START: &str = r"\u001B\]";
const CSI_START: &str =
    r"(?:(?:\u001B\[|\u009B)[<=>]|[\u001B\u009B][\[\]()#;?]*)(?:\d{1,4}(?:[;:]\d{0,4})*)?";
const CSI_FINAL: &str = r"[\dA-PR-TZcf-nq-uy=><~]";
const MAX_PENDING_ANSI_LENGTH: usize = 256;

static ANSI_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    let pattern = format!("(?:{OSC_START}[\\s\\S]*?{ST})|{CSI_START}{CSI_FINAL}");
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags(&pattern, "g").expect("valid ANSI regex")
});

static UNFINISHED_ANSI_AT_END_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    let pattern =
        format!("(?:{OSC_START}(?:[^\\u0007\\u009C\\u001B]|\\u001B(?!\\\\))*|{CSI_START})$");
    // INFALLIBLE: The fixed ECMAScript pattern is compiled by regress.
    Regex::with_flags(&pattern, "").expect("valid unfinished ANSI regex")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsiSplit {
    pub complete: String,
    pub pending: String,
}

/// Split streamed text into a part that is safe to pass to `strip_ansi` now and a trailing
/// unfinished escape sequence that should be prepended to the next chunk.
pub fn split_incomplete_ansi_suffix(value: &str) -> AnsiSplit {
    if !value.contains('\u{1b}') && !value.contains('\u{9b}') {
        return AnsiSplit {
            complete: value.to_owned(),
            pending: String::new(),
        };
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    let window_start = units.len().saturating_sub(MAX_PENDING_ANSI_LENGTH);
    let window = &units[window_start..];
    let Some(found) = UNFINISHED_ANSI_AT_END_REGEX
        .find_from_ucs2(window, 0)
        .next()
    else {
        return AnsiSplit {
            complete: value.to_owned(),
            pending: String::new(),
        };
    };
    let split_at = window_start + found.start();
    AnsiSplit {
        complete: String::from_utf16_lossy(&units[..split_at]),
        pending: String::from_utf16_lossy(&units[split_at..]),
    }
}

pub fn strip_ansi(value: &str) -> Cow<'_, str> {
    if !value.contains('\u{1b}') && !value.contains('\u{9b}') {
        return Cow::Borrowed(value);
    }
    Cow::Owned(ANSI_REGEX.replace_all(value, ""))
}
