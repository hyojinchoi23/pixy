use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use parking_lot::Mutex;
use pixy_core::core::output_guard::{OutputGuard, OutputSink};

use crate::runtime_support::MemorySink;

struct FlakySink {
    blocked_writes: AtomicUsize,
    written: Mutex<Vec<String>>,
    broken: bool,
}

impl OutputSink for FlakySink {
    fn write_stdout(&self, text: &str) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
        }
        if self
            .blocked_writes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.written.lock().push(text.to_owned());
        Ok(())
    }

    fn write_stderr(&self, _text: &str) -> io::Result<()> {
        Ok(())
    }

    fn flush_stdout(&self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn routes_plain_stdout_writes_to_stderr_only_while_stdout_is_taken_over() {
    let sink = Arc::new(MemorySink::default());
    let guard = OutputGuard::new(sink.clone());

    guard.write_stdout("before\n").unwrap();
    guard.take_over_stdout();
    assert!(guard.is_stdout_taken_over());
    guard.write_stdout("during\n").unwrap();
    guard.write_raw_stdout("raw\n").unwrap();
    guard.restore_stdout();
    assert!(!guard.is_stdout_taken_over());
    guard.write_stdout("after\n").unwrap();

    assert_eq!(sink.stdout(), "before\nraw\nafter\n");
    assert_eq!(sink.stderr(), "during\n");
}

#[test]
fn ignores_empty_raw_writes_and_keeps_call_order() {
    let sink = Arc::new(MemorySink::default());
    let guard = OutputGuard::new(sink.clone());

    guard.write_raw_stdout("").unwrap();
    guard.write_raw_stdout("a").unwrap();
    guard.write_raw_stdout("b").unwrap();

    assert_eq!(sink.stdout(), "ab");
}

#[tokio::test]
async fn retries_a_write_that_would_block_without_holding_the_caller() {
    let sink = Arc::new(FlakySink {
        blocked_writes: AtomicUsize::new(2),
        written: Mutex::default(),
        broken: false,
    });
    let guard = OutputGuard::new(sink.clone());

    guard.write_raw_stdout("line\n").unwrap();
    assert!(sink.written.lock().is_empty());
    guard.write_raw_stdout("next\n").unwrap();
    guard.wait_for_raw_stdout_backpressure().await.unwrap();

    assert_eq!(sink.written.lock().concat(), "line\nnext\n");
}

#[tokio::test(flavor = "current_thread")]
async fn lets_other_tasks_run_while_the_pipe_stays_full() {
    let sink = Arc::new(FlakySink {
        blocked_writes: AtomicUsize::new(usize::MAX),
        written: Mutex::default(),
        broken: false,
    });
    let guard = OutputGuard::new(sink.clone());

    guard.write_raw_stdout("queued\n").unwrap();
    let waiting = {
        let guard = guard.clone();
        tokio::spawn(async move { guard.wait_for_raw_stdout_backpressure().await })
    };
    let other_task_ran = tokio::spawn(async { "ran" });

    assert_eq!(other_task_ran.await.unwrap(), "ran");
    sink.blocked_writes.store(0, Ordering::SeqCst);
    waiting.await.unwrap().unwrap();
    assert_eq!(sink.written.lock().concat(), "queued\n");
}

#[tokio::test]
async fn keeps_failing_after_a_write_fails() {
    let sink = Arc::new(FlakySink {
        blocked_writes: AtomicUsize::new(0),
        written: Mutex::default(),
        broken: true,
    });
    let guard = OutputGuard::new(sink);

    let first = guard.write_raw_stdout("a").unwrap_err();
    let second = guard.write_raw_stdout("b").unwrap_err();

    assert_eq!(first.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(second.kind(), io::ErrorKind::BrokenPipe);
    assert!(guard.flush_raw_stdout().await.is_err());
    assert!(guard.wait_for_raw_stdout_backpressure().await.is_err());
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_stalled_stdout_reader_does_not_block_the_runtime() {
    use std::{io::Read, os::unix::net::UnixStream, time::Duration};

    use pixy_core::core::output_guard::StdioOutputSink;

    let (writer, mut reader) = UnixStream::pair().unwrap();
    let guard = OutputGuard::new(Arc::new(StdioOutputSink::with_stdout(false, writer)));
    let chunk = "x".repeat(1 << 16);
    let total = 64usize;
    let writes = async {
        for _ in 0..total {
            guard.write_raw_stdout(&chunk).unwrap();
            guard.wait_for_raw_stdout_backpressure().await.unwrap();
        }
        guard.flush_raw_stdout().await.unwrap();
    };
    let reading = tokio::task::spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(300));
        let mut received = 0usize;
        let mut buffer = vec![0u8; 1 << 16];
        while received < total * (1 << 16) {
            let read = reader.read(&mut buffer).unwrap();
            assert!(read > 0);
            received += read;
        }
        received
    });
    let ticking = async {
        let mut ticks = 0;
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ticks += 1;
        }
        ticks
    };
    let (ticks, (), received) = tokio::join!(ticking, writes, async { reading.await.unwrap() });
    assert_eq!(ticks, 10);
    assert_eq!(received, total * (1 << 16));
}

#[tokio::test(flavor = "current_thread")]
async fn queued_output_resumes_without_another_write() {
    let sink = Arc::new(FlakySink {
        blocked_writes: AtomicUsize::new(3),
        written: Mutex::default(),
        broken: false,
    });
    let guard = OutputGuard::new(sink.clone());

    guard.write_raw_stdout("request\n").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(sink.written.lock().concat(), "request\n");
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_stalled_stderr_reader_does_not_block_the_runtime() {
    use std::{
        io::Read,
        os::unix::net::UnixStream,
        time::{Duration, Instant},
    };

    use pixy_core::core::output_guard::StdioOutputSink;

    let (writer, mut reader) = UnixStream::pair().unwrap();
    let guard = OutputGuard::new(Arc::new(StdioOutputSink::with_streams(
        false,
        std::io::sink(),
        writer,
    )));
    let chunk = "e".repeat(1 << 16);
    let total = 8usize;

    let started = Instant::now();
    for _ in 0..total {
        guard.write_stderr(&chunk).unwrap();
    }
    assert!(started.elapsed() < Duration::from_millis(200));

    let reading = tokio::task::spawn_blocking(move || {
        std::thread::sleep(Duration::from_millis(300));
        let mut received = 0usize;
        let mut buffer = vec![0u8; 1 << 16];
        while received < total * (1 << 16) {
            let read = reader.read(&mut buffer).unwrap();
            assert!(read > 0);
            received += read;
        }
        received
    });
    let (received, ()) = tokio::join!(async { reading.await.unwrap() }, guard.flush_stderr());
    assert_eq!(received, total * (1 << 16));
}

#[test]
fn a_single_stderr_write_larger_than_the_queue_limit_is_refused() {
    use pixy_core::core::output_guard::StdioOutputSink;

    let guard = OutputGuard::new(Arc::new(StdioOutputSink::with_streams(
        false,
        std::io::sink(),
        std::io::sink(),
    )));

    assert!(guard.write_stderr(&"e".repeat(2 << 20)).is_err());
    assert!(guard.write_stderr("small\n").is_ok());
}
