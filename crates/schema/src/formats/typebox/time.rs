use std::sync::LazyLock;

use regress::Regex;

use super::pattern::{compile, decimal_capture};

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"^(\d\d):(\d\d):(\d\d)(?:\.\d+)?(?:([Zz])|([+-])(\d\d):(\d\d))?$",
        "",
    )
});

pub fn is_time(value: &str, strict_time_zone: Option<bool>) -> bool {
    let Some(captures) = TIME.find(value) else {
        return false;
    };
    let sign = captures.group(5).and_then(|range| value.get(range));
    if strict_time_zone.unwrap_or(true) && captures.group(4).is_none() && sign.is_none() {
        return false;
    }

    let (Some(hour), Some(minute), Some(second)) = (
        decimal_capture(&captures, value, 1),
        decimal_capture(&captures, value, 2),
        decimal_capture(&captures, value, 3),
    ) else {
        return false;
    };
    if hour > 23 || minute > 59 || second > 60 {
        return false;
    }

    let offset = if let Some(sign) = sign {
        let (Some(hours), Some(minutes)) = (
            decimal_capture(&captures, value, 6),
            decimal_capture(&captures, value, 7),
        ) else {
            return false;
        };
        if hours > 23 || minutes > 59 {
            return false;
        }
        let minutes = i32::from(hours * 60 + minutes);
        if sign == "-" { -minutes } else { minutes }
    } else {
        0
    };

    second < 60 || (i32::from(hour * 60 + minute) - offset).rem_euclid(1440) == 1439
}
