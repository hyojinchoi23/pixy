use pixy_tui::native_platform::Platform;
use pixy_tui::terminal::refresh_terminal_dimensions;

use crate::virtual_terminal::FakeHost;

#[test]
fn does_not_throw_when_kill_2_returns_eacces_for_self_signal() {
    let host = FakeHost::new();
    host.platform.set(Platform::Linux);
    *host.sigwinch_error.borrow_mut() = Some("kill EACCES".into());

    refresh_terminal_dimensions(&host);

    assert_eq!(host.sigwinch_calls.get(), 1);
}

#[test]
fn does_not_call_kill_on_win32() {
    let host = FakeHost::new();
    host.platform.set(Platform::Win32);

    refresh_terminal_dimensions(&host);

    assert_eq!(host.sigwinch_calls.get(), 0);
}

#[test]
fn preserves_other_error_codes() {
    let host = FakeHost::new();
    host.platform.set(Platform::Linux);
    *host.sigwinch_error.borrow_mut() = Some("kill EPERM".into());

    refresh_terminal_dimensions(&host);

    assert_eq!(host.sigwinch_calls.get(), 1);
}
