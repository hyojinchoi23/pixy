use std::io::Write;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

#[derive(Debug, thiserror::Error)]
pub enum TerminalQuestionError {
    #[error("The operation was aborted")]
    Aborted,
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

const CTRL_C: u8 = 0x03;

/// Read one line from `input`, failing on abort, Ctrl+C, or EOF.
/// `on_interrupt` runs on Ctrl+C or EOF, not when the caller aborts just this prompt.
pub async fn question_terminal<R, W>(
    message: &str,
    input: &mut R,
    output: &mut W,
    signal: &CancellationToken,
    on_interrupt: Option<&mut (dyn FnMut() + Send)>,
) -> Result<String, TerminalQuestionError>
where
    R: AsyncRead + Unpin,
    W: Write,
{
    if signal.is_cancelled() {
        return Err(TerminalQuestionError::Aborted);
    }
    output.write_all(message.as_bytes())?;
    output.flush()?;
    let mut line: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 1024];
    let interrupted = loop {
        let read = tokio::select! {
            biased;
            () = signal.cancelled() => return Err(TerminalQuestionError::Aborted),
            read = input.read(&mut buffer) => read?,
        };
        if read == 0 {
            break true;
        }
        let chunk = &buffer[..read];
        if chunk.contains(&CTRL_C) {
            break true;
        }
        if let Some(newline) = chunk.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&chunk[..newline]);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(String::from_utf8_lossy(&line).into_owned());
        }
        line.extend_from_slice(chunk);
    };
    if interrupted && let Some(callback) = on_interrupt {
        callback();
    }
    Err(TerminalQuestionError::Aborted)
}
