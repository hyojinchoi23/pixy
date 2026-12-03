use pixy_mcp::abort::{AbortController, AbortSignal};

#[test]
fn a_combined_signal_follows_a_parent_aborted_while_it_was_being_built() {
    for _ in 0..200 {
        let parent = AbortController::new();
        let other = AbortController::new();
        let signals = [other.signal(), parent.signal()];
        let racer = std::thread::spawn({
            let parent = parent.clone();
            move || parent.abort_with_reason("late")
        });
        let combined = AbortSignal::any(&signals);
        racer.join().unwrap();
        assert!(combined.is_aborted());
        assert_eq!(combined.reason().as_deref(), Some("late"));
    }
}
