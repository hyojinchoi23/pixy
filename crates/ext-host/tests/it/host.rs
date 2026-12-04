use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::FutureExt;
use pixy_ext_host::{Bridge, BridgeReply, HostOptions, JsHost, Limits, Spawner};
use serde_json::{Value, json};

const BOOTSTRAP: &str = r#"(function (host, g) {
  return function createApi() {
    return {
      on(name, fn) { return host.call("on", 0, { name, id: host.register((payload, scope) => fn(payload, scope)) }); },
      echo(value) { return host.call("echo", 0, value); },
      later(value) { return host.callAsync("later", 0, value); },
      fail() { return host.call("fail", 0, null); },
      hang() { return host.callAsync("hang", 0, null); },
    };
  };
})"#;

type Dropped = Arc<std::sync::atomic::AtomicUsize>;

struct DropGuard(Dropped);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;

fn spawner() -> Spawner {
    let handle = tokio::runtime::Handle::current();
    Arc::new(move |future| {
        handle.spawn(future);
    })
}

fn bridge(log: Log) -> Bridge {
    counting_bridge(log, Dropped::default())
}

fn counting_bridge(log: Log, dropped: Dropped) -> Bridge {
    Arc::new(move |name, _scope, arg| {
        let dropped = dropped.clone();
        log.lock().unwrap().push((name.to_owned(), arg.clone()));
        match name {
            "echo" => BridgeReply::Ready(Ok(arg)),
            "fail" => BridgeReply::Ready(Err("host said no".to_owned())),
            "hang" => BridgeReply::Pending(
                async move {
                    let _guard = DropGuard(dropped);
                    futures::future::pending::<()>().await;
                    Ok(Value::Null)
                }
                .boxed(),
            ),
            "later" => BridgeReply::Pending(
                async move {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    Ok(json!({ "later": arg }))
                }
                .boxed(),
            ),
            _ => BridgeReply::Ready(Ok(Value::Null)),
        }
    })
}

fn start(log: Log, limits: Limits) -> JsHost {
    start_with(bridge(log), limits)
}

fn start_with(bridge: Bridge, limits: Limits) -> JsHost {
    JsHost::start(HostOptions {
        limits,
        bootstrap: BOOTSTRAP.to_owned(),
        modules: vec![(
            "virtual:greet".to_owned(),
            "export const greet = (name) => `hello ${name}`;".to_owned(),
        )],
        bridge,
        spawn: spawner(),
        enter: None,
    })
    .unwrap()
}

fn write(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

#[tokio::test(flavor = "current_thread")]
async fn loads_typescript_with_relative_imports_and_runs_handlers() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "lib/util.ts",
        "export function shout(text: string): string { return text.toUpperCase(); }\n",
    );
    let entry = write(
        dir.path(),
        "ext.ts",
        "import { shout } from './lib/util';\nimport { greet } from 'virtual:greet';\nexport default function (pixy: any) {\n  const id = pixy.on('ping', (event: { who: string }) => ({ text: shout(greet(event.who))}));\n}\n",
    );
    let log = Log::default();
    let host = start(log.clone(), Limits::default());
    host.load(&entry).unwrap();
    let registered = log.lock().unwrap().clone();
    assert_eq!(registered.len(), 1);
    assert_eq!(registered[0].0, "on");
    let handler = registered[0].1["id"].as_u64().unwrap();
    let reply = host
        .invoke(handler, 0, &json!({ "who": "pixy" }))
        .await
        .unwrap();
    assert_eq!(reply, json!({ "text": "HELLO PIXY" }));
}

#[tokio::test(flavor = "current_thread")]
async fn awaits_asynchronous_host_calls_and_timers() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('go', async (event) => { const a = await pixy.later(event); await new Promise((r) => setTimeout(r, 5)); return { a, sync: pixy.echo(1) }; }); };\n",
    );
    let log = Log::default();
    let host = start(log.clone(), Limits::default());
    host.load(&entry).unwrap();
    let handler = log.lock().unwrap()[0].1["id"].as_u64().unwrap();
    let reply = host.invoke(handler, 0, &json!("x")).await.unwrap();
    assert_eq!(reply, json!({ "a": { "later": "x" }, "sync": 1 }));
}

#[tokio::test(flavor = "current_thread")]
async fn reports_handler_and_host_errors() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('boom', () => { throw new Error('handler broke'); }); pixy.on('host', () => pixy.fail()); };\n",
    );
    let log = Log::default();
    let host = start(log.clone(), Limits::default());
    host.load(&entry).unwrap();
    let ids: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .map(|(_, arg)| arg["id"].as_u64().unwrap())
        .collect();
    assert_eq!(
        host.invoke(ids[0], 0, &Value::Null).await.unwrap_err(),
        "handler broke"
    );
    assert_eq!(
        host.invoke(ids[1], 0, &Value::Null).await.unwrap_err(),
        "host said no"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn load_errors_are_clear() {
    let dir = tempfile::tempdir().unwrap();
    let log = Log::default();
    let host = start(log, Limits::default());
    let not_function = write(dir.path(), "plain.js", "export default 5;\n");
    assert!(
        host.load(&not_function)
            .unwrap_err()
            .contains("does not export a valid factory function")
    );
    let node = write(
        dir.path(),
        "node.ts",
        "import fs from 'node:fs';\nexport default function () { void fs; }\n",
    );
    let error = host.load(&node).unwrap_err();
    assert!(
        error.contains("Node module \"node:fs\" is not supported"),
        "{error}"
    );
    for specifier in ["node:path", "path", "node:process", "os"] {
        let entry = write(
            dir.path(),
            "node-path.ts",
            &format!("import x from '{specifier}';\nexport default function () {{ void x; }}\n"),
        );
        let error = host.load(&entry).unwrap_err();
        assert!(
            error.contains(&format!("Node module \"{specifier}\" is not supported")),
            "{specifier}: {error}"
        );
    }
    let package = write(
        dir.path(),
        "pkg.ts",
        "import x from 'left-pad';\nexport default function () { void x; }\n",
    );
    let error = host.load(&package).unwrap_err();
    assert!(error.contains("Cannot resolve \"left-pad\""), "{error}");
    let missing = write(
        dir.path(),
        "missing.ts",
        "import x from './nothing';\nexport default function () { void x; }\n",
    );
    let error = host.load(&missing).unwrap_err();
    assert!(
        error.contains("Cannot find module \"./nothing\""),
        "{error}"
    );
    let thrown = write(
        dir.path(),
        "thrown.ts",
        "export default function () { throw new Error('factory broke'); }\n",
    );
    assert_eq!(host.load(&thrown).unwrap_err(), "factory broke");
    let syntax = write(dir.path(), "syntax.ts", "export default function (\n");
    assert!(host.load(&syntax).unwrap_err().starts_with(&format!(
        "{}",
        std::fs::canonicalize(&syntax).unwrap().display()
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn time_limit_stops_runaway_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('spin', () => { for (;;) {} }); pixy.on('ok', () => 'fine'); };\n",
    );
    let log = Log::default();
    let limits = Limits {
        slice: Duration::from_millis(200),
        ..Limits::default()
    };
    let host = start(log.clone(), limits);
    host.load(&entry).unwrap();
    let ids: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .map(|(_, arg)| arg["id"].as_u64().unwrap())
        .collect();
    let error = host.invoke(ids[0], 0, &Value::Null).await.unwrap_err();
    assert!(error.contains("time limit"), "{error}");
    assert_eq!(
        host.invoke(ids[1], 0, &Value::Null).await.unwrap(),
        json!("fine")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn memory_limit_turns_allocation_into_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('hog', () => { const keep = []; for (;;) keep.push(new Array(10000).fill(1)); }); };\n",
    );
    let log = Log::default();
    let limits = Limits {
        memory_bytes: 16 * 1024 * 1024,
        ..Limits::default()
    };
    let host = start(log.clone(), limits);
    host.load(&entry).unwrap();
    let id = log.lock().unwrap()[0].1["id"].as_u64().unwrap();
    let error = host.invoke(id, 0, &Value::Null).await.unwrap_err();
    assert!(error.to_lowercase().contains("out of memory"), "{error}");
}

#[tokio::test(flavor = "current_thread")]
async fn hosts_do_not_share_state() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "let count = 0;\nexport default (pixy) => { pixy.on('inc', () => ++count); };\n",
    );
    let first_log = Log::default();
    let second_log = Log::default();
    let first = start(first_log.clone(), Limits::default());
    let second = start(second_log.clone(), Limits::default());
    first.load(&entry).unwrap();
    second.load(&entry).unwrap();
    let first_id = first_log.lock().unwrap()[0].1["id"].as_u64().unwrap();
    let second_id = second_log.lock().unwrap()[0].1["id"].as_u64().unwrap();
    assert_eq!(
        first.invoke(first_id, 0, &Value::Null).await.unwrap(),
        json!(1)
    );
    assert_eq!(
        first.invoke(first_id, 0, &Value::Null).await.unwrap(),
        json!(2)
    );
    assert_eq!(
        second.invoke(second_id, 0, &Value::Null).await.unwrap(),
        json!(1)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_timeout_fails_only_the_runaway_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('wait', async () => ({ got: await pixy.later('x') })); pixy.on('spin', () => { for (;;) {} }); };\n",
    );
    let log = Log::default();
    let limits = Limits {
        slice: Duration::from_millis(200),
        ..Limits::default()
    };
    let host = std::sync::Arc::new(start(log.clone(), limits));
    host.load(&entry).unwrap();
    let ids: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .map(|(_, arg)| arg["id"].as_u64().unwrap())
        .collect();
    let waiting_id = ids[0];
    let waiting = {
        let host = host.clone();
        tokio::spawn(async move { host.invoke(waiting_id, 0, &Value::Null).await })
    };
    let error = host.invoke(ids[1], 0, &Value::Null).await.unwrap_err();
    assert!(error.contains("time limit"), "{error}");
    assert_eq!(
        waiting.await.unwrap().unwrap(),
        json!({ "got": { "later": "x" } })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn oversized_sources_are_refused_before_transpiling() {
    let dir = tempfile::tempdir().unwrap();
    let big = format!(
        "export default function () {{}}\n// {}\n",
        "x".repeat(3 * 1024 * 1024)
    );
    let entry = write(dir.path(), "big.ts", &big);
    let host = start(Log::default(), Limits::default());
    let error = host.load(&entry).unwrap_err();
    assert!(error.contains("byte limit"), "{error}");
    let directory = dir.path().join("dir.ts");
    std::fs::create_dir(&directory).unwrap();
    assert!(
        host.load(&directory)
            .unwrap_err()
            .contains("not a regular file")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn timers_scheduled_by_a_finished_invocation_still_fire() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('go', () => { setTimeout(() => pixy.echo('fired'), 20); return 'done'; }); };\n",
    );
    let log = Log::default();
    let host = start(log.clone(), Limits::default());
    host.load(&entry).unwrap();
    let id = log.lock().unwrap()[0].1["id"].as_u64().unwrap();
    assert_eq!(
        host.invoke(id, 0, &Value::Null).await.unwrap(),
        json!("done")
    );
    for _ in 0..100 {
        if log
            .lock()
            .unwrap()
            .iter()
            .any(|(name, arg)| name == "echo" && arg == "fired")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the timer never fired");
}

#[tokio::test(flavor = "current_thread")]
async fn a_timed_out_invocation_cancels_its_own_pending_work() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('bad', async () => { setTimeout(() => pixy.echo('late'), 30); for (;;) {} }); pixy.on('ok', () => 'fine'); };\n",
    );
    let log = Log::default();
    let limits = Limits {
        slice: Duration::from_millis(100),
        ..Limits::default()
    };
    let host = start(log.clone(), limits);
    host.load(&entry).unwrap();
    let ids: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .map(|(_, arg)| arg["id"].as_u64().unwrap())
        .collect();
    assert!(host.invoke(ids[0], 0, &Value::Null).await.is_err());
    assert_eq!(
        host.invoke(ids[1], 0, &Value::Null).await.unwrap(),
        json!("fine")
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|(name, arg)| name == "echo" && arg == "late")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn total_source_reads_are_limited() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("export const pad = 1;\n// {}\n", "x".repeat(1_900_000));
    let mut imports = String::new();
    for index in 0..10 {
        write(dir.path(), &format!("m{index}.js"), &body);
        imports.push_str(&format!("import './m{index}.js';\n"));
    }
    imports.push_str("export default function () {}\n");
    let entry = write(dir.path(), "entry.js", &imports);
    let host = start(Log::default(), Limits::default());
    let error = host.load(&entry).unwrap_err();
    assert!(error.contains("byte limit"), "{error}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_timed_out_call_stops_the_host_work_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let entry = write(
        dir.path(),
        "ext.js",
        "export default (pixy) => { pixy.on('hang', () => { pixy.hang(); for (;;) {} }); pixy.on('ok', () => 'fine'); };\n",
    );
    let log = Log::default();
    let limits = Limits {
        slice: Duration::from_millis(200),
        ..Limits::default()
    };
    let dropped = Dropped::default();
    let host = start_with(counting_bridge(log.clone(), dropped.clone()), limits);
    host.load(&entry).unwrap();
    let ids: Vec<u64> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _)| name == "on")
        .map(|(_, arg)| arg["id"].as_u64().unwrap())
        .collect();
    let error = host.invoke(ids[0], 0, &Value::Null).await.unwrap_err();
    assert!(error.contains("time limit"), "{error}");
    let mut stopped = false;
    for _ in 0..200 {
        if dropped.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        stopped,
        "the host work kept running after the call timed out"
    );
    assert_eq!(
        host.invoke(ids[1], 0, &Value::Null).await.unwrap(),
        json!("fine")
    );
}
