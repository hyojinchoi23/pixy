use crate::session_resources::SessionResources;

#[test]
fn remembers_marked_sessions_until_their_cleanup() {
    let resources = SessionResources::default();
    resources.mark_strict_exceeded("a");
    resources.mark_strict_exceeded("b");
    assert!(resources.strict_exceeded("a"));
    assert!(!resources.strict_exceeded("c"));

    resources.cleanup_session("a");
    assert!(!resources.strict_exceeded("a"));
    assert!(resources.strict_exceeded("b"));

    resources.cleanup_session("b");
    assert!(!resources.strict_exceeded("b"));
}

#[test]
fn drops_the_oldest_session_beyond_10_000() {
    let resources = SessionResources::default();
    for index in 0..=10_000 {
        resources.mark_strict_exceeded(&format!("session-{index}"));
    }
    assert!(!resources.strict_exceeded("session-0"));
    assert!(resources.strict_exceeded("session-1"));
    assert!(resources.strict_exceeded("session-10000"));
}
