use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::virtual_terminal::Harness;

fn noop() -> Option<Rc<dyn Fn()>> {
    Some(Rc::new(|| {}))
}

#[test]
fn calls_the_handler_on_sigtstp_only_while_started() {
    let mut h = Harness::new(40.0, 10.0);
    let calls = Rc::new(Cell::new(0));
    let counter = calls.clone();
    h.tui
        .set_suspend_signal_handler(Some(Rc::new(move || counter.set(counter.get() + 1))));
    h.tui.start();
    assert!(h.tui.is_suspend_signal_listening());
    h.tui.handle_suspend_signal();
    assert_eq!(calls.get(), 1);

    h.tui.stop();
    assert!(!h.tui.is_suspend_signal_listening());
    h.tui.handle_suspend_signal();
    assert_eq!(calls.get(), 1);

    h.tui.start();
    assert!(h.tui.is_suspend_signal_listening());
    h.tui.stop();
}

#[test]
fn does_not_register_a_listener_before_the_first_start() {
    let mut h = Harness::new(40.0, 10.0);
    h.tui.set_suspend_signal_handler(noop());
    assert!(!h.tui.is_suspend_signal_listening());

    h.tui.start();
    assert!(h.tui.is_suspend_signal_listening());
    h.tui.stop();
}

#[test]
fn keeps_the_listener_until_stop_has_restored_the_terminal() {
    let mut h = Harness::new(40.0, 10.0);
    let counts: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let flag = h.tui.suspend_signal_listening_flag();
    let recorded = counts.clone();
    h.terminal.borrow_mut().on_stop =
        Some(Box::new(move || recorded.borrow_mut().push(flag.get())));
    h.tui.set_suspend_signal_handler(noop());
    h.tui.start();
    h.tui.stop();
    assert_eq!(*counts.borrow(), vec![true]);
    assert!(!h.tui.is_suspend_signal_listening());
}

#[test]
fn does_not_remove_the_listener_while_it_stays_needed() {
    let mut h = Harness::new(40.0, 10.0);
    h.tui.set_suspend_signal_handler(noop());
    h.tui.start();
    let (_, removals_before) = h.tui.suspend_signal_listener_changes();
    h.tui.set_suspend_signal_handler(noop());
    h.tui.start();
    let (_, removals_after) = h.tui.suspend_signal_listener_changes();
    assert_eq!(removals_after - removals_before, 0);
    assert!(h.tui.is_suspend_signal_listening());
    h.tui.stop();
}

#[test]
fn does_not_register_a_listener_twice_when_start_runs_again() {
    let mut h = Harness::new(40.0, 10.0);
    h.tui.set_suspend_signal_handler(noop());
    h.tui.start();
    h.tui.start();
    assert_eq!(h.tui.suspend_signal_listener_changes(), (1, 0));
    assert!(h.tui.is_suspend_signal_listening());
    h.tui.stop();
}

#[test]
fn applies_a_handler_set_or_cleared_while_started_immediately() {
    let mut h = Harness::new(40.0, 10.0);
    h.tui.start();
    assert!(!h.tui.is_suspend_signal_listening());

    h.tui.set_suspend_signal_handler(noop());
    assert!(h.tui.is_suspend_signal_listening());

    h.tui.set_suspend_signal_handler(None);
    assert!(!h.tui.is_suspend_signal_listening());
    h.tui.stop();
}

#[test]
fn does_not_register_a_listener_when_a_handler_is_set_while_stopped() {
    let mut h = Harness::new(40.0, 10.0);
    h.tui.start();
    h.tui.stop();
    h.tui.set_suspend_signal_handler(noop());
    assert!(!h.tui.is_suspend_signal_listening());
}
