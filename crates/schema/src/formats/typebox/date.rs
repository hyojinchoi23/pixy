use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, decimal_capture};

const DAYS: [u16; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
static DATE: LazyLock<Regex> = LazyLock::new(|| compile(r"^(\d\d\d\d)-(\d\d)-(\d\d)$", ""));

pub fn is_date(value: &str) -> bool {
    let Some(captures) = DATE.find(value) else {
        return false;
    };
    let (Some(year), Some(month), Some(day)) = (
        decimal_capture(&captures, value, 1),
        decimal_capture(&captures, value, 2),
        decimal_capture(&captures, value, 3),
    ) else {
        return false;
    };
    let Some(&days) = DAYS.get(usize::from(month)) else {
        return false;
    };

    let leap_day = month == 2
        && year.is_multiple_of(4)
        && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    (1..=days + u16::from(leap_day)).contains(&day)
}
