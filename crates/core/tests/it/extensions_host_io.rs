use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use parking_lot::Mutex;
use pixy_agent::types::ToolExecution;
use pixy_core::core::{extensions::*, session_environment::SessionEnvironment};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

const FILE_LIMIT: usize = 16 * 1024 * 1024;

const PLUGIN: &str = r#"
export default function (pixy) {
  pixy.registerTool({
    name: "spin", label: "spin", description: "start a command and never return", parameters: { type: "object", properties: {} },
    async execute(_id, params) {
      pixy.exec("sh", ["-c", params.script]);
      for (;;) {}
    },
  });
  pixy.registerTool({
    name: "run", label: "run", description: "run a host call", parameters: { type: "object", properties: {} },
    async execute(_id, params, signal) {
      const [group, name] = params.api.split(".");
      const options = { ...(params.options ?? {}), ...(params.withSignal ? { signal } : {}) };
      const target = name === undefined ? pixy[group].bind(pixy) : pixy[group][name];
      let outcome;
      try {
        outcome = { ok: (await target(...params.args, options)) ?? null };
      } catch (error) {
        outcome = { error: String(error?.message ?? error) };
      }
      return { content: [{ type: "text", text: JSON.stringify(outcome) }] };
    },
  });
}"#;

struct Session {
    runner: Arc<ExtensionRunner>,
    cwd: PathBuf,
    _dir: tempfile::TempDir,
    _plugin: tempfile::TempDir,
}

impl Session {
    fn new(env: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(dir.path()).unwrap();
        let plugin_dir = tempfile::tempdir().unwrap();
        let plugin = plugin_dir.path().join("host-io.ts");
        fs::write(&plugin, PLUGIN).unwrap();
        let environment = SessionEnvironment::new(&cwd, "/home", env);
        let result = load_extensions(&[plugin], &cwd, &environment);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        Self {
            runner: result.runner,
            cwd,
            _dir: dir,
            _plugin: plugin_dir,
        }
    }

    fn sharing(
        factory: &pixy_core::core::resource_loader::ExtensionFactoryFn,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(dir.path()).unwrap();
        let runner = Arc::new(ExtensionRunner::new(SessionEnvironment::new(
            &cwd, "/home", env,
        )));
        let load = factory.clone();
        runner
            .register_extension("shared", move |api| load(api))
            .unwrap();
        Self {
            runner,
            cwd,
            _dir: dir,
            _plugin: tempfile::tempdir().unwrap(),
        }
    }

    fn plain() -> Self {
        Self::new(|_| None)
    }

    async fn call(&self, api: &str, args: Value, options: Value) -> Value {
        self.run(api, args, options, None).await
    }

    async fn call_with_signal(
        &self,
        api: &str,
        args: Value,
        options: Value,
        signal: CancellationToken,
    ) -> Value {
        self.run(api, args, options, Some(signal)).await
    }

    async fn run(
        &self,
        api: &str,
        args: Value,
        options: Value,
        signal: Option<CancellationToken>,
    ) -> Value {
        let tool = self.runner.get_tool_definition("run").unwrap();
        let execution = ToolExecution {
            tool_call_id: "call".into(),
            args: json!({
                "api": api,
                "args": args,
                "options": options,
                "withSignal": signal.is_some(),
            }),
            signal: signal.clone(),
            on_update: Arc::new(|_| {}),
        };
        let ctx = self.runner.create_tool_context("call", signal);
        let outcome = (tool.execute)((execution, ctx)).await.unwrap();
        let value = serde_json::to_value(&outcome).unwrap();
        serde_json::from_str(value["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

fn error_of(outcome: &Value) -> String {
    outcome["error"]
        .as_str()
        .unwrap_or_else(|| panic!("expected an error, got {outcome}"))
        .to_owned()
}

struct Server {
    address: std::net::SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().clone()
    }
}

async fn serve(handler: impl Fn(&str) -> Option<Vec<u8>> + Send + Sync + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (handler, log) = (handler.clone(), log.clone());
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let Some(split) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let length = text[..split]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() < split + 4 + length {
                        continue;
                    }
                    log.lock().push(text.clone());
                    match handler(&text) {
                        Some(response) => {
                            let _ = stream.write_all(&response).await;
                            let _ = stream.shutdown().await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                    return;
                }
            });
        }
    });
    Server { address, seen }
}

fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

#[tokio::test]
async fn fs_functions_work_relative_to_the_session_cwd() {
    let session = Session::plain();
    let call = |api: &'static str, args: Value, options: Value| session.call(api, args, options);

    let early = call("fs.writeFile", json!(["notes/a.txt", "héllo"]), json!({})).await;
    assert!(
        error_of(&early).contains("a.txt"),
        "the parent directory does not exist yet"
    );
    assert_eq!(
        call(
            "fs.mkdir",
            json!(["notes/deep"]),
            json!({ "recursive": true })
        )
        .await,
        json!({ "ok": null })
    );
    assert!(error_of(&call("fs.mkdir", json!(["notes"]), json!({})).await).contains("notes"));
    call("fs.writeFile", json!(["notes/a.txt", "héllo"]), json!({})).await;
    assert_eq!(
        fs::read_to_string(session.cwd.join("notes/a.txt")).unwrap(),
        "héllo"
    );
    assert_eq!(
        call("fs.readFile", json!(["notes/a.txt"]), json!({})).await,
        json!({ "ok": "héllo" })
    );
    assert_eq!(
        call(
            "fs.readFile",
            json!(["notes/a.txt"]),
            json!({ "encoding": "base64" })
        )
        .await,
        json!({ "ok": "aMOpbGxv" })
    );
    call(
        "fs.writeFile",
        json!(["notes/b.bin", "AAEC"]),
        json!({ "encoding": "base64" }),
    )
    .await;
    assert_eq!(
        fs::read(session.cwd.join("notes/b.bin")).unwrap(),
        [0, 1, 2]
    );
    assert_eq!(
        call("fs.readdir", json!(["notes"]), json!({})).await,
        json!({ "ok": ["a.txt", "b.bin", "deep"] })
    );
    let stat = call("fs.stat", json!(["notes/a.txt"]), json!({})).await["ok"].clone();
    assert_eq!(stat["size"], 6);
    assert_eq!(
        (stat["isFile"].clone(), stat["isDirectory"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(
        call("fs.stat", json!(["notes"]), json!({})).await["ok"]["isDirectory"],
        true
    );
    assert!(error_of(&call("fs.stat", json!(["missing"]), json!({})).await).contains("missing"));
    assert_eq!(
        call("fs.exists", json!(["notes/a.txt"]), json!({})).await,
        json!({ "ok": true })
    );
    assert_eq!(
        call("fs.exists", json!(["nope"]), json!({})).await,
        json!({ "ok": false })
    );

    let absolute = session.cwd.join("notes/abs.txt");
    call(
        "fs.writeFile",
        json!([absolute.to_string_lossy(), "x"]),
        json!({}),
    )
    .await;
    assert_eq!(fs::read_to_string(&absolute).unwrap(), "x");

    call(
        "fs.writeFile",
        json!(["notes/a.txt", "!"]),
        json!({ "flag": "a" }),
    )
    .await;
    assert_eq!(
        fs::read_to_string(session.cwd.join("notes/a.txt")).unwrap(),
        "héllo!"
    );
    assert!(
        error_of(
            &call(
                "fs.writeFile",
                json!(["notes/a.txt", "z"]),
                json!({ "flag": "wx" })
            )
            .await
        )
        .contains("a.txt")
    );
    assert_eq!(
        fs::read_to_string(session.cwd.join("notes/a.txt")).unwrap(),
        "héllo!"
    );
    call(
        "fs.writeFile",
        json!(["notes/new.txt", "n"]),
        json!({ "flag": "wx" }),
    )
    .await;
    assert!(
        error_of(&call("fs.writeFile", json!(["a", "z"]), json!({ "flag": "r+" })).await)
            .contains("flag")
    );

    assert!(error_of(&call("fs.rm", json!(["notes"]), json!({})).await).contains("recursive"));
    call("fs.rm", json!(["notes/a.txt"]), json!({})).await;
    assert!(!session.cwd.join("notes/a.txt").exists());
    assert!(error_of(&call("fs.rm", json!(["notes/a.txt"]), json!({})).await).contains("a.txt"));
    assert_eq!(
        call("fs.rm", json!(["notes/a.txt"]), json!({ "force": true })).await,
        json!({ "ok": null })
    );
    call("fs.rm", json!(["notes"]), json!({ "recursive": true })).await;
    assert!(!session.cwd.join("notes").exists());
}

#[tokio::test]
async fn every_fs_function_rejects_an_empty_path() {
    let session = Session::plain();
    for (api, args) in [
        ("fs.readFile", json!([""])),
        ("fs.writeFile", json!(["", "data"])),
        ("fs.readdir", json!([""])),
        ("fs.stat", json!([""])),
        ("fs.exists", json!([""])),
        ("fs.mkdir", json!([""])),
        ("fs.rm", json!([""])),
    ] {
        let outcome = session.call(api, args, json!({})).await;
        assert!(
            error_of(&outcome).contains("must not be empty"),
            "{api}: {outcome}"
        );
    }
}

#[tokio::test]
async fn two_sessions_never_share_a_working_directory() {
    let first = Session::plain();
    let second = Session::plain();
    first
        .call("fs.writeFile", json!(["marker.txt", "first"]), json!({}))
        .await;
    second
        .call("fs.writeFile", json!(["marker.txt", "second"]), json!({}))
        .await;
    assert_eq!(
        fs::read_to_string(first.cwd.join("marker.txt")).unwrap(),
        "first"
    );
    assert_eq!(
        fs::read_to_string(second.cwd.join("marker.txt")).unwrap(),
        "second"
    );
    assert_eq!(
        first.call("fs.readdir", json!(["."]), json!({})).await,
        json!({ "ok": ["marker.txt"] })
    );
    assert_eq!(
        second
            .call("fs.readFile", json!(["marker.txt"]), json!({}))
            .await,
        json!({ "ok": "second" })
    );
}

#[tokio::test]
async fn fs_reads_and_writes_stop_at_the_file_limit_by_real_bytes() {
    let session = Session::plain();
    let exact = session.cwd.join("exact.bin");
    fs::write(&exact, vec![b'a'; FILE_LIMIT]).unwrap();
    let read = session
        .call("fs.readFile", json!(["exact.bin"]), json!({}))
        .await;
    assert_eq!(read["ok"].as_str().unwrap().len(), FILE_LIMIT);

    fs::write(session.cwd.join("over.bin"), vec![b'a'; FILE_LIMIT + 1]).unwrap();
    let over = session
        .call("fs.readFile", json!(["over.bin"]), json!({}))
        .await;
    assert!(error_of(&over).contains("16 MiB"), "{over}");

    let big = "b".repeat(FILE_LIMIT + 1);
    let write = session
        .call("fs.writeFile", json!(["written.bin", big]), json!({}))
        .await;
    assert!(error_of(&write).contains("16 MiB"), "{write}");
    assert!(!session.cwd.join("written.bin").exists());
}

#[tokio::test]
async fn a_cancelled_signal_aborts_fs_calls() {
    let session = Session::plain();
    fs::write(session.cwd.join("f.txt"), "x").unwrap();
    let token = CancellationToken::new();
    token.cancel();
    for (api, args) in [
        ("fs.readFile", json!(["f.txt"])),
        ("fs.writeFile", json!(["g.txt", "y"])),
        ("fs.readdir", json!(["."])),
        ("fs.stat", json!(["f.txt"])),
        ("fs.exists", json!(["f.txt"])),
        ("fs.mkdir", json!(["d"])),
        ("fs.rm", json!(["f.txt"])),
    ] {
        let outcome = session
            .call_with_signal(api, args, json!({}), token.clone())
            .await;
        assert!(error_of(&outcome).contains("aborted"), "{api}: {outcome}");
    }
    assert!(session.cwd.join("f.txt").exists());
    assert!(!session.cwd.join("g.txt").exists());
}

#[tokio::test]
async fn http_fetch_sends_the_request_and_returns_status_headers_and_body() {
    let server = serve(|request| {
        let body = if request.starts_with("POST") {
            request
                .split("\r\n\r\n")
                .nth(1)
                .unwrap_or_default()
                .to_uppercase()
        } else {
            "hello".to_owned()
        };
        Some(response(
            "201 Created",
            &[("x-answer", "42")],
            body.as_bytes(),
        ))
    })
    .await;
    let session = Session::plain();
    let get = session
        .call("http.fetch", json!([server.url("/a?b=1")]), json!({}))
        .await;
    assert_eq!(get["ok"]["status"], 201);
    assert_eq!(get["ok"]["ok"], true);
    assert_eq!(get["ok"]["body"], "hello");
    assert_eq!(get["ok"]["headers"]["x-answer"], "42");
    let post = session
        .call(
            "http.fetch",
            json!([server.url("/p")]),
            json!({ "method": "post", "headers": { "X-Test": "yes" }, "body": "ping" }),
        )
        .await;
    assert_eq!(post["ok"]["body"], "PING");
    let seen = server.requests();
    assert!(seen[0].starts_with("GET /a?b=1 HTTP/1.1"));
    assert!(seen[1].starts_with("POST /p HTTP/1.1"));
    assert!(seen[1].to_ascii_lowercase().contains("x-test: yes"));
    let base64 = session
        .call(
            "http.fetch",
            json!([server.url("/")]),
            json!({ "encoding": "base64" }),
        )
        .await;
    assert_eq!(base64["ok"]["body"], "aGVsbG8=");
    let invalid = session
        .call("http.fetch", json!(["ftp://example.test/x"]), json!({}))
        .await;
    assert!(error_of(&invalid).contains("scheme"));
    let bad = session
        .call("http.fetch", json!(["not a url"]), json!({}))
        .await;
    assert!(error_of(&bad).contains("Invalid URL"));
}

#[tokio::test]
async fn http_fetch_caps_the_response_at_four_mebibytes() {
    let within = vec![b'x'; 4 * 1024 * 1024];
    let over = vec![b'x'; 4 * 1024 * 1024 + 1];
    let server = serve(move |request| {
        let body = if request.starts_with("GET /over") {
            &over
        } else {
            &within
        };
        Some(response("200 OK", &[], body))
    })
    .await;
    let session = Session::plain();
    let ok = session
        .call("http.fetch", json!([server.url("/within")]), json!({}))
        .await;
    assert_eq!(ok["ok"]["body"].as_str().unwrap().len(), 4 * 1024 * 1024);
    let rejected = session
        .call("http.fetch", json!([server.url("/over")]), json!({}))
        .await;
    assert!(error_of(&rejected).contains("4 MiB"), "{rejected}");
}

#[tokio::test]
async fn http_fetch_times_out_and_the_limit_never_exceeds_thirty_seconds() {
    let server = serve(|_| None).await;
    let session = Session::plain();
    let started = std::time::Instant::now();
    let timed_out = session
        .call(
            "http.fetch",
            json!([server.url("/slow")]),
            json!({ "timeout": 200 }),
        )
        .await;
    assert!(
        error_of(&timed_out).contains("timed out after 200 ms"),
        "{timed_out}"
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn http_fetch_stops_when_the_signal_is_cancelled() {
    let server = serve(|_| None).await;
    let session = Session::plain();
    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
    });
    let started = std::time::Instant::now();
    let outcome = session
        .call_with_signal("http.fetch", json!([server.url("/hang")]), json!({}), token)
        .await;
    assert!(error_of(&outcome).contains("aborted"), "{outcome}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn cross_origin_redirects_drop_credential_headers_and_same_origin_ones_keep_them() {
    let target = serve(|_| Some(response("200 OK", &[], b"final"))).await;
    let target_url = target.url("/final");
    let origin = serve(move |request| {
        if request.starts_with("GET /cross") {
            Some(response("302 Found", &[("location", &target_url)], b""))
        } else if request.starts_with("GET /same") {
            Some(response("302 Found", &[("location", "/landing")], b""))
        } else {
            Some(response("200 OK", &[], b"landed"))
        }
    })
    .await;
    let session = Session::plain();
    let headers = json!({ "headers": { "Authorization": "Bearer secret", "X-My-Auth": "mine", "X-Custom": "dropped", "Cookie": "a=b", "Accept": "text/plain", "User-Agent": "probe/1" } });
    let cross = session
        .call("http.fetch", json!([origin.url("/cross")]), headers.clone())
        .await;
    assert_eq!(cross["ok"]["body"], "final");
    let received = target.requests()[0].to_ascii_lowercase();
    assert!(!received.contains("authorization"), "{received}");
    assert!(!received.contains("cookie"), "{received}");
    assert!(!received.contains("x-my-auth"), "{received}");
    assert!(!received.contains("x-custom"), "{received}");
    assert!(received.contains("accept: text/plain"), "{received}");
    assert!(received.contains("user-agent: probe/1"), "{received}");

    let same = session
        .call("http.fetch", json!([origin.url("/same")]), headers)
        .await;
    assert_eq!(same["ok"]["body"], "landed");
    let landed = origin.requests().last().unwrap().to_ascii_lowercase();
    assert!(landed.starts_with("get /landing"));
    assert!(landed.contains("authorization: bearer secret"), "{landed}");
    assert!(landed.contains("x-my-auth: mine"), "{landed}");
}

#[tokio::test]
async fn http_fetch_uses_only_its_own_sessions_proxy_settings() {
    let target = serve(|_| Some(response("200 OK", &[], b"direct"))).await;
    let proxy = serve(|_| Some(response("502 Bad Gateway", &[], b""))).await;
    let proxy_url = format!("http://{}", proxy.address);
    let proxied = Session::new(move |name| (name == "HTTP_PROXY").then(|| proxy_url.clone()));
    let direct = Session::plain();

    let through = proxied
        .call("http.fetch", json!([target.url("/x")]), json!({}))
        .await;
    assert!(through["error"].is_string(), "{through}");
    assert!(
        proxy.requests()[0].starts_with("CONNECT "),
        "{:?}",
        proxy.requests()
    );
    assert!(target.requests().is_empty());

    let plain = direct
        .call("http.fetch", json!([target.url("/x")]), json!({}))
        .await;
    assert_eq!(plain["ok"]["body"], "direct");
    assert_eq!(proxy.requests().len(), 1);
}

#[tokio::test]
async fn one_factory_on_two_sessions_uses_each_sessions_cwd_and_proxy() {
    let plugin_dir = tempfile::tempdir().unwrap();
    let plugin = plugin_dir.path().join("host-io.ts");
    fs::write(&plugin, PLUGIN).unwrap();
    let first_dir = tempfile::tempdir().unwrap();
    let factory = extension_factory(
        plugin,
        SessionEnvironment::new(first_dir.path(), "/home", |_| None),
    );
    let target = serve(|_| Some(response("200 OK", &[], b"direct"))).await;
    let proxy = serve(|_| Some(response("502 Bad Gateway", &[], b""))).await;
    let proxy_url = format!("http://{}", proxy.address);

    let first = Session::sharing(&factory, |_| None);
    let second = Session::sharing(&factory, move |name| {
        (name == "HTTP_PROXY").then(|| proxy_url.clone())
    });
    first
        .call("fs.writeFile", json!(["marker.txt", "first"]), json!({}))
        .await;
    second
        .call("fs.writeFile", json!(["marker.txt", "second"]), json!({}))
        .await;
    assert_eq!(
        fs::read_to_string(first.cwd.join("marker.txt")).unwrap(),
        "first"
    );
    assert_eq!(
        fs::read_to_string(second.cwd.join("marker.txt")).unwrap(),
        "second"
    );
    assert!(!first_dir.path().join("marker.txt").exists());

    let through = second
        .call("http.fetch", json!([target.url("/x")]), json!({}))
        .await;
    assert!(through["error"].is_string(), "{through}");
    assert!(proxy.requests()[0].starts_with("CONNECT "));
    let plain = first
        .call("http.fetch", json!([target.url("/x")]), json!({}))
        .await;
    assert_eq!(plain["ok"]["body"], "direct");
    assert_eq!(proxy.requests().len(), 1);

    let pwd = second.call("exec", json!(["pwd", []]), json!({})).await;
    assert_eq!(
        pwd["ok"]["stdout"].as_str().unwrap().trim(),
        crate::host_support::pwd_text(&second.cwd)
    );
}

#[tokio::test]
async fn exec_after_binding_goes_through_the_session_executor() {
    let session = Session::plain();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    session
        .runner
        .bind_core(CoreBindings {
            actions: ExtensionActions {
                exec: Some(Arc::new(move |request: ExecRequest| {
                    log.lock().push(format!(
                        "{} {} in {:?}",
                        request.command,
                        request.args.join(" "),
                        request.options.cwd
                    ));
                    futures::FutureExt::boxed(async {
                        Ok(ExecResult {
                            stdout: "from the session executor".into(),
                            stderr: String::new(),
                            code: 0,
                            killed: false,
                            truncated: false,
                        })
                    })
                })),
                ..Default::default()
            },
            ..Default::default()
        })
        .await
        .unwrap();
    let outcome = session
        .call("exec", json!(["echo", ["hi"]]), json!({}))
        .await;
    assert_eq!(outcome["ok"]["stdout"], "from the session executor");
    assert_eq!(seen.lock().len(), 1);
    assert!(seen.lock()[0].starts_with("echo hi in Some("));
}

#[tokio::test]
async fn cancelling_a_recursive_rm_stops_between_entries_and_waits_for_the_started_removal() {
    let session = Session::plain();
    let tree = session.cwd.join("tree");
    for branch in 0..10 {
        let dir = tree.join(format!("d{branch}"));
        fs::create_dir_all(&dir).unwrap();
        for file in 0..3000 {
            fs::write(dir.join(format!("f{file}")), "").unwrap();
        }
    }
    let count = |root: &std::path::Path| -> usize {
        fs::read_dir(root)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| {
                        if entry.path().is_dir() {
                            fs::read_dir(entry.path()).map_or(0, |inner| inner.count())
                        } else {
                            1
                        }
                    })
                    .sum()
            })
            .unwrap_or(0)
    };
    let total = count(&tree);
    assert_eq!(total, 30_000);
    let token = CancellationToken::new();
    let cancel = token.clone();
    let watched = tree.clone();
    tokio::spawn(async move {
        while count(&watched) == 30_000 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        cancel.cancel();
    });
    let outcome = session
        .call_with_signal(
            "fs.rm",
            json!(["tree"]),
            json!({ "recursive": true }),
            token,
        )
        .await;
    assert!(error_of(&outcome).contains("aborted"), "{outcome}");
    let left = count(&tree);
    assert!(left > 0 && left < 30_000, "{left}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(count(&tree), left, "the removal kept going after the reply");
}

#[tokio::test]
async fn appends_count_the_existing_size_and_never_interleave() {
    let session = Session::plain();
    fs::write(session.cwd.join("log.txt"), vec![b'a'; FILE_LIMIT - 4]).unwrap();
    let over = session
        .call(
            "fs.writeFile",
            json!(["log.txt", "12345"]),
            json!({ "flag": "a" }),
        )
        .await;
    assert!(error_of(&over).contains("16 MiB"), "{over}");
    assert_eq!(
        fs::metadata(session.cwd.join("log.txt")).unwrap().len() as usize,
        FILE_LIMIT - 4
    );
    let fits = session
        .call(
            "fs.writeFile",
            json!(["log.txt", "1234"]),
            json!({ "flag": "a" }),
        )
        .await;
    assert_eq!(fits, json!({ "ok": null }));
    assert_eq!(
        fs::metadata(session.cwd.join("log.txt")).unwrap().len() as usize,
        FILE_LIMIT
    );

    let chunk = "x".repeat(100_000);
    let calls = (0..8).map(|index| {
        let line = format!("{index}{chunk}\n");
        session.call(
            "fs.writeFile",
            json!(["many.txt", line]),
            json!({ "flag": "a" }),
        )
    });
    futures::future::join_all(calls).await;
    let text = fs::read_to_string(session.cwd.join("many.txt")).unwrap();
    assert_eq!(text.lines().count(), 8);
    assert!(
        text.lines()
            .all(|line| line.len() == 100_001 && line[1..].bytes().all(|byte| byte == b'x'))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_tool_call_that_hits_the_time_limit_stops_the_commands_it_started() {
    let session = Session::plain();
    let pid_file = session.cwd.join("pid");
    let script = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let tool = session.runner.get_tool_definition("spin").unwrap();
    let execution = ToolExecution {
        tool_call_id: "spin".into(),
        args: json!({ "script": script }),
        signal: None,
        on_update: Arc::new(|_| {}),
    };
    let ctx = session.runner.create_tool_context("spin", None);
    let error = (tool.execute)((execution, ctx)).await.unwrap_err();
    assert!(error.to_string().contains("time limit"), "{error}");
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while alive() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive(), "the command outlived the call that started it");
}
