use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use pixy_codemode::{
    AbortController, AbortSignal, CodemodeCallStatus, CodemodeCallTarget, CodemodeDeclaredGlobal,
    CodemodeDeclaredTool, CodemodeExecuteOptions, CodemodeHostCall, CodemodeOutcome,
    CodemodeOutputItem, CodemodeResult, CodemodeRun, CodemodeRunOptions, CodemodeSandbox,
    CodemodeSandboxBase, CodemodeSandboxBaseOptions, CodemodeSandboxOptions,
};
use serde_json::{Value, json};

use crate::common::{
    Backend, DETERMINISTIC_BUDGET, deterministic_sandbox, error_of, value_of, wait_until,
};

const STARTED_AT: f64 = 1_768_471_200_000.0;
const PINNED_SEED_ZERO: [f64; 2] = [0.6711372530266764, 0.7258461452833667];
const PINNED_FIRST_RANDOM: f64 = 0.34227450605335275;

const BACKENDS: [Backend; 2] = [Backend::Worker, Backend::Remote];

type Answer = fn(&CodemodeHostCall) -> CodemodeOutcome;

struct Recorded {
    run: CodemodeRun,
    calls: Arc<Mutex<Vec<CodemodeHostCall>>>,
    idles: Arc<Mutex<Vec<(u64, u64)>>>,
    events: Arc<Mutex<Vec<String>>>,
    fingerprint: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
struct StartOptions {
    started_at: Option<f64>,
    seed: Option<u32>,
    tools: Option<Vec<CodemodeDeclaredTool>>,
    globals: Vec<CodemodeDeclaredGlobal>,
    answer: Option<Answer>,
    signal: Option<AbortSignal>,
}

fn echo_answer(call: &CodemodeHostCall) -> CodemodeOutcome {
    CodemodeOutcome::Ok {
        value: call.args.clone(),
    }
}

fn tool(name: &str) -> CodemodeDeclaredTool {
    CodemodeDeclaredTool {
        name: name.to_owned(),
        ..CodemodeDeclaredTool::default()
    }
}

fn start(sandbox: &CodemodeSandboxBase, code: &str, options: StartOptions) -> Recorded {
    let calls: Arc<Mutex<Vec<CodemodeHostCall>>> = Arc::new(Mutex::new(Vec::new()));
    let idles: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fingerprint: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<CodemodeHostCall>();
    let answer = options.answer.unwrap_or(echo_answer);

    let call_log = calls.clone();
    let call_events = events.clone();
    let mut run_options = CodemodeRunOptions::new(
        options.started_at.unwrap_or(STARTED_AT),
        options.seed.unwrap_or(1),
        Arc::new(move |call: CodemodeHostCall| {
            call_log.lock().push(call.clone());
            call_events.lock().push(format!("call {}", call.id));
            if call.name == "wait" {
                return;
            }
            let _ = sender.send(call);
        }),
    );
    run_options.tools = options
        .tools
        .unwrap_or_else(|| vec![tool("echo"), tool("wait")]);
    run_options.globals = options.globals;
    run_options.timeout_ms = Some(20_000.0);
    run_options.signal = options.signal;
    let started_fingerprint = fingerprint.clone();
    let started_events = events.clone();
    run_options.on_started = Some(Arc::new(move |value| {
        *started_fingerprint.lock() = Some(value);
        started_events.lock().push("started".to_owned());
    }));
    let idle_log = idles.clone();
    let idle_events = events.clone();
    run_options.on_idle = Some(Arc::new(move |seq, issued| {
        idle_log.lock().push((seq, issued));
        idle_events.lock().push(format!("idle {seq}"));
    }));
    let run = sandbox.start(code, run_options).expect("start");
    let driver = run.clone();
    tokio::spawn(async move {
        let mut seq = 0u64;
        while let Some(call) = receiver.recv().await {
            seq += 1;
            let _ = driver.deliver(
                seq,
                STARTED_AT + 1000.0 * seq as f64,
                call.id,
                answer(&call),
            );
        }
    });
    Recorded {
        run,
        calls,
        idles,
        events,
        fingerprint,
    }
}

fn plain_options() -> CodemodeSandboxBaseOptions {
    CodemodeSandboxBaseOptions::default()
}

fn timeless(result: &CodemodeResult) -> Value {
    json!({
        "value": result.value(),
        "output": result.output(),
        "calls": result.calls().iter().map(|call| json!([call.name, format!("{:?}", call.status)])).collect::<Vec<_>>(),
    })
}

fn ok_null(run: &CodemodeRun, seq: u64, now: f64, id: u32) {
    run.deliver(
        seq,
        now,
        id,
        CodemodeOutcome::Ok {
            value: Some(Value::Null),
        },
    )
    .expect("deliver");
}

#[tokio::test]
async fn makes_the_same_calls_and_output_for_the_same_start_seed_and_results() {
    let code = "
        const values = [Date.now(), performance.now(), Math.random(), Math.random(), new Date().toISOString()];
        const first = await tools.echo(values);
        text(JSON.stringify([Date.now(), performance.now(), Math.random()]));
        return await tools.echo(first.concat(Math.random()));
    ";
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let one = start(&sandbox, code, StartOptions::default());
        let two = start(&sandbox, code, StartOptions::default());
        let (a, b) = (one.run.result().await, two.run.result().await);
        assert_eq!(timeless(&a), timeless(&b), "{backend:?}");
        assert_eq!(*one.calls.lock(), *two.calls.lock(), "{backend:?}");
        let first_args = one.calls.lock()[0].args.clone().expect("args");
        let numbers = first_args.as_array().expect("array");
        assert_eq!(
            [numbers[0].as_f64(), numbers[1].as_f64()],
            [Some(STARTED_AT), Some(0.0)],
            "{backend:?}"
        );
        assert_eq!(numbers[4], json!("2026-01-15T10:00:00.000Z"));
        let printed = match &a.output()[0] {
            CodemodeOutputItem::Text { text, .. } => {
                serde_json::from_str::<Vec<f64>>(text).expect("numbers")
            }
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(printed[..2], [STARTED_AT + 1000.0, 1000.0], "{backend:?}");
        let random = numbers[2].as_f64().expect("random");
        assert_eq!(random, PINNED_FIRST_RANDOM, "{backend:?}");

        let later = start(
            &sandbox,
            code,
            StartOptions {
                started_at: Some(STARTED_AT + 5000.0),
                ..StartOptions::default()
            },
        );
        let reseeded = start(
            &sandbox,
            code,
            StartOptions {
                seed: Some(2),
                ..StartOptions::default()
            },
        );
        later.run.result().await;
        reseeded.run.result().await;
        assert_eq!(
            later.calls.lock()[0].args.as_ref().expect("args")[2].as_f64(),
            Some(random)
        );
        assert_ne!(
            reseeded.calls.lock()[0].args.as_ref().expect("args")[2].as_f64(),
            Some(random)
        );
        let zero = start(
            &sandbox,
            "return [Math.random(), Math.random()]",
            StartOptions {
                seed: Some(0),
                ..StartOptions::default()
            },
        );
        let zero_result = zero.run.result().await;
        assert_eq!(
            value_of(&zero_result),
            json!(PINNED_SEED_ZERO),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn runs_in_utc_and_without_weak_ref_or_finalization_registry() {
    let code = "return [new Date(0).getHours(), new Date(0).getTimezoneOffset(), typeof WeakRef, typeof FinalizationRegistry]";
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(&sandbox, code, StartOptions::default());
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!([0, 0, "undefined", "undefined"]),
            "{backend:?}"
        );
        let plain = sandbox
            .execute(code, CodemodeExecuteOptions::default())
            .await
            .expect("execute");
        let values = value_of(&plain);
        assert_eq!(values[2], json!("function"), "{backend:?}");
        assert_eq!(values[3], json!("function"), "{backend:?}");
    }
}

#[tokio::test]
async fn applies_results_in_seq_order_whatever_order_they_are_delivered_in() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "const order = [];
             await Promise.all([tools.wait(\"a\").then(() => order.push(\"a\")), tools.wait(\"b\").then(() => order.push(\"b\"))]);
             return order;",
            StartOptions::default(),
        );
        wait_until(|| recorded.calls.lock().len() == 2 && recorded.idles.lock().len() == 1).await;
        let (a, b) = {
            let calls = recorded.calls.lock();
            (calls[0].id, calls[1].id)
        };
        ok_null(&recorded.run, 2, STARTED_AT + 2000.0, a);
        ok_null(&recorded.run, 1, STARTED_AT + 1000.0, b);
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!(["b", "a"]),
            "{backend:?}"
        );
        assert_eq!(*recorded.idles.lock(), [(0, 2), (1, 2)], "{backend:?}");
    }
}

#[tokio::test]
async fn reports_the_fingerprint_before_any_call_and_the_calls_issued_after_each_result() {
    for backend in BACKENDS {
        let with_memory = |bytes: usize| CodemodeSandboxBaseOptions {
            memory_limit_bytes: Some(bytes),
            ..CodemodeSandboxBaseOptions::default()
        };
        let sandbox = deterministic_sandbox(backend, with_memory(64 * 1024 * 1024), false);
        let recorded = start(
            &sandbox,
            "await tools.echo(1); await Promise.all([tools.echo(2), tools.echo(3)]);",
            StartOptions::default(),
        );
        assert!(recorded.run.result().await.is_ok(), "{backend:?}");
        assert_eq!(
            recorded.events.lock()[..3],
            ["started", "call 1", "idle 0"],
            "{backend:?}"
        );
        assert_eq!(
            *recorded.idles.lock(),
            [(0, 1), (1, 3), (2, 3)],
            "{backend:?}"
        );
        let described: Vec<_> = recorded
            .calls
            .lock()
            .iter()
            .map(|call| (call.id, call.target, call.name.clone(), call.args.clone()))
            .collect();
        assert_eq!(
            described,
            [
                (
                    1,
                    CodemodeCallTarget::Tool,
                    "echo".to_owned(),
                    Some(json!(1))
                ),
                (
                    2,
                    CodemodeCallTarget::Tool,
                    "echo".to_owned(),
                    Some(json!(2))
                ),
                (
                    3,
                    CodemodeCallTarget::Tool,
                    "echo".to_owned(),
                    Some(json!(3))
                ),
            ]
        );
        let fingerprint = recorded.fingerprint.lock().clone().expect("fingerprint");
        let parts: Vec<&str> = fingerprint.split(", ").collect();
        assert_eq!(parts.len(), 7, "{fingerprint}");
        assert_eq!(parts[0], "rquickjs");
        assert!(parts[1].starts_with("quickjs-ng "), "{fingerprint}");
        let prelude = parts[2].strip_prefix("prelude ").expect("prelude");
        assert!(
            prelude.len() == 8 && prelude.chars().all(|c| c.is_ascii_hexdigit()),
            "{fingerprint}"
        );
        assert!(parts[3].starts_with("deterministic "), "{fingerprint}");
        assert!(parts[4].starts_with("stack "), "{fingerprint}");
        assert_eq!(parts[5], "heap 67108864", "{fingerprint}");
        if backend == Backend::Remote {
            assert_eq!(parts[6], format!("budget {DETERMINISTIC_BUDGET}"));
        } else {
            assert_eq!(parts[6], "budget none");
        }

        let same = start(&sandbox, "return 1", StartOptions::default());
        let other_sandbox = deterministic_sandbox(backend, with_memory(32 * 1024 * 1024), false);
        let other = start(&other_sandbox, "return 1", StartOptions::default());
        same.run.result().await;
        other.run.result().await;
        assert_eq!(same.fingerprint.lock().clone(), Some(fingerprint.clone()));
        assert_ne!(other.fingerprint.lock().clone(), Some(fingerprint));
    }
}

#[tokio::test]
async fn numbers_calls_to_globals_with_tools_and_answers_errors_as_rejections() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "const found = await search(\"x\", 2);
             try { await tools.echo(\"fail\"); } catch (error) { text(error.message); }
             return found;",
            StartOptions {
                globals: vec![CodemodeDeclaredGlobal {
                    name: "search".to_owned(),
                    spread: true,
                }],
                answer: Some(|call| {
                    if call.args == Some(json!("fail")) {
                        CodemodeOutcome::Err {
                            message: "no".to_owned(),
                            properties: None,
                        }
                    } else if call.name == "search" {
                        CodemodeOutcome::Ok {
                            value: Some(json!(["found"])),
                        }
                    } else {
                        CodemodeOutcome::Ok {
                            value: call.args.clone(),
                        }
                    }
                }),
                ..StartOptions::default()
            },
        );
        let result = recorded.run.result().await;
        let calls = recorded.calls.lock().clone();
        assert_eq!(
            calls[0],
            CodemodeHostCall {
                id: 1,
                target: CodemodeCallTarget::Global,
                name: "search".to_owned(),
                args: Some(json!(["x", 2]))
            },
            "{backend:?}"
        );
        assert_eq!(value_of(&result), json!(["found"]), "{backend:?}");
        assert_eq!(result.output(), [CodemodeOutputItem::text("no")]);
        assert_eq!(
            (calls[1].id, calls[1].target, calls[1].name.as_str()),
            (2, CodemodeCallTarget::Tool, "echo")
        );
        assert_eq!(recorded.idles.lock()[..2], [(0, 1), (1, 2)]);
        assert_eq!(result.calls()[0].name, "echo");
        assert_eq!(result.calls()[0].status, CodemodeCallStatus::Error);
    }
}

#[tokio::test]
async fn keeps_the_clock_monotonic_and_rejects_a_clock_value_that_is_not_finite() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "const before = Date.now(); await tools.wait(1); return [before, Date.now(), performance.now()]",
            StartOptions::default(),
        );
        wait_until(|| recorded.calls.lock().len() == 1).await;
        let error = recorded
            .run
            .deliver(
                1,
                f64::NAN,
                1,
                CodemodeOutcome::Ok {
                    value: Some(Value::Null),
                },
            )
            .expect_err("not finite");
        assert!(error.message.contains("not a finite number"), "{error}");
        ok_null(&recorded.run, 1, STARTED_AT - 2000.0, 1);
        let value = value_of(&recorded.run.result().await);
        let readings: Vec<Option<f64>> = value
            .as_array()
            .expect("array")
            .iter()
            .map(Value::as_f64)
            .collect();
        assert_eq!(
            readings,
            [Some(STARTED_AT), Some(STARTED_AT), Some(0.0)],
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn reports_the_result_the_vm_was_processing_when_the_script_ended() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let returned = start(
            &sandbox,
            "await tools.echo(1); return await tools.echo(2)",
            StartOptions::default(),
        );
        let thrown = start(
            &sandbox,
            "await tools.echo(1); await Promise.all([tools.echo(2), tools.echo(3)]); throw new Error('x')",
            StartOptions::default(),
        );
        let first = start(&sandbox, "return 1", StartOptions::default());
        let during =
            |result: &CodemodeResult| result.during().map(|during| (during.seq, during.issued));
        let returned = returned.run.result().await;
        assert!(
            returned.is_ok() && value_of(&returned) == json!(2),
            "{backend:?}"
        );
        assert_eq!(during(&returned), Some((2, 2)), "{backend:?}");
        let thrown = thrown.run.result().await;
        assert!(!thrown.is_ok());
        assert_eq!(during(&thrown), Some((3, 3)), "{backend:?}");
        let first = first.run.result().await;
        assert!(first.is_ok());
        assert_eq!(during(&first), Some((0, 0)), "{backend:?}");
        let plain = sandbox
            .execute("return 1", CodemodeExecuteOptions::default())
            .await
            .expect("execute");
        assert_eq!(plain.during(), None);
    }
}

#[tokio::test]
async fn rejects_with_an_error_carrying_the_answers_properties() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "try { await tools.echo(1); } catch (e) { return [e instanceof Error, e.message, e.name, e.structuredOutput]; }",
            StartOptions {
                answer: Some(|_| CodemodeOutcome::Err {
                    message: "denied".to_owned(),
                    properties: Some(
                        json!({ "structuredOutput": { "code": 7 }, "name": "Ignored", "message": "ignored" }),
                    ),
                }),
                ..StartOptions::default()
            },
        );
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!([true, "denied", "Error", { "code": 7 }]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn rejects_rejection_properties_that_are_not_an_object_and_tools_sharing_a_script_name() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "return await tools.wait(1)",
            StartOptions::default(),
        );
        wait_until(|| recorded.calls.lock().len() == 1).await;
        for properties in [Value::Null, json!([1])] {
            let error = recorded
                .run
                .deliver(
                    1,
                    STARTED_AT,
                    1,
                    CodemodeOutcome::Err {
                        message: "x".to_owned(),
                        properties: Some(properties),
                    },
                )
                .expect_err("not an object");
            assert!(error.message.contains("not an object"), "{error}");
        }
        recorded
            .run
            .deliver(
                1,
                STARTED_AT,
                1,
                CodemodeOutcome::Ok {
                    value: Some(json!(1)),
                },
            )
            .expect("deliver");
        assert_eq!(value_of(&recorded.run.result().await), json!(1));
        let mut options = CodemodeRunOptions::new(STARTED_AT, 1, Arc::new(|_| {}));
        options.tools = vec![tool("a-b"), tool("a_b")];
        let error = sandbox
            .start("", options)
            .err()
            .expect("duplicate script names");
        assert!(
            error.message.contains("script names must be unique"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn uses_the_script_names_the_run_passes() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "return [typeof tools.renamed, Object.keys(tools), ALL_TOOLS.map((tool) => tool.name)]",
            StartOptions {
                tools: Some(vec![CodemodeDeclaredTool {
                    name: "my-tool".to_owned(),
                    js_name: Some("renamed".to_owned()),
                    description: None,
                }]),
                ..StartOptions::default()
            },
        );
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!(["function", ["renamed", "my-tool"], ["renamed"]]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn ends_with_an_error_the_script_cannot_catch_when_the_caller_aborts() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let controller = AbortController::new();
        let recorded = start(
            &sandbox,
            "try { await tools.wait(1); } catch { text(\"caught\"); }
             text(\"after\");",
            StartOptions {
                signal: Some(controller.signal()),
                ..StartOptions::default()
            },
        );
        wait_until(|| recorded.calls.lock().len() == 1).await;
        controller.abort(Some("diverged".to_owned()));
        let result = recorded.run.result().await;
        let error = error_of(&result);
        assert_eq!(
            error.kind,
            pixy_codemode::CodemodeErrorKind::Aborted,
            "{backend:?}"
        );
        assert_eq!(error.message, "diverged");
        assert!(result.output().is_empty());
        recorded
            .run
            .deliver(
                1,
                STARTED_AT,
                1,
                CodemodeOutcome::Ok {
                    value: Some(Value::Null),
                },
            )
            .expect("a finished run ignores answers");
    }
}

#[tokio::test]
async fn is_finished_once_it_has_its_outcome() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "await tools.wait(1); return 2",
            StartOptions::default(),
        );
        wait_until(|| recorded.calls.lock().len() == 1).await;
        assert!(!recorded.run.finished(), "{backend:?}");
        ok_null(&recorded.run, 1, STARTED_AT, 1);
        recorded.run.result().await;
        assert!(recorded.run.finished(), "{backend:?}");
    }
}

#[tokio::test]
async fn rejects_a_call_that_is_not_waiting_and_a_result_number_used_twice() {
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(
            &sandbox,
            "await Promise.all([tools.wait(1), tools.wait(2)])",
            StartOptions::default(),
        );
        wait_until(|| recorded.calls.lock().len() == 2).await;
        let run = &recorded.run;
        let ok = || CodemodeOutcome::Ok {
            value: Some(Value::Null),
        };
        let error = run
            .deliver(1, STARTED_AT, 99, ok())
            .expect_err("unknown call");
        assert!(error.message.contains("Call 99 is not waiting"), "{error}");
        run.deliver(1, STARTED_AT, 1, ok()).expect("first");
        let error = run.deliver(1, STARTED_AT, 2, ok()).expect_err("reused");
        assert!(error.message.contains("used once"), "{error}");
        let error = run.deliver(0, STARTED_AT, 2, ok()).expect_err("zero");
        assert!(error.message.contains("used once"), "{error}");
        run.deliver(2, STARTED_AT, 2, ok()).expect("second");
        assert!(run.result().await.is_ok(), "{backend:?}");
    }
}

#[tokio::test]
async fn applies_results_in_seq_order_when_the_transport_reorders_replies_sent_in_order() {
    let sandbox = deterministic_sandbox(Backend::Remote, plain_options(), true);
    let recorded = start(
        &sandbox,
        "const order = [];
         await Promise.all([tools.wait(\"a\").then(() => order.push(\"a\")), tools.wait(\"b\").then(() => order.push(\"b\"))]);
         return order;",
        StartOptions::default(),
    );
    wait_until(|| recorded.calls.lock().len() == 2).await;
    let (a, b) = {
        let calls = recorded.calls.lock();
        (calls[0].id, calls[1].id)
    };
    ok_null(&recorded.run, 1, STARTED_AT + 1000.0, a);
    ok_null(&recorded.run, 2, STARTED_AT + 2000.0, b);
    assert_eq!(value_of(&recorded.run.result().await), json!(["a", "b"]));
}

#[tokio::test]
async fn execute_reads_the_real_clock_and_real_randomness() {
    let sandbox = CodemodeSandbox::new(CodemodeSandboxOptions::default()).expect("sandbox");
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as f64;
    let first = sandbox
        .execute(
            "return [Date.now(), Math.random()]",
            CodemodeExecuteOptions::default(),
        )
        .await
        .expect("execute");
    let second = sandbox
        .execute(
            "return [Date.now(), Math.random()]",
            CodemodeExecuteOptions::default(),
        )
        .await
        .expect("execute");
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as f64;
    let first = value_of(&first);
    let now = first[0].as_f64().expect("now");
    assert!(now >= before && now <= after);
    let second = value_of(&second);
    assert_ne!(second[1], first[1]);
    assert_ne!(second[0], json!(Duration::ZERO.as_secs()));
}

#[tokio::test]
async fn parses_dates_without_a_zone_as_utc_whatever_the_host_zone_is() {
    let code = "return [
        Date.parse(\"2020-01-01T00:00:00\"),
        new Date(\"2020-01-01T00:00:00\").getTime(),
        Date.parse(\"Jan 1 2020 00:00:00\"),
        new Date(\"January 1, 2020 00:00:00\").getTime(),
        new Date(\"2020-01-01\").getTime(),
        Date.parse(\"2020-01-01T00:00:00Z\"),
        Date.parse(\"2020-01-01T00:00:00+09:00\"),
        Date.parse(\"Wed, 01 Jan 2020 00:00:00 GMT\"),
        Date.parse(\"not a date\"),
    ]";
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(&sandbox, code, StartOptions::default());
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!([
                1_577_836_800_000_i64,
                1_577_836_800_000_i64,
                1_577_836_800_000_i64,
                1_577_836_800_000_i64,
                1_577_836_800_000_i64,
                1_577_836_800_000_i64,
                1_577_804_400_000_i64,
                1_577_836_800_000_i64,
                null
            ]),
            "{backend:?}"
        );
    }
}

#[tokio::test]
async fn converts_a_single_date_argument_to_a_primitive_before_parsing_it_as_utc() {
    let code = "return [
        new Date(new String(\"2020-01-01T00:00:00\")).getTime(),
        new Date({ [Symbol.toPrimitive]() { return \"2020-01-01T00:00:00\"; } }).getTime(),
        new Date({ valueOf() { return 5; } }).getTime(),
        new Date(new Date(7)).getTime(),
    ]";
    for backend in BACKENDS {
        let sandbox = deterministic_sandbox(backend, plain_options(), false);
        let recorded = start(&sandbox, code, StartOptions::default());
        assert_eq!(
            value_of(&recorded.run.result().await),
            json!([1_577_836_800_000_i64, 1_577_836_800_000_i64, 5, 7]),
            "{backend:?}"
        );
    }
}
