use std::{sync::Arc, time::Duration};

use pixy_agent::types::{AgentToolResult, ToolExecution};
use pixy_ai::types::InputContent;
use pixy_core::extensions::codemode::{
    execute::{Admission, CodemodeEnv, CodemodeWorkerLimiter, execute_codemode, parse_max_workers},
    tool::CodemodeToolOptions,
};
use pixy_identity::ENV_CODEMODE_MAX_WORKERS;
use serde_json::json;
use tokio_util::sync::CancellationToken;

fn options(limiter: &Arc<CodemodeWorkerLimiter>, env: Option<&str>) -> CodemodeToolOptions {
    let env: Option<CodemodeEnv> = env.map(|value| {
        let value = value.to_owned();
        Arc::new(move |name: &str| (name == ENV_CODEMODE_MAX_WORKERS).then(|| value.clone()))
            as CodemodeEnv
    });
    CodemodeToolOptions {
        limiter: limiter.clone(),
        env,
        ..Default::default()
    }
}

async fn run(
    code: &str,
    signal: Option<CancellationToken>,
    options: CodemodeToolOptions,
) -> AgentToolResult {
    execute_codemode(
        ToolExecution {
            tool_call_id: "worker-admission".to_owned(),
            args: json!({ "code": code }),
            signal,
            on_update: Arc::new(|_| {}),
        },
        None,
        options,
    )
    .await
    .expect("script result")
}

fn texts(result: &AgentToolResult) -> Vec<String> {
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .collect()
}

fn failed_with(result: &AgentToolResult, fragment: &str) -> bool {
    result.is_error == Some(true) && texts(result).iter().any(|text| text.contains(fragment))
}

async fn hold(limiter: &CodemodeWorkerLimiter, count: usize, max: usize) {
    for _ in 0..count {
        assert_eq!(
            limiter.reserve(None, Duration::from_secs(1), max).await,
            Admission::Reserved
        );
    }
}

async fn settle(limiter: &CodemodeWorkerLimiter) {
    for _ in 0..200 {
        if limiter.active() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("workers still held: {}", limiter.active());
}

async fn bounds_surviving_workers(how: &str) {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    for _ in 0..2 {
        let controller = CancellationToken::new();
        let pending = tokio::spawn({
            let controller = controller.clone();
            let options = options(&limiter, None);
            let how = how.to_owned();
            async move {
                let code = match how.as_str() {
                    "timeout" => "// @options: {\"timeout_ms\": 200}\nwhile (true) {}",
                    "abort" => "while (true) {}",
                    _ => "return 1",
                };
                run(code, Some(controller), options).await
            }
        });
        if how == "abort" {
            tokio::time::sleep(Duration::from_millis(100)).await;
            controller.cancel();
        }
        let result = pending.await.expect("join");
        match how {
            "success" => assert_eq!(result.is_error, None),
            "timeout" => assert!(failed_with(&result, "Script timed out:")),
            _ => assert!(failed_with(&result, "Script aborted:")),
        }
        settle(&limiter).await;
    }

    hold(&limiter, 2, 2).await;
    let waiting = tokio::spawn({
        let options = options(&limiter, None);
        async move { run("return 3", None, options).await }
    });

    let abort_while_waiting = CancellationToken::new();
    let aborted = tokio::spawn({
        let signal = abort_while_waiting.clone();
        let options = options(&limiter, None);
        async move { run("while (true) {}", Some(signal), options).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    abort_while_waiting.cancel();
    let aborted = aborted.await.expect("join");
    assert!(failed_with(&aborted, "Script aborted:"));
    assert!(failed_with(&aborted, "The script did not start."));

    let timed_out = run(
        "// @options: {\"timeout_ms\": 50}\nreturn 1",
        None,
        options(&limiter, None),
    )
    .await;
    assert!(failed_with(
        &timed_out,
        "Execution timed out after 50 ms while waiting for a free codemode worker"
    ));

    assert!(!waiting.is_finished());
    assert_eq!(limiter.active(), 2);

    limiter.release();
    let admitted = waiting.await.expect("join");
    assert_eq!(admitted.is_error, None);
    assert!(texts(&admitted).iter().any(|text| text == "3"));
    limiter.release();
    settle(&limiter).await;
}

#[tokio::test]
async fn bounds_surviving_workers_after_timeout() {
    bounds_surviving_workers("timeout").await;
}

#[tokio::test]
async fn bounds_surviving_workers_after_abort() {
    bounds_surviving_workers("abort").await;
}

#[tokio::test]
async fn bounds_surviving_workers_after_success() {
    bounds_surviving_workers("success").await;
}

#[tokio::test]
async fn queues_a_concurrent_burst_behind_two_workers() {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    let observed = Arc::new(parking_lot::Mutex::new(0usize));
    let sampler = tokio::spawn({
        let limiter = limiter.clone();
        let observed = observed.clone();
        async move {
            loop {
                let active = limiter.active();
                {
                    let mut peak = observed.lock();
                    *peak = (*peak).max(active);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    });
    let pending: Vec<_> = (0..6)
        .map(|_| {
            let options = options(&limiter, None);
            tokio::spawn(async move { run("return 1", None, options).await })
        })
        .collect();
    for task in pending {
        assert_eq!(task.await.expect("join").is_error, None);
    }
    sampler.abort();
    assert!(*observed.lock() <= 2);
    settle(&limiter).await;
}

#[tokio::test]
async fn reads_the_limit_from_pixy_codemode_max_workers() {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    hold(&limiter, 2, 3).await;
    let admitted = run("return 1", None, options(&limiter, Some("3"))).await;
    assert_eq!(admitted.is_error, None);

    let blocked = run(
        "// @options: {\"timeout_ms\": 50}\nreturn 1",
        None,
        options(&limiter, None),
    )
    .await;
    assert!(failed_with(
        &blocked,
        "while waiting for a free codemode worker"
    ));
    limiter.release();
    limiter.release();
    settle(&limiter).await;
}

#[tokio::test]
async fn ignores_an_invalid_pixy_codemode_max_workers() {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    hold(&limiter, 2, 2).await;
    let blocked = run(
        "// @options: {\"timeout_ms\": 50}\nreturn 1",
        None,
        options(&limiter, Some("0")),
    )
    .await;
    assert!(failed_with(
        &blocked,
        "while waiting for a free codemode worker"
    ));
    limiter.release();
    let admitted = run("return 1", None, options(&limiter, Some("0"))).await;
    assert_eq!(admitted.is_error, None);
    limiter.release();
    settle(&limiter).await;
    for value in ["0", "-1", "1.5", "abc", ""] {
        assert_eq!(parse_max_workers(Some(value)), 2, "{value}");
    }
    assert_eq!(parse_max_workers(Some("3")), 3);
    assert_eq!(parse_max_workers(None), 2);
}

#[tokio::test]
async fn returns_a_granted_slot_when_the_waiting_reservation_is_dropped() {
    let limiter = Arc::new(CodemodeWorkerLimiter::new());
    hold(&limiter, 1, 1).await;
    let mut waiting = Box::pin(limiter.reserve(None, Duration::from_secs(30), 1));
    assert!(futures::poll!(&mut waiting).is_pending());
    limiter.release();
    drop(waiting);
    assert_eq!(limiter.active(), 0);
    assert_eq!(
        limiter.reserve(None, Duration::from_millis(50), 1).await,
        Admission::Reserved
    );
    limiter.release();
    settle(&limiter).await;
}
