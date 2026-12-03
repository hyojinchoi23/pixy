use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use pixy_codemode::{
    AbortController, AbortSignal, CodemodeErrorKind, CodemodeExecuteOptions, CodemodeOutputItem,
    CodemodeResult, CodemodeRunOptions, CodemodeSandbox, CodemodeSandboxBaseOptions,
    CodemodeSandboxOptions, CodemodeTool, WorkerExited,
};
use serde_json::{Value, json};

use crate::common::{error_of, value_of, wait_until};

fn hang_tool(signal_slot: Arc<Mutex<Option<AbortSignal>>>, ready: Arc<AtomicBool>) -> CodemodeTool {
    CodemodeTool::asynchronous("hang", move |_, context| {
        *signal_slot.lock() = Some(context.signal);
        ready.store(true, Ordering::SeqCst);
        std::future::pending::<Result<Option<Value>, String>>()
    })
}

#[tokio::test]
async fn does_not_start_a_worker_when_admission_is_denied() {
    let acquired = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicUsize::new(0));
    let (acquire_count, start_count) = (acquired.clone(), started.clone());
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
        acquire_worker: Some(Arc::new(move || {
            acquire_count.fetch_add(1, Ordering::SeqCst);
            Err("worker capacity exhausted".to_owned())
        })),
        on_worker_started: Some(Arc::new(move |_| {
            start_count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })),
        ..CodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    let result = sandbox
        .execute("while (true) {}", CodemodeExecuteOptions::default())
        .await
        .expect("execute");
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "worker capacity exhausted");
    assert_eq!(acquired.load(Ordering::SeqCst), 1);
    assert_eq!(started.load(Ordering::SeqCst), 0);
    sandbox.close().await;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Abort,
    Timeout,
    Close,
}

#[tokio::test]
async fn settles_abort_timeout_and_close_without_waiting_for_worker_exit() {
    for how in [How::Abort, How::Timeout, How::Close] {
        let exited: Arc<Mutex<Option<WorkerExited>>> = Arc::new(Mutex::new(None));
        let did_exit = Arc::new(AtomicBool::new(false));
        let signal_slot = Arc::new(Mutex::new(None));
        let ready = Arc::new(AtomicBool::new(false));
        let (exit_slot, exit_flag) = (exited.clone(), did_exit.clone());
        let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
            base: CodemodeSandboxBaseOptions {
                timeout_ms: Some(100.0),
                tools: vec![hang_tool(signal_slot.clone(), ready.clone())],
                ..CodemodeSandboxBaseOptions::default()
            },
            on_worker_started: Some(Arc::new(move |promise| {
                *exit_slot.lock() = Some(promise.clone());
                let flag = exit_flag.clone();
                tokio::spawn(async move {
                    promise.await;
                    flag.store(true, Ordering::SeqCst);
                });
                Ok(())
            })),
            ..CodemodeSandboxOptions::default()
        })
        .expect("sandbox");
        let controller = AbortController::new();
        let pending = {
            let sandbox = sandbox.clone();
            let signal = controller.signal();
            tokio::spawn(async move {
                sandbox
                    .execute(
                        "text(\"partial\"); await tools.hang()",
                        CodemodeExecuteOptions {
                            signal: Some(signal),
                            ..CodemodeExecuteOptions::default()
                        },
                    )
                    .await
            })
        };
        wait_until(|| ready.load(Ordering::SeqCst)).await;
        let closing = match how {
            How::Abort => {
                controller.abort(Some("cancelled".to_owned()));
                None
            }
            How::Timeout => None,
            How::Close => {
                let sandbox = sandbox.clone();
                Some(tokio::spawn(async move { sandbox.close().await }))
            }
        };
        let result: CodemodeResult = pending.await.expect("join").expect("execute");
        let error = error_of(&result);
        let expected = if how == How::Timeout {
            CodemodeErrorKind::Timeout
        } else {
            CodemodeErrorKind::Aborted
        };
        assert_eq!(error.kind, expected, "{how:?}");
        assert_eq!(
            result.output(),
            [CodemodeOutputItem::text("partial")],
            "{how:?}"
        );
        assert_eq!(result.calls()[0].name, "hang");
        assert_eq!(
            result.calls()[0].status,
            pixy_codemode::CodemodeCallStatus::Cancelled
        );
        let signal = signal_slot.lock().clone().expect("tool signal");
        wait_until(|| signal.aborted()).await;
        if let Some(closing) = closing {
            closing.await.expect("close");
        }
        sandbox.close().await;
        let exit = exited.lock().clone().expect("exit future");
        exit.await;
        wait_until(|| did_exit.load(Ordering::SeqCst)).await;
    }
}

#[tokio::test]
async fn reports_the_actual_exit_of_execute_and_start_workers() {
    let exits: Arc<Mutex<Vec<WorkerExited>>> = Arc::new(Mutex::new(Vec::new()));
    let acquired = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicUsize::new(0));
    let (exit_log, acquire_count, release_count) =
        (exits.clone(), acquired.clone(), released.clone());
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
        acquire_worker: Some(Arc::new(move || {
            acquire_count.fetch_add(1, Ordering::SeqCst);
            let release = release_count.clone();
            Ok(Box::new(move || {
                release.fetch_add(1, Ordering::SeqCst);
            }))
        })),
        on_worker_started: Some(Arc::new(move |exited| {
            exit_log.lock().push(exited);
            Ok(())
        })),
        ..CodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    let result = sandbox
        .execute("return 1", CodemodeExecuteOptions::default())
        .await
        .expect("execute");
    assert_eq!(value_of(&result), json!(1));
    let run = sandbox
        .start(
            "return 2",
            CodemodeRunOptions::new(0.0, 0, Arc::new(|_| {})),
        )
        .expect("start");
    assert_eq!(value_of(&run.result().await), json!(2));
    assert!(run.finished());
    assert_eq!(exits.lock().len(), 2);
    let pending: Vec<WorkerExited> = exits.lock().clone();
    for exit in pending {
        exit.await;
    }
    assert_eq!(acquired.load(Ordering::SeqCst), 2);
    wait_until(|| released.load(Ordering::SeqCst) == 2).await;
    sandbox.close().await;
}

#[tokio::test]
async fn requests_termination_when_on_worker_started_fails() {
    let exited: Arc<Mutex<Option<WorkerExited>>> = Arc::new(Mutex::new(None));
    let released = Arc::new(AtomicUsize::new(0));
    let (exit_slot, release_count) = (exited.clone(), released.clone());
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
        acquire_worker: Some(Arc::new(move || {
            let release = release_count.clone();
            Ok(Box::new(move || {
                release.fetch_add(1, Ordering::SeqCst);
            }))
        })),
        on_worker_started: Some(Arc::new(move |promise| {
            *exit_slot.lock() = Some(promise);
            Err("lifetime hook failed".to_owned())
        })),
        ..CodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    let result = sandbox
        .execute("while (true) {}", CodemodeExecuteOptions::default())
        .await
        .expect("execute");
    let error = error_of(&result);
    assert_eq!(error.kind, CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "lifetime hook failed");
    let exit = exited.lock().clone().expect("exit future");
    exit.await;
    wait_until(|| released.load(Ordering::SeqCst) == 1).await;
    assert_eq!(released.load(Ordering::SeqCst), 1);
    sandbox.close().await;
}

#[tokio::test]
async fn exits_promptly_after_abort_timeout_and_close_with_a_real_worker() {
    for how in [How::Abort, How::Timeout, How::Close] {
        let started = Instant::now();
        let exited: Arc<Mutex<Option<WorkerExited>>> = Arc::new(Mutex::new(None));
        let exit_slot = exited.clone();
        let controller = AbortController::new();
        let slot: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
        let sandbox_cell: Arc<Mutex<Option<CodemodeSandbox>>> = Arc::new(Mutex::new(None));
        let ready_tool = {
            let (controller, slot, sandbox_cell) =
                (controller.clone(), slot.clone(), sandbox_cell.clone());
            CodemodeTool::asynchronous("ready", move |_, _| {
                let (controller, sandbox_cell) = (controller.clone(), sandbox_cell.clone());
                if how != How::Timeout {
                    let timer = tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        match how {
                            How::Abort => controller.abort(None),
                            _ => {
                                let sandbox = sandbox_cell.lock().clone();
                                if let Some(sandbox) = sandbox {
                                    sandbox.close().await;
                                }
                            }
                        }
                    });
                    *slot.lock() = Some(timer);
                }
                async { Ok(None) }
            })
        };
        let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
            base: CodemodeSandboxBaseOptions {
                memory_limit_bytes: Some(256 * 1024 * 1024),
                tools: vec![ready_tool],
                ..CodemodeSandboxBaseOptions::default()
            },
            on_worker_started: Some(Arc::new(move |promise| {
                *exit_slot.lock() = Some(promise);
                Ok(())
            })),
            ..CodemodeSandboxOptions::default()
        })
        .expect("sandbox");
        *sandbox_cell.lock() = Some(sandbox.clone());
        let result = sandbox
            .execute(
                "await tools.ready(); while (true) {}",
                CodemodeExecuteOptions {
                    signal: Some(controller.signal()),
                    timeout_ms: Some(if how == How::Timeout {
                        300.0
                    } else {
                        f64::INFINITY
                    }),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        let settled = started.elapsed();
        let error = error_of(&result);
        let expected = if how == How::Timeout {
            CodemodeErrorKind::Timeout
        } else {
            CodemodeErrorKind::Aborted
        };
        assert_eq!(error.kind, expected, "{how:?}");
        sandbox.close().await;
        assert!(settled < Duration::from_secs(1), "{how:?}: {settled:?}");
        let exit = exited.lock().clone().expect("exit future");
        exit.await;
        assert!(
            started.elapsed() - settled < Duration::from_secs(1),
            "{how:?}"
        );
        *sandbox_cell.lock() = None;
    }
}

#[tokio::test]
async fn a_microtask_spinning_script_ends_its_thread_when_stopped() {
    let exited: Arc<Mutex<Option<WorkerExited>>> = Arc::new(Mutex::new(None));
    let exit_slot = exited.clone();
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
        on_worker_started: Some(Arc::new(move |promise| {
            *exit_slot.lock() = Some(promise);
            Ok(())
        })),
        ..CodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    let result = sandbox
        .execute(
            "while (true) await null",
            CodemodeExecuteOptions {
                timeout_ms: Some(200.0),
                ..CodemodeExecuteOptions::default()
            },
        )
        .await
        .expect("execute");
    assert_eq!(error_of(&result).kind, CodemodeErrorKind::Timeout);
    let exit = exited.lock().clone().expect("exit future");
    tokio::time::timeout(Duration::from_secs(5), exit)
        .await
        .expect("the VM thread ends after it is stopped");
}

#[tokio::test]
async fn keeps_a_dropped_execute_registered_so_close_still_stops_its_vm() {
    let signal_slot = Arc::new(Mutex::new(None));
    let ready = Arc::new(AtomicBool::new(false));
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions {
        base: CodemodeSandboxBaseOptions {
            timeout_ms: Some(60_000.0),
            tools: vec![hang_tool(signal_slot.clone(), ready.clone())],
            ..CodemodeSandboxBaseOptions::default()
        },
        ..CodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    let pending = {
        let sandbox = sandbox.clone();
        tokio::spawn(async move {
            sandbox
                .execute("await tools.hang()", CodemodeExecuteOptions::default())
                .await
        })
    };
    wait_until(|| ready.load(Ordering::SeqCst)).await;
    pending.abort();
    let _ = pending.await;
    sandbox.close().await;
    let signal = signal_slot.lock().clone().expect("tool signal");
    wait_until(|| signal.aborted()).await;
}
