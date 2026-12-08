use std::{
    fs,
    future::Future,
    io,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use pixy_serve_client::{
    BoxedStream, Client, ClientConfig, ConnectionState, Connector, CreateOptions, EventStream,
    ReconnectPolicy, Session, SessionEvent, SocketConnector, StoredQuery, endpoint_in,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{io::copy_bidirectional, task::AbortHandle};

const WAIT: Duration = Duration::from_secs(90);
const MODEL_ARGS: [&str; 2] = ["--model", "mock/mock-1"];

fn reply_for(body: &str) -> &'static str {
    if body.contains("alpha-prompt") {
        "reply-alpha"
    } else if body.contains("beta-prompt") {
        "reply-beta"
    } else {
        "reply-other"
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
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
        if request.len() >= split + 4 + length {
            return Some(text[split + 4..].to_owned());
        }
    }
}

fn mock_llm(delay: Duration) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            thread::spawn(move || {
                let Some(body) = read_request(&mut stream) else {
                    return;
                };
                thread::sleep(delay);
                let reply = reply_for(&body);
                let body = format!(
                    "data: {{\"id\":\"c1\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"{reply}\"}}}}]}}\n\n\
                     data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}}}\n\n\
                     data: [DONE]\n\n"
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

#[cfg(windows)]
fn windows_runtime_env() -> Vec<(&'static str, std::ffi::OsString)> {
    vec![
        ("SystemRoot", r"C:\Windows".into()),
        ("ComSpec", r"C:\Windows\System32\cmd.exe".into()),
    ]
}

#[cfg(not(windows))]
fn windows_runtime_env() -> Vec<(&'static str, std::ffi::OsString)> {
    Vec::new()
}

struct Host {
    child: Option<Child>,
}

impl Host {
    fn start(home: &Path, agent: &Path) -> Self {
        Self::start_with(home, agent, &[], Stdio::null())
    }

    fn start_with(home: &Path, agent: &Path, args: &[&str], stderr: Stdio) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pixy"));
        command.arg("serve").args(args).env_clear();
        for (name, value) in windows_runtime_env() {
            command.env(name, value);
        }
        let child = command
            .env("HOME", home)
            .env("PIXY_CODING_AGENT_DIR", agent)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn()
            .unwrap();
        Self { child: Some(child) }
    }

    fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn exit(mut self) -> tokio::task::JoinHandle<std::io::Result<std::process::ExitStatus>> {
        let mut child = self.child.take().unwrap();
        tokio::task::spawn_blocking(move || child.wait())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.kill();
    }
}

fn write_models(agent: &Path, port: u16) {
    fs::create_dir_all(agent).unwrap();
    let models = json!({"providers": {"mock": {
        "baseUrl": format!("http:{}127.0.0.1:{port}", "//"),
        "api": "openai-completions",
        "apiKey": "test-key",
        "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
}

fn project(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

async fn next_event(events: &mut EventStream) -> SessionEvent {
    tokio::time::timeout(WAIT, events.next())
        .await
        .expect("timed out waiting for a session event")
        .expect("the event stream ended")
}

async fn until_settled(events: &mut EventStream) -> String {
    let mut text = String::new();
    loop {
        match next_event(events).await {
            SessionEvent::Event(event) if event.kind() == "agent_settled" => return text,
            SessionEvent::Event(event) if event.kind() == "message_end" => {
                text.push_str(&event.body["message"].to_string());
            }
            _ => {}
        }
    }
}

async fn run_prompt(session: &Session, events: &mut EventStream, text: &str) -> String {
    session
        .request(
            "prompt",
            &session.attach_info().key,
            [("message", json!(text))],
        )
        .await
        .unwrap();
    until_settled(events).await
}

async fn connect_when_ready(endpoint: &Path) -> Client {
    let config = ClientConfig {
        request_timeout: WAIT,
        write_timeout: WAIT,
        reconnect: Some(ReconnectPolicy {
            initial_delay: Duration::from_millis(50),
            max_delay: Duration::from_millis(250),
            max_attempts: None,
        }),
    };
    for _ in 0..600 {
        if let Ok(client) =
            Client::connect_with(SocketConnector::new(endpoint), config.clone()).await
        {
            return client;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "pixy serve did not start listening at {}",
        endpoint.display()
    );
}

#[tokio::test]
async fn pixy_serve_runs_two_sessions_and_survives_a_restart() {
    let dir = TempDir::new().unwrap();
    let home = project(dir.path(), "home");
    let agent = dir.path().join("agent");
    write_models(&agent, mock_llm(Duration::ZERO));
    let endpoint = endpoint_in(&agent);

    let mut host = Host::start(&home, &agent);
    let client = connect_when_ready(&endpoint).await;
    let first_cwd = project(dir.path(), "one");
    let second_cwd = project(dir.path(), "two");
    let (alpha, mut alpha_events) = client
        .create(CreateOptions::new(&first_cwd).args(MODEL_ARGS))
        .await
        .unwrap();
    let (beta, mut beta_events) = client
        .create(CreateOptions::new(&second_cwd).args(MODEL_ARGS))
        .await
        .unwrap();
    assert_eq!(client.list().await.unwrap().len(), 2);

    alpha
        .request(
            "prompt",
            &alpha.attach_info().key,
            [("message", json!("alpha-prompt"))],
        )
        .await
        .unwrap();
    beta.request(
        "prompt",
        &beta.attach_info().key,
        [("message", json!("beta-prompt"))],
    )
    .await
    .unwrap();
    let alpha_text = until_settled(&mut alpha_events).await;
    let beta_text = until_settled(&mut beta_events).await;
    assert!(alpha_text.contains("reply-alpha") && !alpha_text.contains("reply-beta"));
    assert!(beta_text.contains("reply-beta") && !beta_text.contains("reply-alpha"));

    let mut saved = 0;
    for _ in 0..200 {
        let all = StoredQuery {
            all: true,
            ..StoredQuery::default()
        };
        saved = client.list_stored(all).await.unwrap().len();
        if saved == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(saved, 2);

    host.kill();
    assert_eq!(
        next_event(&mut alpha_events).await,
        SessionEvent::Disconnected
    );
    let mut restarted = Host::start(&home, &agent);
    assert_eq!(next_event(&mut alpha_events).await, SessionEvent::Lost);
    assert_eq!(
        next_event(&mut beta_events).await,
        SessionEvent::Disconnected
    );
    assert_eq!(next_event(&mut beta_events).await, SessionEvent::Lost);
    assert!(client.list().await.unwrap().is_empty());

    let stored = client
        .list_stored(StoredQuery {
            cwd: Some(first_cwd.clone()),
            ..StoredQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(stored.len(), 1);
    let (reopened, mut reopened_events) = client
        .create(CreateOptions::new(&first_cwd).args(MODEL_ARGS).args([
            "--model",
            "mock/mock-1",
            "--session",
            &stored[0].path.to_string_lossy(),
        ]))
        .await
        .unwrap();
    let snapshot = reopened.snapshot().await.unwrap();
    assert!(
        json!(snapshot.messages)
            .to_string()
            .contains("alpha-prompt")
    );
    let text = run_prompt(&reopened, &mut reopened_events, "gamma-prompt").await;
    assert!(
        text.contains("gamma-prompt") && text.contains("reply-"),
        "{text}"
    );

    client.shutdown();
    restarted.kill();
}

struct Cuttable {
    inner: SocketConnector,
    pumps: Arc<Mutex<Vec<AbortHandle>>>,
}

impl Connector for Cuttable {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async move {
            let mut real = self.inner.connect().await?;
            let (client_end, mut near) = tokio::io::duplex(1 << 20);
            let pump = tokio::spawn(async move {
                let _ = copy_bidirectional(&mut near, &mut real).await;
            });
            self.pumps.lock().unwrap().push(pump.abort_handle());
            Ok(Box::new(client_end) as BoxedStream)
        })
    }
}

#[tokio::test]
async fn host_shutdown_exits_and_persists_session_state() {
    let dir = TempDir::new().unwrap();
    let home = project(dir.path(), "home");
    let agent = dir.path().join("agent");
    write_models(&agent, mock_llm(Duration::ZERO));
    let endpoint = endpoint_in(&agent);
    let extension = agent.join("extensions").join("shutdown.ts");
    fs::create_dir_all(extension.parent().unwrap()).unwrap();
    fs::write(
        &extension,
        r#"
        export default function (pixy) {
            pixy.on("session_shutdown", () => {
                pixy.appendEntry("shutdown-test", { finished: true });
            });
        }
    "#,
    )
    .unwrap();

    let host = Host::start(&home, &agent);
    let client = connect_when_ready(&endpoint).await;
    let observer = connect_when_ready(&endpoint).await;
    let mut observer_state = observer.watch_state();
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "one")).args(MODEL_ARGS))
        .await
        .unwrap();
    assert!(
        run_prompt(&session, &mut events, "alpha-prompt")
            .await
            .contains("reply-alpha")
    );
    let session_file = client.list().await.unwrap()[0]
        .session_file
        .clone()
        .unwrap();
    #[cfg(unix)]
    assert!(endpoint.with_extension("lock").exists());

    let status = tokio::time::timeout(WAIT, async {
        client.shutdown_host().await.unwrap();
        assert_eq!(client.state(), ConnectionState::Closed);
        observer_state
            .wait_for(|state| *state != ConnectionState::Connected)
            .await
            .unwrap();
        assert_eq!(observer.state(), ConnectionState::Closed);
        host.exit().await.unwrap().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(status.code(), Some(0));
    #[cfg(unix)]
    {
        assert!(!endpoint.exists());
        assert!(!endpoint.with_extension("lock").exists());
    }
    let file = fs::read_to_string(session_file).unwrap();
    assert!(file.ends_with('\n'));
    let entries: Vec<Value> = file
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries[0]["type"], "session");
    assert_eq!(entries.last().unwrap()["customType"], "shutdown-test");
    assert_eq!(entries.last().unwrap()["data"], json!({"finished": true}));
}

#[tokio::test]
async fn a_live_host_replays_what_a_dropped_client_connection_missed() {
    let dir = TempDir::new().unwrap();
    let home = project(dir.path(), "home");
    let agent = dir.path().join("agent");
    write_models(&agent, mock_llm(Duration::ZERO));
    let endpoint = endpoint_in(&agent);
    let _host = Host::start(&home, &agent);
    let other = connect_when_ready(&endpoint).await;

    let pumps = Arc::new(Mutex::new(Vec::new()));
    let config = ClientConfig {
        request_timeout: WAIT,
        write_timeout: WAIT,
        reconnect: Some(ReconnectPolicy {
            initial_delay: Duration::from_millis(400),
            max_delay: Duration::from_millis(400),
            max_attempts: None,
        }),
    };
    let client = Client::connect_with(
        Cuttable {
            inner: SocketConnector::new(&endpoint),
            pumps: pumps.clone(),
        },
        config,
    )
    .await
    .unwrap();
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "one")).args([
            "--no-session",
            "--model",
            "mock/mock-1",
        ]))
        .await
        .unwrap();

    for pump in pumps.lock().unwrap().drain(..) {
        pump.abort();
    }
    let (shared, mut shared_events) = other.attach(session.id(), None, None).await.unwrap();
    run_prompt(&shared, &mut shared_events, "alpha-prompt").await;

    let mut seqs = Vec::new();
    let mut notices = Vec::new();
    let mut text = String::new();
    loop {
        match next_event(&mut events).await {
            SessionEvent::Event(event) => {
                seqs.push(event.seq);
                if event.kind() == "message_end" {
                    text.push_str(&event.body["message"].to_string());
                }
                if event.kind() == "agent_settled" {
                    break;
                }
            }
            notice => notices.push(notice),
        }
    }
    assert_eq!(
        notices,
        [SessionEvent::Disconnected, SessionEvent::Reconnected]
    );
    assert!(text.contains("reply-alpha"), "{text}");
    let expected: Vec<u64> = (seqs[0]..seqs[0] + seqs.len() as u64).collect();
    assert_eq!(seqs, expected);
    assert_eq!(session.last_seq(), *seqs.last().unwrap());
    assert!(
        seqs[0] <= 2,
        "events missed while disconnected were not replayed: {seqs:?}"
    );
}

async fn timing_log(trace: bool) -> (String, String) {
    let dir = TempDir::new().unwrap();
    let home = project(dir.path(), "home");
    let agent = dir.path().join("agent");
    write_models(&agent, mock_llm(Duration::ZERO));
    let log = dir.path().join("serve.stderr");
    let args: &[&str] = if trace { &["--trace-timing"] } else { &[] };
    let host = Host::start_with(
        &home,
        &agent,
        args,
        Stdio::from(fs::File::create(&log).unwrap()),
    );
    let client = connect_when_ready(&endpoint_in(&agent)).await;
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "one")).args([
            "--no-session",
            "--model",
            "mock/mock-1",
        ]))
        .await
        .unwrap();
    run_prompt(&session, &mut events, "alpha-prompt").await;
    tokio::time::timeout(WAIT, async {
        client.shutdown_host().await.unwrap();
        host.exit().await.unwrap().unwrap()
    })
    .await
    .unwrap();
    (session.id().to_owned(), fs::read_to_string(&log).unwrap())
}

#[tokio::test]
async fn trace_timing_logs_prompt_and_settle_times_only_when_asked() {
    let (id, traced) = timing_log(true).await;
    for event in ["prompt_received", "agent_settled"] {
        assert!(
            traced.contains(&format!(
                "pixy serve: timing session={id} event={event} t_us="
            )),
            "{traced}"
        );
    }
    let (_, quiet) = timing_log(false).await;
    assert!(!quiet.contains("timing"), "{quiet}");
}
