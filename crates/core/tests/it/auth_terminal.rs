#![cfg(unix)]

use std::{io::Write, os::fd::OwnedFd, os::unix::net::UnixStream, sync::Arc};

use pixy_core::{
    cli::auth_terminal::{LoginTerminal, ProcessLoginTerminal},
    core::{
        output_guard::{OutputGuard, OutputSink},
        session_environment::SessionEnvironment,
    },
    main::console::Console,
    utils::terminal_input::TerminalInput,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct QuietSink;

impl OutputSink for QuietSink {
    fn write_stdout(&self, _text: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn write_stderr(&self, _text: &str) -> std::io::Result<()> {
        Ok(())
    }

    fn flush_stdout(&self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Setup {
    _dir: TempDir,
    input: UnixStream,
    controller: CancellationToken,
    terminal: ProcessLoginTerminal,
}

fn setup() -> Setup {
    let dir = TempDir::new().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let console = Console::new(OutputGuard::new(Arc::new(QuietSink)), &environment);
    let (near, input) = UnixStream::pair().unwrap();
    let controller = CancellationToken::new();
    let terminal = ProcessLoginTerminal::new(console, false, controller.clone(), Vec::new())
        .with_input(TerminalInput::from_fd(OwnedFd::from(near)).unwrap());
    Setup {
        _dir: dir,
        input,
        controller,
        terminal,
    }
}

#[tokio::test]
async fn rejects_and_cancels_the_login_when_stdin_closes_before_an_answer() {
    let Setup {
        _dir,
        input,
        controller,
        terminal,
    } = setup();
    drop(input);
    let answer = terminal.question("Enter domain: ", &controller).await;
    assert!(answer.is_err());
    assert!(controller.is_cancelled());
}

#[tokio::test]
async fn normal_cleanup_does_not_cancel_the_login_after_an_answer() {
    let Setup {
        _dir,
        mut input,
        controller,
        terminal,
    } = setup();
    input.write_all(b"example.com\n").unwrap();
    let answer = terminal.question("Enter domain: ", &controller).await;
    assert_eq!(answer.unwrap(), "example.com");
    assert!(!controller.is_cancelled());
}

#[tokio::test]
async fn keeps_an_answer_delivered_immediately_before_eof() {
    let Setup {
        _dir,
        mut input,
        controller,
        terminal,
    } = setup();
    input.write_all(b"example.com\n").unwrap();
    drop(input);
    let answer = terminal.question("Enter domain: ", &controller).await;
    assert_eq!(answer.unwrap(), "example.com");
    assert!(!controller.is_cancelled());
}

#[tokio::test]
async fn prompt_cancellation_does_not_cancel_the_whole_login() {
    let Setup {
        _dir,
        input: _input,
        controller,
        terminal,
    } = setup();
    let prompt = controller.child_token();
    let cancel = prompt.clone();
    let (answer, ()) = tokio::join!(terminal.question("Paste code: ", &prompt), async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        cancel.cancel();
    });
    assert!(answer.is_err());
    assert!(!controller.is_cancelled());
}
