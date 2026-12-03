use std::{io, sync::Arc, time::Duration};

use parking_lot::{Condvar, Mutex};

const RAW_STDOUT_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Where the raw process output goes. The caller passes one in, so output never reaches the real
/// stdout or stderr behind the session's back.
pub trait OutputSink: Send + Sync {
    fn write_stdout(&self, text: &str) -> io::Result<()>;

    fn write_stderr(&self, text: &str) -> io::Result<()>;

    fn flush_stdout(&self) -> io::Result<()>;

    /// `WouldBlock` while earlier stderr text is still queued. Sinks that write stderr directly
    /// have nothing queued.
    fn flush_stderr(&self) -> io::Result<()> {
        Ok(())
    }

    /// Writes a prefix of `bytes` without waiting and returns how many bytes it took. A full pipe
    /// is a `WouldBlock` error, not a wait. The default takes all of `bytes` through
    /// `write_stdout`, which only works for whole UTF-8 chunks.
    fn try_write_stdout(&self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.write_stdout(text)?;
        Ok(bytes.len())
    }

    fn stderr_supports_color(&self) -> bool {
        false
    }
}

const STDOUT_QUEUE_LIMIT: usize = 64 * 1024;
const STDERR_QUEUE_LIMIT: usize = 1024 * 1024;
const STDERR_FLUSH_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Default)]
struct WorkerState {
    queue: Vec<u8>,
    writing: bool,
    failure: Option<(io::ErrorKind, String)>,
    closed: bool,
}

struct OutputWorker {
    state: Mutex<WorkerState>,
    wake: Condvar,
    limit: usize,
}

impl OutputWorker {
    fn spawn(name: &str, limit: usize, mut writer: Box<dyn io::Write + Send>) -> Arc<Self> {
        let worker = Arc::new(Self {
            state: Mutex::new(WorkerState::default()),
            wake: Condvar::new(),
            limit,
        });
        let thread_worker = worker.clone();
        let spawned = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || thread_worker.run(&mut writer));
        if let Err(error) = spawned {
            worker.state.lock().failure = Some((error.kind(), error.to_string()));
        }
        worker
    }

    fn run(&self, writer: &mut (dyn io::Write + Send)) {
        loop {
            let batch = {
                let mut state = self.state.lock();
                while state.queue.is_empty() && !state.closed {
                    self.wake.wait(&mut state);
                }
                if state.queue.is_empty() {
                    return;
                }
                state.writing = true;
                std::mem::take(&mut state.queue)
            };
            let result = write_bytes_waiting(&mut *writer, &batch).and_then(|()| writer.flush());
            let mut state = self.state.lock();
            state.writing = false;
            if let Err(error) = result {
                state.failure = Some((error.kind(), error.to_string()));
                state.queue.clear();
            }
        }
    }

    fn failure(state: &WorkerState) -> io::Result<()> {
        match &state.failure {
            Some((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            None => Ok(()),
        }
    }

    fn try_write(&self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.state.lock();
        Self::failure(&state)?;
        let room = self.limit.saturating_sub(state.queue.len());
        if room == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let taken = room.min(bytes.len());
        state.queue.extend_from_slice(&bytes[..taken]);
        self.wake.notify_one();
        Ok(taken)
    }

    fn try_write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock();
        Self::failure(&state)?;
        if bytes.len() > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stderr write exceeds the queue limit",
            ));
        }
        if state.queue.len() + bytes.len() > self.limit {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        state.queue.extend_from_slice(bytes);
        self.wake.notify_one();
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        let state = self.state.lock();
        Self::failure(&state)?;
        if state.queue.is_empty() && !state.writing {
            Ok(())
        } else {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
}

struct ProcessStdout;

impl io::Write for ProcessStdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::stdout().lock().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

struct ProcessStderr;

impl io::Write for ProcessStderr {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::stderr().lock().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// The process's own stdout and stderr. Raw stdout bytes go to a dedicated writer thread through a
/// bounded queue, so a reader that stops draining the pipe stalls that thread and nothing else.
pub struct StdioOutputSink {
    stderr_color: bool,
    worker: Arc<OutputWorker>,
    stderr_worker: Arc<OutputWorker>,
}

impl StdioOutputSink {
    pub fn new(stderr_color: bool) -> Self {
        Self::with_stdout(stderr_color, ProcessStdout)
    }

    pub fn with_stdout(stderr_color: bool, stdout: impl io::Write + Send + 'static) -> Self {
        Self::with_streams(stderr_color, stdout, ProcessStderr)
    }

    pub fn with_streams(
        stderr_color: bool,
        stdout: impl io::Write + Send + 'static,
        stderr: impl io::Write + Send + 'static,
    ) -> Self {
        Self {
            stderr_color,
            worker: OutputWorker::spawn("pixy-stdout", STDOUT_QUEUE_LIMIT, Box::new(stdout)),
            stderr_worker: OutputWorker::spawn("pixy-stderr", STDERR_QUEUE_LIMIT, Box::new(stderr)),
        }
    }
}

impl Drop for StdioOutputSink {
    fn drop(&mut self) {
        for worker in [&self.worker, &self.stderr_worker] {
            worker.state.lock().closed = true;
            worker.wake.notify_one();
        }
    }
}

fn write_bytes_waiting(mut stream: impl io::Write, bytes: &[u8]) -> io::Result<()> {
    let mut remaining = bytes;
    while !remaining.is_empty() {
        match stream.write(remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if is_retryable(&error) => std::thread::sleep(RAW_STDOUT_RETRY_DELAY),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl OutputSink for StdioOutputSink {
    fn write_stdout(&self, text: &str) -> io::Result<()> {
        let mut remaining = text.as_bytes();
        while !remaining.is_empty() {
            match self.worker.try_write(remaining) {
                Ok(taken) => remaining = &remaining[taken..],
                Err(error) if is_retryable(&error) => std::thread::sleep(RAW_STDOUT_RETRY_DELAY),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn write_stderr(&self, text: &str) -> io::Result<()> {
        self.stderr_worker.try_write_all(text.as_bytes())
    }

    fn flush_stderr(&self) -> io::Result<()> {
        self.stderr_worker.flush()
    }

    fn flush_stdout(&self) -> io::Result<()> {
        self.worker.flush()
    }

    fn try_write_stdout(&self, bytes: &[u8]) -> io::Result<usize> {
        self.worker.try_write(bytes)
    }

    fn stderr_supports_color(&self) -> bool {
        self.stderr_color
    }
}

#[cfg(unix)]
fn is_retryable(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(libc::ENOBUFS)
}

#[cfg(not(unix))]
fn is_retryable(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock
}

#[derive(Default)]
struct GuardState {
    taken_over: bool,
    pending: Vec<u8>,
    pumping: bool,
    failure: Option<(io::ErrorKind, String)>,
}

/// Keeps machine-readable stdout (the JSON event stream) apart from everything else. While stdout
/// is taken over, `write_stdout` goes to stderr and only `write_raw_stdout` reaches stdout.
#[derive(Clone)]
pub struct OutputGuard {
    sink: Arc<dyn OutputSink>,
    state: Arc<Mutex<GuardState>>,
}

impl OutputGuard {
    pub fn new(sink: Arc<dyn OutputSink>) -> Self {
        Self {
            sink,
            state: Arc::default(),
        }
    }

    pub fn take_over_stdout(&self) {
        self.state.lock().taken_over = true;
    }

    pub fn restore_stdout(&self) {
        self.state.lock().taken_over = false;
    }

    pub fn is_stdout_taken_over(&self) -> bool {
        self.state.lock().taken_over
    }

    pub fn stderr_supports_color(&self) -> bool {
        self.sink.stderr_supports_color()
    }

    pub fn write_stdout(&self, text: &str) -> io::Result<()> {
        if self.is_stdout_taken_over() {
            self.write_stderr(text)
        } else {
            self.write_raw_stdout(text)
        }
    }

    pub fn write_stderr(&self, text: &str) -> io::Result<()> {
        self.sink.write_stderr(text)
    }

    pub fn write_stderr_line(&self, text: &str) -> io::Result<()> {
        self.sink.write_stderr(&format!("{text}\n"))
    }

    /// Queues the text in call order and writes what the pipe takes right now. It never waits for
    /// a full pipe; `wait_for_raw_stdout_backpressure` does that without blocking the thread.
    /// After a write fails, later writes fail with the same error and nothing more is written.
    pub fn write_raw_stdout(&self, text: &str) -> io::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let mut state = self.state.lock();
        Self::failure_of(&state)?;
        state.pending.extend_from_slice(text.as_bytes());
        if !self.drain(&mut state)? {
            self.start_pump(&mut state);
        }
        Ok(())
    }

    fn start_pump(&self, state: &mut GuardState) {
        if state.pumping {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        state.pumping = true;
        let guard = self.clone();
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(RAW_STDOUT_RETRY_DELAY).await;
                let mut state = guard.state.lock();
                let finished = guard.drain(&mut state).unwrap_or(true);
                if finished {
                    state.pumping = false;
                    return;
                }
            }
        });
    }

    fn drain(&self, state: &mut GuardState) -> io::Result<bool> {
        while !state.pending.is_empty() {
            match self.sink.try_write_stdout(&state.pending) {
                Ok(0) => {
                    return self.fail(state, io::Error::from(io::ErrorKind::WriteZero));
                }
                Ok(written) => {
                    state.pending.drain(..written.min(state.pending.len()));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if is_retryable(&error) => return Ok(false),
                Err(error) => return self.fail(state, error),
            }
        }
        Ok(true)
    }

    fn fail(&self, state: &mut GuardState, error: io::Error) -> io::Result<bool> {
        state.failure = Some((error.kind(), error.to_string()));
        state.pending.clear();
        Err(error)
    }

    /// Writes what the pipe takes right now and reports whether nothing is left queued.
    pub fn drain_raw_stdout_now(&self) -> io::Result<bool> {
        let mut state = self.state.lock();
        Self::failure_of(&state)?;
        self.drain(&mut state)
    }

    pub async fn wait_for_raw_stdout_backpressure(&self) -> io::Result<()> {
        loop {
            {
                let mut state = self.state.lock();
                Self::failure_of(&state)?;
                if self.drain(&mut state)? {
                    return Ok(());
                }
            }
            tokio::time::sleep(RAW_STDOUT_RETRY_DELAY).await;
        }
    }

    pub async fn flush_raw_stdout(&self) -> io::Result<()> {
        let result = self.flush_stdout_queue().await;
        self.flush_stderr().await;
        result
    }

    async fn flush_stdout_queue(&self) -> io::Result<()> {
        self.wait_for_raw_stdout_backpressure().await?;
        loop {
            match self.sink.flush_stdout() {
                Err(error) if is_retryable(&error) => {
                    tokio::time::sleep(RAW_STDOUT_RETRY_DELAY).await;
                }
                other => return other,
            }
        }
    }

    /// Waits for queued stderr text for at most one second, so a stalled reader cannot hold up exit.
    pub async fn flush_stderr(&self) {
        let deadline = tokio::time::Instant::now() + STDERR_FLUSH_TIMEOUT;
        while self
            .sink
            .flush_stderr()
            .is_err_and(|error| is_retryable(&error))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(RAW_STDOUT_RETRY_DELAY).await;
        }
    }

    fn failure_of(state: &GuardState) -> io::Result<()> {
        match &state.failure {
            Some((kind, message)) => Err(io::Error::new(*kind, message.clone())),
            None => Ok(()),
        }
    }
}
