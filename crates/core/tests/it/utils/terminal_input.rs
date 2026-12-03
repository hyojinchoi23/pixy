#![cfg(unix)]

use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    time::Duration,
};

use pixy_core::utils::{
    terminal_input::TerminalInput,
    terminal_question::{TerminalQuestionError, question_terminal},
};
use tokio_util::sync::CancellationToken;

fn pair() -> (UnixStream, UnixStream) {
    UnixStream::pair().unwrap()
}

#[tokio::test]
async fn reads_one_answer_from_the_terminal_input() {
    let (mut typed, reader) = pair();
    let mut input = TerminalInput::from_fd(OwnedFd::from(reader)).unwrap();
    typed
        .write_all(b"https://example.test/callback\r\n")
        .unwrap();

    let answer = question_terminal(
        "Paste URL: ",
        &mut input,
        &mut Vec::new(),
        &CancellationToken::new(),
        None,
    )
    .await
    .unwrap();

    assert_eq!(answer, "https://example.test/callback");
}

#[tokio::test]
async fn a_cancelled_question_leaves_later_input_for_the_next_reader() {
    let (mut typed, reader) = pair();
    let kept = reader.try_clone().unwrap();
    let mut input = TerminalInput::from_fd(OwnedFd::from(reader)).unwrap();
    let signal = CancellationToken::new();
    let cancel = signal.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });

    let result = question_terminal("Paste URL: ", &mut input, &mut Vec::new(), &signal, None).await;
    assert!(matches!(result, Err(TerminalQuestionError::Aborted)));
    drop(input);
    tokio::time::sleep(Duration::from_millis(300)).await;

    typed.write_all(b"typed later\n").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    kept.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut left = [0u8; 32];
    let count = (&kept).read(&mut left).unwrap();
    assert_eq!(&left[..count], b"typed later\n");
}

#[tokio::test]
async fn the_next_owner_receives_a_line_sent_right_after_the_previous_one_is_dropped() {
    for round in 0..10 {
        let (mut typed, reader) = pair();
        let kept = reader.try_clone().unwrap();
        let first = TerminalInput::from_fd(OwnedFd::from(reader)).unwrap();
        drop(first);
        let line = format!("next-{round}\n");
        typed.write_all(line.as_bytes()).unwrap();

        let mut second = TerminalInput::from_fd(OwnedFd::from(kept)).unwrap();
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            question_terminal(
                "",
                &mut second,
                &mut Vec::new(),
                &CancellationToken::new(),
                None,
            ),
        )
        .await
        .expect("the line must reach the next owner")
        .unwrap();

        assert_eq!(answer, format!("next-{round}"));
    }
}
