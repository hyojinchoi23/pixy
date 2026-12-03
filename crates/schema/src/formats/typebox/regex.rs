use std::sync::LazyLock;

use regress::{Flags, Regex};

use super::pattern::compile;

const MAX_REPEAT_COUNT: &str = "2147483647";
static BOUNDED_REPEAT: LazyLock<Regex> = LazyLock::new(|| compile(r"\{(\d+),(\d+)\}", ""));

pub fn is_regex(value: &str) -> bool {
    let flags = Flags {
        unicode: true,
        no_opt: true,
        ..Flags::default()
    };
    match Regex::with_flags(value, flags) {
        Ok(_) => true,
        Err(error) if error.text == "Invalid quantifier" => {
            let normalized = BOUNDED_REPEAT.replace_all_with(value, |matched| {
                if [1, 2].into_iter().all(|group| {
                    matched
                        .group(group)
                        .and_then(|range| value.get(range))
                        .is_some_and(reaches_repeat_limit)
                }) {
                    format!("{{{MAX_REPEAT_COUNT}}}")
                } else {
                    matched.as_str(value).to_owned()
                }
            });
            normalized != value && Regex::with_flags(&normalized, flags).is_ok()
        }
        Err(_) => false,
    }
}

fn reaches_repeat_limit(bound: &str) -> bool {
    let bound = bound.trim_start_matches('0');
    bound.len() > MAX_REPEAT_COUNT.len()
        || (bound.len() == MAX_REPEAT_COUNT.len() && bound >= MAX_REPEAT_COUNT)
}
