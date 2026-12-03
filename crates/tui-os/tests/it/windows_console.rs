use pixy_tui_os::sys::Console;

#[test]
fn standard_console_opens_without_a_tty() {
    let console = Console::standard().unwrap();
    let _ = console.stdin_is_tty();
}

#[test]
fn local_time_reports_a_plausible_calendar_date() {
    let console = Console::standard().unwrap();
    let now = console.local_time();
    assert!(now.year >= 2024);
    assert!((1..=12).contains(&now.month));
    assert!((1..=31).contains(&now.day));
    assert!(now.hour < 24);
    assert!(now.minute < 60);
    assert!(now.second < 62);
}

#[test]
fn window_size_is_absent_or_positive() {
    let console = Console::standard().unwrap();
    if let Some((columns, rows)) = console.size() {
        assert!(columns > 0.0);
        assert!(rows > 0.0);
    }
}

#[test]
fn sigwinch_is_not_available_on_windows() {
    let console = Console::standard().unwrap();
    assert!(console.send_sigwinch_to_self().is_err());
}

#[test]
fn empty_write_succeeds() {
    let console = Console::standard().unwrap();
    assert_eq!(console.write(""), Ok(()));
}
