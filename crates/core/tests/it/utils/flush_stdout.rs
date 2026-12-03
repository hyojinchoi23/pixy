use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use pixy_core::utils::flush_stdout::flush_with;

#[tokio::test]
async fn resolves_once_stdout_has_written_the_output_queued_before_it() {
    let (release, wait) = mpsc::channel::<()>();
    let started = Arc::new(AtomicBool::new(false));
    let started_in_flush = started.clone();
    let flushed = tokio::spawn(flush_with(move || {
        started_in_flush.store(true, Ordering::SeqCst);
        wait.recv().map_err(io::Error::other)
    }));
    while !started.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!flushed.is_finished());
    release.send(()).unwrap();
    flushed.await.unwrap();
}

#[tokio::test]
async fn resolves_after_the_timeout_when_stdout_never_finishes_writing() {
    let (release, wait) = mpsc::channel::<()>();
    let flushed = tokio::spawn(flush_with(move || wait.recv().map_err(io::Error::other)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!flushed.is_finished());
    flushed.await.unwrap();
    drop(release);
}
