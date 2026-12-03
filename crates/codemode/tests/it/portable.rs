use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use pixy_codemode::{
    AbortController, CodemodeExecuteOptions, CodemodeOutputItem, CodemodeRemote,
    CodemodeRemoteExchange, CodemodeRemoteRequest, CodemodeSandboxBaseOptions,
    CodemodeServeOptions, CodemodeTool, InlineCodemodeSandbox, InlineCodemodeSandboxOptions,
    RemoteCodemodeSandbox, RemoteCodemodeSandboxOptions,
};
use serde_json::{Value, json};

use crate::common::{error_of, remote_sandbox_counting, run, value_of, wait_until};

#[tokio::test]
async fn fails_a_script_that_computes_past_its_interrupt_budget_as_a_timeout() {
    let sandbox = InlineCodemodeSandbox::new(InlineCodemodeSandboxOptions {
        interrupt_budget: Some(1_000),
        ..InlineCodemodeSandboxOptions::default()
    })
    .expect("sandbox");
    for code in ["while (true) {}", "while (true) await null"] {
        let result = sandbox
            .execute(
                code,
                CodemodeExecuteOptions {
                    timeout_ms: Some(f64::INFINITY),
                    ..CodemodeExecuteOptions::default()
                },
            )
            .await
            .expect("execute");
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Timeout,
            "{code}"
        );
        assert_eq!(
            error.message, "Execution exceeded its interrupt budget of 1000",
            "{code}"
        );
    }
}

#[tokio::test]
async fn counts_the_budget_across_waits_on_tools() {
    let sandbox = InlineCodemodeSandbox::new(InlineCodemodeSandboxOptions {
        base: CodemodeSandboxBaseOptions {
            tools: vec![CodemodeTool::sync("tick", |_| Ok(Some(json!(1))))],
            ..CodemodeSandboxBaseOptions::default()
        },
        interrupt_budget: Some(1_000),
    })
    .expect("sandbox");
    let result = run(
        &sandbox,
        "for (;;) { for (let i = 0; i < 1e5; i++); await tools.tick(); }",
    )
    .await;
    assert_eq!(
        error_of(&result).kind,
        pixy_codemode::CodemodeErrorKind::Timeout
    );
    assert!(result.calls().len() > 1);
}

struct Taps {
    exchanges: Arc<Mutex<Vec<usize>>>,
    completed: Arc<AtomicUsize>,
}

fn recording_remote(
    base: CodemodeSandboxBaseOptions,
    serve: CodemodeServeOptions,
    interrupt_budget: Option<u64>,
) -> (RemoteCodemodeSandbox, Taps) {
    let taps = Taps {
        exchanges: Arc::new(Mutex::new(Vec::new())),
        completed: Arc::new(AtomicUsize::new(0)),
    };
    let sandbox = remote_sandbox_counting(
        base,
        serve,
        false,
        taps.exchanges.clone(),
        interrupt_budget,
        taps.completed.clone(),
    );
    (sandbox, taps)
}

#[tokio::test]
async fn runs_tools_in_the_caller_and_the_script_on_the_remote() {
    let seen: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let (sandbox, taps) = recording_remote(
        CodemodeSandboxBaseOptions {
            tools: vec![CodemodeTool::sync("add", move |args| {
                let a = args
                    .as_ref()
                    .and_then(|args| args["a"].as_i64())
                    .unwrap_or(0);
                recorder.lock().push(args);
                Ok(Some(json!(a + 1)))
            })],
            ..CodemodeSandboxBaseOptions::default()
        },
        CodemodeServeOptions::default(),
        None,
    );
    let store = json!({ "k": 1 });
    let result = sandbox
        .execute(
            "text('hi'); return await tools.add({ a: 1 })",
            CodemodeExecuteOptions {
                store: store.as_object().cloned(),
                ..CodemodeExecuteOptions::default()
            },
        )
        .await
        .expect("execute");
    assert_eq!(value_of(&result), json!(2));
    assert_eq!(result.output(), [CodemodeOutputItem::text("hi")]);
    assert_eq!(*seen.lock(), vec![Some(json!({ "a": 1 }))]);
    assert_eq!(result.calls()[0].name, "add");
    assert_eq!(
        result.calls()[0].status,
        pixy_codemode::CodemodeCallStatus::Ok
    );
    wait_until(|| taps.completed.load(Ordering::SeqCst) == 1).await;
}

#[tokio::test]
async fn batches_output_instead_of_making_one_exchange_per_line() {
    let (sandbox, taps) = recording_remote(
        CodemodeSandboxBaseOptions::default(),
        CodemodeServeOptions::default(),
        None,
    );
    let result = run(
        &sandbox,
        "for (let i = 0; i < 5000; i++) console.log(i); return 'ok'",
    )
    .await;
    assert_eq!(value_of(&result), json!("ok"));
    assert_eq!(result.output().len(), 5000);
    assert_eq!(result.output()[4999], CodemodeOutputItem::console("4999"));
    assert!(
        taps.exchanges.lock().len() <= 6,
        "{:?}",
        taps.exchanges.lock()
    );
}

#[tokio::test]
async fn caps_the_interrupt_budget_and_memory_at_the_remotes_limits() {
    let (sandbox, _taps) = recording_remote(
        CodemodeSandboxBaseOptions::default(),
        CodemodeServeOptions {
            max_interrupt_budget: Some(1_000),
            max_memory_limit_bytes: Some(8 * 1024 * 1024),
        },
        Some(1_000_000_000),
    );
    let result = run(&sandbox, "while (true) {}").await;
    let error = error_of(&result);
    assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Timeout);
    assert_eq!(
        error.message,
        "Execution exceeded its interrupt budget of 1000"
    );
    let memory = run(
        &sandbox,
        "const parts = []; for (;;) parts.push('x'.repeat(1 << 20) + parts.length);",
    )
    .await;
    assert!(!memory.is_ok());
    assert!(
        serde_json::to_string(&memory)
            .expect("json")
            .contains("out of memory")
    );
}

#[tokio::test]
async fn tells_the_remote_to_stop_when_the_caller_aborts() {
    let called = Arc::new(AtomicUsize::new(0));
    let counter = called.clone();
    let (sandbox, taps) = recording_remote(
        CodemodeSandboxBaseOptions {
            tools: vec![CodemodeTool::asynchronous("hang", move |_, _| {
                counter.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<Result<Option<Value>, String>>()
            })],
            ..CodemodeSandboxBaseOptions::default()
        },
        CodemodeServeOptions::default(),
        None,
    );
    let controller = AbortController::new();
    let pending = {
        let sandbox = sandbox.clone();
        let signal = controller.signal();
        tokio::spawn(async move {
            sandbox
                .execute(
                    "await tools.hang(); return 'never'",
                    CodemodeExecuteOptions {
                        signal: Some(signal),
                        ..CodemodeExecuteOptions::default()
                    },
                )
                .await
        })
    };
    wait_until(|| called.load(Ordering::SeqCst) == 1).await;
    controller.abort(None);
    let result = pending.await.expect("join").expect("execute");
    assert_eq!(
        error_of(&result).kind,
        pixy_codemode::CodemodeErrorKind::Aborted
    );
    wait_until(|| taps.completed.load(Ordering::SeqCst) == 1).await;
}

struct ScriptedRemote(Arc<dyn Fn() -> Result<(), String> + Send + Sync>);

impl CodemodeRemote for ScriptedRemote {
    fn execute(
        &self,
        _request: CodemodeRemoteRequest,
        _exchange: CodemodeRemoteExchange,
    ) -> BoxFuture<'static, Result<(), String>> {
        let outcome = (self.0)();
        async move { outcome }.boxed()
    }
}

fn scripted(outcome: fn() -> Result<(), String>) -> RemoteCodemodeSandbox {
    RemoteCodemodeSandbox::new(RemoteCodemodeSandboxOptions {
        base: CodemodeSandboxBaseOptions::default(),
        remote: Arc::new(move || {
            Ok(Arc::new(ScriptedRemote(Arc::new(outcome))) as Arc<dyn CodemodeRemote>)
        }),
        interrupt_budget: None,
    })
    .expect("sandbox")
}

#[tokio::test]
async fn reports_a_failing_or_vanishing_remote_as_a_sandbox_error() {
    let failing = scripted(|| Err("object reset".to_owned()));
    let result = run(&failing, "return 1").await;
    let error = error_of(&result);
    assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Sandbox);
    assert_eq!(error.message, "Remote sandbox failed: object reset");

    let silent = scripted(|| Ok(()));
    let result = run(&silent, "return 1").await;
    let error = error_of(&result);
    assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Sandbox);
    assert_eq!(
        error.message,
        "Remote sandbox returned before the script settled"
    );

    let unreachable = RemoteCodemodeSandbox::new(RemoteCodemodeSandboxOptions {
        base: CodemodeSandboxBaseOptions::default(),
        remote: Arc::new(|| Err("no binding".to_owned())),
        interrupt_budget: None,
    })
    .expect("sandbox");
    let result = run(&unreachable, "return 1").await;
    let error = error_of(&result);
    assert_eq!(error.kind, pixy_codemode::CodemodeErrorKind::Sandbox);
    assert_eq!(
        error.message,
        "Failed to reach the remote sandbox: no binding"
    );
}
