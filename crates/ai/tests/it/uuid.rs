use std::sync::{
    Arc,
    atomic::{AtomicI64, AtomicU8, Ordering},
};

use pixy_ai::utils::uuid::{MAX_UUID_V7_TIMESTAMP, UuidV7Error, UuidV7Generator};

const TIMESTAMP: i64 = 0x0123_4567_89ab;

fn parse_timestamp(uuid: &str) -> i64 {
    i64::from_str_radix(&uuid.replace('-', "")[..12], 16).expect("timestamp")
}

fn matches_uuid_v7(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    let hex = |part: &str, len: usize| {
        part.len() == len
            && part
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    parts.len() == 5
        && hex(parts[0], 8)
        && hex(parts[1], 4)
        && parts[2].starts_with('7')
        && hex(parts[2], 4)
        && parts[3].starts_with(['8', '9', 'a', 'b'])
        && hex(parts[3], 4)
        && hex(parts[4], 12)
}

fn clocked(clock: &Arc<AtomicI64>) -> UuidV7Generator {
    let clock = clock.clone();
    UuidV7Generator::with_sources(
        Arc::new(move || clock.load(Ordering::SeqCst)),
        Arc::new(|bytes| rand::fill(bytes)),
    )
}

#[test]
fn generates_ordered_uuid_v7s_while_preserving_follower_timestamps() {
    let clock = Arc::new(AtomicI64::new(TIMESTAMP));
    let mut generator = clocked(&clock);

    let first = generator.next(None).expect("first");
    let second = generator.next(None).expect("second");
    clock.store(TIMESTAMP - 1, Ordering::SeqCst);
    let after_rollback = generator.next(None).expect("rollback");
    clock.store(TIMESTAMP + 1, Ordering::SeqCst);
    let after_advance = generator.next(None).expect("advance");
    let ordinary = [first, second, after_rollback, after_advance];
    let follower_timestamp = TIMESTAMP - 1_000;
    let followers = [
        generator
            .next(Some(follower_timestamp as f64))
            .expect("follower"),
        generator
            .next(Some(follower_timestamp as f64))
            .expect("follower"),
    ];

    for id in ordinary.iter().chain(followers.iter()) {
        assert!(matches_uuid_v7(id), "{id}");
    }
    let mut sorted = ordinary.to_vec();
    sorted.sort();
    assert_eq!(ordinary.to_vec(), sorted);
    let unique: std::collections::HashSet<_> = ordinary.iter().collect();
    assert_eq!(unique.len(), ordinary.len());
    assert_eq!(
        ordinary
            .iter()
            .map(|id| parse_timestamp(id))
            .collect::<Vec<_>>(),
        vec![TIMESTAMP, TIMESTAMP, TIMESTAMP, TIMESTAMP + 1]
    );
    assert_eq!(
        followers
            .iter()
            .map(|id| parse_timestamp(id))
            .collect::<Vec<_>>(),
        vec![follower_timestamp, follower_timestamp]
    );
    assert_ne!(followers[0], followers[1]);
}

#[test]
fn uses_fresh_randomness_for_every_uuid_tail() {
    let byte = Arc::new(AtomicU8::new(0));
    let source = byte.clone();
    let mut generator = UuidV7Generator::with_sources(
        Arc::new(|| TIMESTAMP),
        Arc::new(move |bytes| bytes.fill(source.fetch_add(1, Ordering::SeqCst) + 1)),
    );

    let first = generator.next(Some(TIMESTAMP as f64)).expect("first");
    let second = generator.next(Some(TIMESTAMP as f64)).expect("second");

    assert_eq!(
        [&first[first.len() - 8..], &second[second.len() - 8..]],
        ["01010101", "02020202"]
    );
}

#[test]
fn accepts_timestamp_boundary_0() {
    assert_eq!(
        parse_timestamp(&UuidV7Generator::new().next(Some(0.0)).expect("uuid")),
        0
    );
}

#[test]
fn accepts_timestamp_boundary_281474976710655() {
    assert_eq!(
        parse_timestamp(
            &UuidV7Generator::new()
                .next(Some(MAX_UUID_V7_TIMESTAMP as f64))
                .expect("uuid")
        ),
        281_474_976_710_655
    );
}

#[test]
fn rejects_invalid_timestamp_minus_one() {
    assert_eq!(
        UuidV7Generator::new().next(Some(-1.0)),
        Err(UuidV7Error::TimestampOutOfRange)
    );
}

#[test]
fn rejects_invalid_timestamp_281474976710656() {
    assert_eq!(
        UuidV7Generator::new().next(Some(281_474_976_710_656.0)),
        Err(UuidV7Error::TimestampOutOfRange)
    );
}

#[test]
fn rejects_invalid_timestamp_1_5() {
    assert_eq!(
        UuidV7Generator::new().next(Some(1.5)),
        Err(UuidV7Error::TimestampOutOfRange)
    );
}

#[test]
fn rejects_invalid_timestamp_nan() {
    assert_eq!(
        UuidV7Generator::new().next(Some(f64::NAN)),
        Err(UuidV7Error::TimestampOutOfRange)
    );
}

#[test]
fn rejects_invalid_timestamp_infinity() {
    assert_eq!(
        UuidV7Generator::new().next(Some(f64::INFINITY)),
        Err(UuidV7Error::TimestampOutOfRange)
    );
}

#[test]
fn reports_the_original_range_error_message() {
    assert_eq!(
        UuidV7Error::TimestampOutOfRange.to_string(),
        "UUIDv7 timestamp must be an integer between 0 and 281474976710655"
    );
}
