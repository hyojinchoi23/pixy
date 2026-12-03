use pixy_core::utils::terminal_question::{TerminalQuestionError, question_terminal};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn writes_to_the_selected_output_and_cleans_up_after_an_answer() {
    let (mut writer, mut reader) = tokio::io::duplex(1024);
    let mut output: Vec<u8> = Vec::new();
    let signal = CancellationToken::new();
    let mut interrupts = 0;
    writer
        .write_all(b"https://example.test/callback\n")
        .await
        .unwrap();
    let answer = question_terminal(
        "Paste URL: ",
        &mut reader,
        &mut output,
        &signal,
        Some(&mut || interrupts += 1),
    )
    .await
    .unwrap();
    assert_eq!(answer, "https://example.test/callback");
    assert_eq!(String::from_utf8(output).unwrap(), "Paste URL: ");
    assert_eq!(interrupts, 0);
}

#[tokio::test]
async fn rejects_on_eof_without_requiring_an_interrupt_callback() {
    let (writer, mut reader) = tokio::io::duplex(1024);
    drop(writer);
    let signal = CancellationToken::new();
    let result =
        question_terminal("Paste URL: ", &mut reader, &mut Vec::new(), &signal, None).await;
    assert!(matches!(result, Err(TerminalQuestionError::Aborted)));
}

#[tokio::test]
async fn ctrl_c_rejects_the_question_and_reports_an_interrupt() {
    let (mut writer, mut reader) = tokio::io::duplex(1024);
    writer.write_all(&[0x03]).await.unwrap();
    let signal = CancellationToken::new();
    let mut interrupts = 0;
    let result = question_terminal(
        "Paste URL: ",
        &mut reader,
        &mut Vec::new(),
        &signal,
        Some(&mut || interrupts += 1),
    )
    .await;
    assert!(matches!(result, Err(TerminalQuestionError::Aborted)));
    assert_eq!(interrupts, 1);
}

#[tokio::test]
async fn caller_cancellation_does_not_report_an_interrupt() {
    let (_writer, mut reader) = tokio::io::duplex(1024);
    let signal = CancellationToken::new();
    let mut interrupts = 0;
    let canceller = signal.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        canceller.cancel();
    });
    let result = question_terminal(
        "Paste URL: ",
        &mut reader,
        &mut Vec::new(),
        &signal,
        Some(&mut || interrupts += 1),
    )
    .await;
    assert!(matches!(result, Err(TerminalQuestionError::Aborted)));
    assert_eq!(interrupts, 0);
}

#[tokio::test]
async fn rejects_an_already_aborted_prompt_and_cleans_up() {
    let (_writer, mut reader) = tokio::io::duplex(1024);
    let signal = CancellationToken::new();
    signal.cancel();
    let mut interrupts = 0;
    let result = question_terminal(
        "Paste URL: ",
        &mut reader,
        &mut Vec::new(),
        &signal,
        Some(&mut || interrupts += 1),
    )
    .await;
    assert!(matches!(result, Err(TerminalQuestionError::Aborted)));
    assert_eq!(interrupts, 0);
}
