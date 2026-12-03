use pixy_tui_os::time::{civil_from_days, days_from_civil, iso_from_unix_millis};

#[test]
fn formats_the_epoch() {
    assert_eq!(iso_from_unix_millis(0), "1970-01-01T00:00:00.000Z");
}

#[test]
fn formats_a_leap_day_with_milliseconds() {
    assert_eq!(
        iso_from_unix_millis(951_782_400_000 + 3_723_004),
        "2000-02-29T01:02:03.004Z"
    );
}

#[test]
fn formats_times_before_the_epoch() {
    assert_eq!(iso_from_unix_millis(-1), "1969-12-31T23:59:59.999Z");
}

#[test]
fn civil_conversion_round_trips() {
    for days in [-800_000, -1, 0, 59, 11_016, 20_000, 2_000_000] {
        let (year, month, day) = civil_from_days(days);
        assert_eq!(days_from_civil(year, month, day), days);
    }
}
