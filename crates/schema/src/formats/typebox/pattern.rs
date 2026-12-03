use regress::{Match, Regex};

pub(super) fn compile(pattern: &str, flags: &str) -> Regex {
    // INFALLIBLE: callers use fixed ECMAScript patterns and flags.
    Regex::with_flags(pattern, flags).expect("valid TypeBox pattern")
}

pub(super) fn is_match(pattern: &Regex, value: &str) -> bool {
    if value.is_ascii() {
        return pattern.find(value).is_some();
    }

    let units: Vec<_> = value.encode_utf16().collect();
    pattern.find_from_ucs2(&units, 0).next().is_some()
}

pub(super) fn decimal_capture(captures: &Match, value: &str, group: usize) -> Option<u16> {
    value.get(captures.group(group)?)?.parse().ok()
}
