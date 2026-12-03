use pixy_tui::kill_ring::{KillRing, KillRingPushOptions};

fn options(prepend: bool, accumulate: bool) -> KillRingPushOptions {
    KillRingPushOptions {
        prepend,
        accumulate,
    }
}

#[test]
fn ignores_empty_text() {
    let mut ring = KillRing::new();
    ring.push("", options(false, false));
    assert_eq!(ring.len(), 0);
    assert_eq!(ring.peek(), None);
}

#[test]
fn accumulates_forward_kills_by_appending_and_backward_kills_by_prepending() {
    let mut ring = KillRing::new();
    ring.push("foo", options(false, false));
    ring.push("bar", options(false, true));
    assert_eq!(ring.peek(), Some("foobar"));
    ring.push("baz", options(true, true));
    assert_eq!(ring.peek(), Some("bazfoobar"));
    assert_eq!(ring.len(), 1);
}

#[test]
fn accumulate_on_an_empty_ring_creates_an_entry() {
    let mut ring = KillRing::new();
    ring.push("foo", options(true, true));
    assert_eq!(ring.peek(), Some("foo"));
    assert_eq!(ring.len(), 1);
}

#[test]
fn rotate_moves_the_newest_entry_to_the_front() {
    let mut ring = KillRing::new();
    ring.push("one", options(false, false));
    ring.push("two", options(false, false));
    ring.push("three", options(false, false));
    ring.rotate();
    assert_eq!(ring.peek(), Some("two"));
    ring.rotate();
    assert_eq!(ring.peek(), Some("one"));
    ring.rotate();
    assert_eq!(ring.peek(), Some("three"));
}

#[test]
fn rotate_does_nothing_for_fewer_than_two_entries() {
    let mut ring = KillRing::new();
    ring.rotate();
    ring.push("only", options(false, false));
    ring.rotate();
    assert_eq!(ring.peek(), Some("only"));
}
