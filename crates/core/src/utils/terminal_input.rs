use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use pixy_tui_os::{Read, sys::Console};
use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::mpsc,
};

const POLL_SLICE_MS: i32 = 50;

/// Owner of the terminal's input for one prompt. A background thread polls the terminal in short
/// slices and forwards what it reads, so dropping the input stops the reader within one slice
/// instead of leaving a blocked read that would take the next line typed into the terminal.
pub struct TerminalInput {
    chunks: mpsc::UnboundedReceiver<Vec<u8>>,
    stop: Arc<AtomicBool>,
    pending: Vec<u8>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TerminalInput {
    pub fn standard() -> io::Result<Self> {
        Self::start(Console::standard)
    }

    #[cfg(unix)]
    pub fn from_fd(fd: std::os::fd::OwnedFd) -> io::Result<Self> {
        use std::os::fd::AsFd;

        Self::start(move || {
            let output = fd.try_clone()?;
            Console::with_fds(fd.as_fd(), output.as_fd())
        })
    }

    fn start(open: impl FnOnce() -> io::Result<Console> + Send + 'static) -> io::Result<Self> {
        let (sender, chunks) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let reading = stop.clone();
        let (ready, started) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("terminal-input".into())
            .spawn(move || {
                let console = match open() {
                    Ok(console) => {
                        let _ = ready.send(Ok(()));
                        console
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let mut reader = console.reader();
                while !reading.load(Ordering::SeqCst) {
                    let bytes = match reader.read(POLL_SLICE_MS) {
                        Read::Idle => continue,
                        Read::Eof => return,
                        Read::Bytes(bytes) => bytes,
                        Read::Text(text) => text.replace('\r', "\n").into_bytes(),
                    };
                    if reading.load(Ordering::SeqCst) || sender.send(bytes).is_err() {
                        return;
                    }
                }
            })?;
        started
            .recv_timeout(Duration::from_secs(5))
            .map_err(io::Error::other)??;
        Ok(Self {
            chunks,
            stop,
            pending: Vec::new(),
            thread: Some(thread),
        })
    }
}

impl TerminalInput {
    /// Reads one line, failing with `Aborted` when `signal` fires or Ctrl+C arrives and with an
    /// `UnexpectedEof` error when the input ends first.
    pub async fn read_line(
        &mut self,
        signal: &tokio_util::sync::CancellationToken,
    ) -> Result<String, super::terminal_question::TerminalQuestionError> {
        use super::terminal_question::TerminalQuestionError;

        let mut line: Vec<u8> = std::mem::take(&mut self.pending);
        loop {
            if let Some(newline) = line.iter().position(|byte| *byte == b'\n') {
                self.pending = line.split_off(newline + 1);
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(String::from_utf8_lossy(&line).into_owned());
            }
            if line.contains(&0x03) {
                return Err(TerminalQuestionError::Aborted);
            }
            tokio::select! {
                biased;
                () = signal.cancelled() => return Err(TerminalQuestionError::Aborted),
                chunk = self.chunks.recv() => match chunk {
                    Some(bytes) => line.extend(bytes),
                    None => return Err(TerminalQuestionError::Io(io::ErrorKind::UnexpectedEof.into())),
                },
            }
        }
    }
}

impl Drop for TerminalInput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl AsyncRead for TerminalInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pending.is_empty() {
            match self.chunks.poll_recv(cx) {
                Poll::Ready(Some(bytes)) => self.pending = bytes,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
        let count = self.pending.len().min(buf.remaining());
        let rest = self.pending.split_off(count);
        buf.put_slice(&self.pending);
        self.pending = rest;
        Poll::Ready(Ok(()))
    }
}
