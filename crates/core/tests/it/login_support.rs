#[cfg(unix)]
use std::time::Duration;

use pixy_core::utils::console_echo::EchoGuard;
#[cfg(unix)]
use tokio_util::sync::CancellationToken;

#[test]
fn refuses_to_hide_input_when_the_terminal_cannot() {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return;
    }
    assert!(EchoGuard::disable().is_err());
}

#[cfg(unix)]
#[test]
fn starts_the_browser_with_only_the_session_environment() {
    use pixy_core::utils::open_browser::browser_launcher;
    let mut command = browser_launcher("/usr/bin/env", &[], &[("ONLY".to_owned(), "1".to_owned())]);
    let output = command.output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "ONLY=1\n");
}

#[cfg(unix)]
#[tokio::test]
async fn stops_waiting_for_a_line_when_the_login_is_cancelled() {
    use std::os::fd::OwnedFd;

    use pixy_core::utils::terminal_input::TerminalInput;

    let (_typed, reader) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut input = TerminalInput::from_fd(OwnedFd::from(reader)).unwrap();
    let signal = CancellationToken::new();
    let cancel = signal.clone();
    let canceller = async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(input.read_line(&signal), canceller)
    })
    .await
    .unwrap();
    assert!(result.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn returns_the_line_the_reader_produced() {
    use std::{io::Write, os::fd::OwnedFd};

    use pixy_core::utils::terminal_input::TerminalInput;

    let (mut typed, reader) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut input = TerminalInput::from_fd(OwnedFd::from(reader)).unwrap();
    typed.write_all(b"typed\r\n").unwrap();
    let line = input.read_line(&CancellationToken::new()).await.unwrap();
    assert_eq!(line, "typed");
}
