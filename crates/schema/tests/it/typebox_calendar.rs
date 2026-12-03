use pixy_schema::formats::typebox::{date::is_date, date_time::is_date_time, time::is_time};

#[test]
fn validates_gregorian_dates() {
    assert!(is_date("0000-02-29"));
    assert!(is_date("2000-02-29"));
    assert!(!is_date("1900-02-29"));
    assert!(!is_date("2024-04-31"));
}

#[test]
fn normalizes_leap_seconds_to_utc() {
    assert!(is_time("23:59:60.25Z", None));
    assert!(is_time("00:59:60+01:00", None));
    assert!(is_time("23:58:60-00:01", None));
    assert!(!is_time("23:59:60+01:00", None));
    assert!(!is_time("23:59:59-00:60", None));
}

#[test]
fn requires_a_time_zone_by_default() {
    assert!(is_time("12:00:00", Some(false)));
    assert!(!is_time("12:00:00", None));
    assert!(is_date_time("2024-02-29t23:59:60z"));
    assert!(!is_date_time("2024-02-29T12:00:00"));
    assert!(!is_date_time("2024-02-29TT12:00:00Z"));
}
