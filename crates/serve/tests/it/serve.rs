use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};

use pixy_core::{core::session_environment::SessionEnvironment, modes::rpc::rpc_mode::RpcCommand};
use pixy_serve::{Host, HostConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

const WAIT: Duration = Duration::from_secs(60);
const MODEL_ARGS: [&str; 3] = ["--no-session", "--model", "mock/mock-1"];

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

fn environment(root: &Path, port: u16) -> SessionEnvironment {
    environment_with(root, port, Vec::new())
}

fn environment_with(root: &Path, port: u16, extra: Vec<(String, String)>) -> SessionEnvironment {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models = json!({"providers": {"mock": {
        "baseUrl": format!("http:{}127.0.0.1:{port}", "//"),
        "api": "openai-completions",
        "apiKey": "test-key",
        "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
    let agent_dir = agent.to_string_lossy().into_owned();
    SessionEnvironment::new(root, root, move |name| {
        if name == "PIXY_CODING_AGENT_DIR" {
            return Some(agent_dir.clone());
        }
        extra
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| host_value(name))
    })
}

#[cfg(windows)]
fn host_value(name: &str) -> Option<String> {
    match name {
        "PATH" | "Path" => Some(
            r"C:\Program Files\Git\usr\bin;C:\Program Files\Git\bin;C:\Windows\System32;C:\Windows"
                .to_owned(),
        ),
        "SystemRoot" | "SYSTEMROOT" | "windir" => Some(r"C:\Windows".to_owned()),
        "ComSpec" => Some(r"C:\Windows\System32\cmd.exe".to_owned()),
        "ProgramFiles" => Some(r"C:\Program Files".to_owned()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn host_value(_name: &str) -> Option<String> {
    None
}

fn host_with(root: &Path, port: u16, event_buffer: usize) -> Arc<Host> {
    host_queued(root, port, event_buffer, pixy_serve::DEFAULT_CLIENT_QUEUE)
}

fn host_queued(root: &Path, port: u16, event_buffer: usize, client_queue: usize) -> Arc<Host> {
    let mut config = HostConfig::new(environment(root, port), root.join("package"));
    config.event_buffer = event_buffer;
    config.client_queue = client_queue;
    Host::new(config)
}

struct Client {
    reader: tokio::io::Lines<BufReader<Box<dyn AsyncRead + Unpin>>>,
    writer: Box<dyn AsyncWrite + Unpin>,
    keys: HashMap<String, Value>,
}

impl Client {
    async fn connect(host: &Arc<Host>) -> Self {
        Self::connect_through(host, 1 << 20).await
    }

    async fn connect_through(host: &Arc<Host>, pipe: usize) -> Self {
        let (near, far) = tokio::io::duplex(pipe);
        let (host_reader, host_writer) = tokio::io::split(far);
        tokio::spawn(host.clone().serve_connection(host_reader, host_writer));
        let (reader, writer) = tokio::io::split(near);
        Self::from_stream(reader, writer).await
    }

    #[cfg(unix)]
    async fn socket(host: &Arc<Host>) -> Self {
        let (near, far) = tokio::net::UnixStream::pair().unwrap();
        let (host_reader, host_writer) = far.into_split();
        tokio::spawn(host.clone().serve_connection(host_reader, host_writer));
        let (reader, writer) = near.into_split();
        Self::from_stream(reader, writer).await
    }

    async fn from_stream(
        reader: impl AsyncRead + Unpin + 'static,
        writer: impl AsyncWrite + Unpin + 'static,
    ) -> Self {
        let mut client = Self {
            reader: BufReader::new(Box::new(reader) as Box<dyn AsyncRead + Unpin>).lines(),
            writer: Box::new(writer),
            keys: HashMap::new(),
        };
        let hello = client.recv().await;
        assert_eq!(hello["type"], "host.hello");
        assert_eq!(hello["protocol"], 2);
        client
    }

    async fn send(&mut self, value: Value) {
        self.writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn send_scoped(&mut self, mut value: Value) {
        let session = value["session"].as_str().unwrap();
        value["expected"] = self.keys[session].clone();
        self.send(value).await;
    }

    async fn request_scoped(&mut self, mut value: Value) -> Value {
        let session = value["session"].as_str().unwrap();
        value["expected"] = self.keys[session].clone();
        self.request(value).await
    }

    async fn recv_line(&mut self) -> String {
        tokio::time::timeout(WAIT, self.reader.next_line())
            .await
            .expect("timed out waiting for a message")
            .unwrap()
            .expect("connection closed")
    }

    async fn recv(&mut self) -> Value {
        serde_json::from_str(&self.recv_line().await).unwrap()
    }

    async fn request(&mut self, value: Value) -> Value {
        let id = value["id"].clone();
        self.send(value).await;
        loop {
            let message = self.recv().await;
            if message["type"] == "response" && message["id"] == id {
                if let Some(session) = message["data"]["session"].as_str()
                    && let Some(key) = message["data"].get("key")
                {
                    self.keys.insert(session.to_owned(), key.clone());
                }
                return message;
            }
        }
    }

    async fn create(&mut self, cwd: &Path, extra: Value) -> String {
        let mut command = json!({
            "id": "create", "type": "host.create", "cwd": cwd, "args": MODEL_ARGS,
        });
        command
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        let response = self.request(command).await;
        assert_eq!(response["success"], true, "{response}");
        response["data"]["session"].as_str().unwrap().to_owned()
    }

    async fn collect_until_agent_end(&mut self, session: &str) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            let message = self.recv().await;
            assert_eq!(message["session"], session, "{message}");
            let done = message["type"] == "agent_end";
            events.push(message);
            if done {
                return events;
            }
        }
    }
}

#[tokio::test]
async fn host_create_uses_the_injected_session_ids() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "injected-ids");
    let ids = parking_lot::Mutex::new(
        [
            "00000000-0000-4000-8000-000000000001",
            "00000000-0000-4000-8000-000000000002",
        ]
        .into_iter(),
    );
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.session_id_provider =
        Arc::new(move || uuid::Uuid::parse_str(ids.lock().next().unwrap()).unwrap());
    let host = Host::new(config);
    let mut client = Client::connect(&host).await;

    assert_eq!(
        client.create(&cwd, Value::Null).await,
        "00000000000040008000000000000001"
    );
    assert_eq!(
        client.create(&cwd, Value::Null).await,
        "00000000000040008000000000000002"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn host_create_inherits_the_prompt_clock_store_clock_and_store_ids() {
    use std::sync::atomic::{AtomicU32, Ordering};

    use pixy_core::core::session_environment::SessionIdKind;

    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "injected-store");
    let entry_ids = AtomicU32::new(1);
    let environment = environment(dir.path(), 0)
        .with_prompt_clock(|| "2001-02-03T04:05:06+09:00".parse().unwrap())
        .with_session_clock(|| std::time::SystemTime::UNIX_EPOCH.into())
        .with_session_id_provider(move |kind| match kind {
            SessionIdKind::Header => "12345678-0000-4000-8000-000000000000".parse().unwrap(),
            SessionIdKind::Entry => {
                uuid::Uuid::from_u128(u128::from(entry_ids.fetch_add(1, Ordering::Relaxed)) << 96)
            }
        });
    let host = Host::new(HostConfig::new(environment, dir.path().join("package")));
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let response = client
        .request_scoped(json!({"id": "state", "type": "get_state", "session": session}))
        .await;
    let data = &response["data"];
    assert_eq!(data["sessionId"], "12345678-0000-4000-8000-000000000000");
    let file = Path::new(data["sessionFile"].as_str().unwrap());
    assert_eq!(
        file.file_name().unwrap(),
        "1970-01-01T00-00-00-000Z_12345678-0000-4000-8000-000000000000.jsonl"
    );
    let key = client.keys[&session].clone();
    select_faux(&mut client, &session, &key).await;
    client
        .send_scoped(json!({"id": "p", "type": "prompt", "session": session, "message": "hello"}))
        .await;
    let events = client.collect_until_agent_end(&session).await;
    assert!(texts(&events).contains("first"));
    let captured = snapshot(&mut client, &session).await;
    assert!(
        captured["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["sections"]["environment"].as_str()
                    == Some("<environment>\nDate: 2001-02-03 (UTC+09:00)\n</environment>")
            }),
        "{captured}"
    );
    host.shutdown().await;
}
fn texts(events: &[Value]) -> String {
    events
        .iter()
        .filter(|event| event["type"] == "message_end")
        .map(|event| event["message"].to_string())
        .collect()
}

fn seqs(events: &[Value]) -> Vec<u64> {
    events
        .iter()
        .map(|event| event["seq"].as_u64().unwrap())
        .collect()
}

fn project(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn two_clients_use_two_sessions_at_once() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut one = Client::connect(&host).await;
    let mut two = Client::connect(&host).await;
    let alpha = one.create(&project(dir.path(), "a"), json!({})).await;
    let beta = two.create(&project(dir.path(), "b"), json!({})).await;
    assert_ne!(alpha, beta);

    one.send_scoped(
        json!({"id": "1", "type": "prompt", "session": alpha, "message": "alpha-prompt"}),
    )
    .await;
    two.send_scoped(
        json!({"id": "1", "type": "prompt", "session": beta, "message": "beta-prompt"}),
    )
    .await;

    let first = one.recv().await;
    assert_eq!(
        (
            first["type"].as_str(),
            first["id"].as_str(),
            first["session"].as_str()
        ),
        (Some("response"), Some("1"), Some(alpha.as_str())),
        "{first}"
    );
    let second = two.recv().await;
    assert_eq!(
        (
            second["type"].as_str(),
            second["id"].as_str(),
            second["session"].as_str()
        ),
        (Some("response"), Some("1"), Some(beta.as_str())),
        "{second}"
    );

    let alpha_events = one.collect_until_agent_end(&alpha).await;
    let beta_events = two.collect_until_agent_end(&beta).await;
    assert!(texts(&alpha_events).contains("reply-alpha"));
    assert!(!texts(&alpha_events).contains("reply-beta"));
    assert!(texts(&beta_events).contains("reply-beta"));
    assert!(!texts(&beta_events).contains("reply-alpha"));
    let expected: Vec<u64> = (1..=alpha_events.len() as u64).collect();
    assert_eq!(seqs(&alpha_events), expected);
    let expected: Vec<u64> = (1..=beta_events.len() as u64).collect();
    assert_eq!(seqs(&beta_events), expected);

    let refused = two
        .request(json!({"id": "2", "type": "get_state", "session": alpha}))
        .await;
    assert_eq!(refused["success"], false);

    let listed = one.request(json!({"id": "l", "type": "host.list"})).await;
    assert_eq!(listed["data"]["sessions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn event_lines_are_the_rpc_line_with_session_and_seq_appended() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    client
        .send_scoped(
            json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    let mut checked = 0;
    loop {
        let line = client.recv_line().await;
        let mut wire: serde_json::Map<String, Value> = serde_json::from_str(&line).unwrap();
        if wire["type"] == "response" {
            continue;
        }
        let keys: Vec<&String> = wire.keys().collect();
        assert_eq!(&keys[keys.len() - 3..], ["key", "session", "seq"], "{line}");
        assert_eq!(wire["key"], client.keys[&session]);
        let seq = wire.remove("seq").unwrap();
        let session = wire.remove("session").unwrap();
        wire.insert("session".into(), session);
        wire.insert("seq".into(), seq);
        assert_eq!(pixy_serve::protocol::encode(&Value::Object(wire)), line);
        checked += 1;
        if line.starts_with("{\"type\":\"agent_end\"") {
            break;
        }
    }
    assert!(checked > 3);
}

#[tokio::test]
async fn a_reconnecting_client_receives_the_events_it_missed() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::from_millis(400)), 4096);
    let mut first = Client::connect(&host).await;
    let session = first.create(&project(dir.path(), "a"), json!({})).await;
    first
        .send_scoped(
            json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    let mut seen = Vec::new();
    loop {
        let message = first.recv().await;
        if message["type"] == "agent_start" {
            seen.push(message);
            break;
        }
    }
    let last_seen = seen.last().unwrap()["seq"].as_u64().unwrap();
    drop(first);

    let mut second = Client::connect(&host).await;
    let attached = second
        .request(json!({"id": "a", "type": "host.attach", "session": session, "since": last_seen}))
        .await;
    assert_eq!(attached["success"], true, "{attached}");
    assert_eq!(attached["data"]["gap"], false);
    let missed = second.collect_until_agent_end(&session).await;
    let expected: Vec<u64> = (last_seen + 1..last_seen + 1 + missed.len() as u64).collect();
    assert_eq!(seqs(&missed), expected);
    assert!(texts(&missed).contains("reply-alpha"));

    let mut third = Client::connect(&host).await;
    let replay = third
        .request(json!({"id": "a", "type": "host.attach", "session": session, "since": 0}))
        .await;
    assert_eq!(replay["data"]["firstSeq"], 1);
    let all = third.collect_until_agent_end(&session).await;
    assert_eq!(all.len() as u64, last_seen + missed.len() as u64);
}

#[tokio::test]
async fn reports_a_gap_when_the_buffer_no_longer_holds_the_requested_events() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 3);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    client
        .send_scoped(
            json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    client.collect_until_agent_end(&session).await;

    let mut late = Client::connect(&host).await;
    let attached = late
        .request(json!({"id": "a", "type": "host.attach", "session": session, "since": 0}))
        .await;
    assert_eq!(attached["data"]["gap"], true, "{attached}");
    let first_seq = attached["data"]["firstSeq"].as_u64().unwrap();
    let last_seq = attached["data"]["lastSeq"].as_u64().unwrap();
    assert_eq!(last_seq - first_seq + 1, 3);
    for expected in first_seq..=last_seq {
        assert_eq!(late.recv().await["seq"], expected);
    }
}

#[tokio::test]
async fn sessions_do_not_share_environment_variables() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let one = client
        .create(
            &project(dir.path(), "a"),
            json!({"env": {"PIXY_SERVE_PROBE": "probe-one"}}),
        )
        .await;
    let two = client
        .create(
            &project(dir.path(), "b"),
            json!({"env": {"PIXY_SERVE_PROBE": "probe-two"}}),
        )
        .await;
    for (session, expected) in [(&one, "probe-one"), (&two, "probe-two")] {
        let response = client
            .request_scoped(json!({
                "id": "bash", "type": "bash", "session": session,
                "command": "echo $PIXY_SERVE_PROBE",
            }))
            .await;
        assert_eq!(response["success"], true, "{response}");
        assert_eq!(response["data"]["output"], format!("{expected}\n"));
    }
}

#[tokio::test]
async fn a_panicking_session_reports_exit_and_finishes_pending_requests() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_acceptance = Some(Arc::new(|command| {
        assert_ne!(
            command["type"], "get_messages",
            "simulated session task panic"
        );
        None
    }));
    assert_panicking_session_closes(&cwd, config).await;
}

#[tokio::test]
async fn a_session_command_panicking_after_yield_reports_exit_and_finishes_pending_requests() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_snapshot_response = Some(Arc::new(|| {
        Box::pin(async {
            tokio::task::yield_now().await;
            panic!("simulated session command panic after yielding");
        })
    }));
    assert_panicking_session_closes(&cwd, config).await;
}

async fn assert_panicking_session_closes(cwd: &Path, config: HostConfig) {
    let host = Host::new(config);
    let mut client = Client::connect(&host).await;
    let session = client.create(cwd, json!({})).await;
    tokio::time::pause();

    client
        .send(json!({"id": "panic", "type": "get_messages", "session": session}))
        .await;
    let closed = receive_until(&mut client, |wire| wire["type"] == "host.session_closed").await;
    assert_eq!(closed["session"], session);
    assert_eq!(closed["exitCode"], 1);
    let failure = client.recv().await;
    assert_eq!(failure["id"], "panic");
    assert_eq!(failure["success"], false);
    let list = client
        .request(json!({"id": "list", "type": "host.list"}))
        .await;
    assert_eq!(list["data"]["sessions"][0]["state"], "closed");
}

#[tokio::test]
async fn closing_a_session_reports_it_and_keeps_the_others_running() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let doomed = client.create(&project(dir.path(), "a"), json!({})).await;
    let kept = client.create(&project(dir.path(), "b"), json!({})).await;

    let closing = client
        .request(json!({"id": "c", "type": "host.close", "session": doomed}))
        .await;
    assert_eq!(closing["success"], true, "{closing}");
    loop {
        let message = client.recv().await;
        if message["type"] == "host.session_closed" {
            assert_eq!(message["session"], doomed);
            break;
        }
    }
    let refused = client
        .request(json!({"id": "s", "type": "get_state", "session": doomed}))
        .await;
    assert_eq!(refused["success"], false);
    let state = client
        .request(json!({"id": "s", "type": "get_state", "session": kept}))
        .await;
    assert_eq!(state["success"], true, "{state}");

    let listed = client
        .request(json!({"id": "l", "type": "host.list"}))
        .await;
    let states: Vec<&str> = listed["data"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["closed", "running"]);
}

#[tokio::test]
async fn unknown_session_command_returns_its_type_without_changing_the_session() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    let before = snapshot(&mut client, &session).await;
    let response = client
        .request(json!({
            "id": "unknown",
            "type": "unregistered",
            "session": session,
            "expected": before["key"],
            "arguments": {"type": "new_session"},
        }))
        .await;
    assert_eq!(
        response,
        json!({
            "type": "response",
            "id": "unknown",
            "command": "unregistered",
            "success": false,
            "error": "Unknown command: unregistered",
            "code": "unknown_command",
            "session": session,
        })
    );
    let after = snapshot(&mut client, &session).await;
    assert_eq!(after, before);
}

#[tokio::test]
async fn every_conversation_write_requires_expected() {
    use RpcCommand::*;

    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    let current = snapshot(&mut client, &session).await["key"].clone();
    for &command in RpcCommand::ALL {
        if matches!(
            command,
            GetState
                | GetAvailableModels
                | GetAvailableThinkingLevels
                | GetSessionStats
                | ExportHtml
                | GetForkMessages
                | GetEntries
                | GetTree
                | GetLastAssistantText
                | GetMessages
                | GetCommands
        ) {
            continue;
        }
        let name = command.name();
        let response = client
            .request(json!({"id": name, "type": name, "session": session}))
            .await;
        assert_eq!(response["success"], false, "{response}");
        assert_eq!(response["command"], name, "{response}");
        assert_eq!(response["code"], "missing_expected", "{response}");
        assert_eq!(response["data"]["current"], current, "{response}");
    }
}

#[tokio::test]
async fn rejects_malformed_and_unaddressed_commands() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    client.writer.write_all(b"not json\n").await.unwrap();
    let parse = client.recv().await;
    assert_eq!(
        (parse["command"].as_str(), parse["success"].as_bool()),
        (Some("parse"), Some(false))
    );

    for command in [
        json!({"id": "1", "type": "get_state"}),
        json!({"id": "2", "type": "host.nope"}),
        json!({"id": "3", "type": "host.attach", "session": "missing"}),
        json!({"id": "4", "type": "host.create", "cwd": "relative"}),
    ] {
        let response = client.request(command).await;
        assert_eq!(response["success"], false, "{response}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn listens_on_a_private_socket_in_the_agent_dir() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let socket = pixy_serve::endpoint(host.environment()).unwrap();
    assert_eq!(socket, dir.path().join("agent").join("serve.sock"));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(pixy_serve::run(host.clone(), async {
        let _ = stopped.await;
    }));
    for _ in 0..200 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(hello["type"], "host.hello");
    writer
        .write_all(b"{\"id\":\"l\",\"type\":\"host.list\"}\n")
        .await
        .unwrap();
    let listed: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(listed["data"]["sessions"], json!([]));

    let second = pixy_serve::run(host.clone(), std::future::pending()).await;
    assert_eq!(second.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert!(!socket.exists());
}

#[tokio::test]
async fn a_response_to_a_detached_client_still_reaches_only_that_client() {
    let dir = TempDir::new().unwrap();
    let (entered, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_acceptance = Some(Arc::new({
        let (entered, release) = (entered.clone(), release.clone());
        move |command| {
            (command.get("hold") == Some(&Value::Bool(true))).then(|| {
                let (entered, release) = (entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                }) as futures::future::BoxFuture<'static, ()>
            })
        }
    }));
    let host = Host::new(config);
    #[cfg(unix)]
    let (mut one, mut two) = (Client::socket(&host).await, Client::socket(&host).await);
    #[cfg(not(unix))]
    let (mut one, mut two) = (Client::connect(&host).await, Client::connect(&host).await);
    let session = one.create(&project(dir.path(), "a"), json!({})).await;
    let attached = two
        .request(json!({"id": "a", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attached["success"], true);

    one.send(json!({"id": "slow", "type": "get_state", "session": session, "hold": true}))
        .await;
    tokio::time::timeout(WAIT, entered.notified())
        .await
        .unwrap();
    let detached = one
        .request(json!({"id": "d", "type": "host.detach", "session": session}))
        .await;
    assert_eq!(detached["data"]["detached"], true);
    release.notify_one();

    let response = tokio::time::timeout(Duration::from_secs(5), one.recv())
        .await
        .expect("the detached connection did not receive its response");
    assert_eq!(response["id"], "slow", "{response}");
    assert_eq!(response["session"], session);
    assert_eq!(response["success"], true);

    two.send(json!({"id": "m", "type": "get_state", "session": session}))
        .await;
    let response = two.recv().await;
    assert_eq!(response["id"], "m", "{response}");
    assert_eq!(response["success"], true);

    let renamed = two
        .request_scoped(json!({
            "id": "rename", "type": "set_session_name", "session": session, "name": "after detach",
        }))
        .await;
    assert_eq!(renamed["success"], true, "{renamed}");
    one.send(json!({"id": "list", "type": "host.list"})).await;
    let listed = one.recv().await;
    assert_eq!(listed["id"], "list", "{listed}");
}

#[tokio::test]
async fn replays_more_events_than_the_client_queue_holds_and_continues_live() {
    let dir = TempDir::new().unwrap();
    let host = host_queued(dir.path(), mock_llm(Duration::ZERO), 256, 8);
    let mut first = Client::connect(&host).await;
    let session = first.create(&project(dir.path(), "a"), json!({})).await;
    for turn in 0..4 {
        first
            .send_scoped(json!({"id": format!("p{turn}"), "type": "prompt", "session": session, "message": "alpha-prompt"}))
            .await;
        first.collect_until_agent_end(&session).await;
    }

    let mut late = Client::connect(&host).await;
    let attached = late
        .request(json!({"id": "a", "type": "host.attach", "session": session, "since": 0}))
        .await;
    let last = attached["data"]["lastSeq"].as_u64().unwrap();
    assert!(last > 8, "{attached}");
    assert_eq!(attached["data"]["gap"], false);
    for expected in 1..=last {
        let event = late.recv().await;
        assert_eq!(event["seq"], expected, "{event}");
    }
    late.send_scoped(
        json!({"id": "live", "type": "prompt", "session": session, "message": "beta-prompt"}),
    )
    .await;
    let mut next = last + 1;
    loop {
        let message = late.recv().await;
        if message["type"] == "response" {
            continue;
        }
        assert_eq!(message["seq"], next, "{message}");
        next += 1;
        if message["type"] == "agent_end" {
            break;
        }
    }
}

#[tokio::test]
async fn bash_updates_carry_the_clients_own_id() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    client
        .send_scoped(json!({"id": "mine", "type": "bash", "session": session, "command": "echo a; sleep 0.3; echo b"}))
        .await;
    client
        .send_scoped(json!({"type": "bash", "session": session, "command": "echo c"}))
        .await;
    let mut responses = 0;
    while responses < 2 {
        let message = client.recv().await;
        match message["type"].as_str().unwrap() {
            "bash_execution_update" => {
                if let Some(id) = message.get("id") {
                    assert_eq!(id, "mine", "{message}");
                }
            }
            "response" => responses += 1,
            _ => {}
        }
    }
}

#[tokio::test]
async fn answers_two_sessions_that_use_the_same_command_id_apart() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let one = client.create(&project(dir.path(), "a"), json!({})).await;
    let two = client.create(&project(dir.path(), "b"), json!({})).await;
    client
        .send(json!({"id": "1", "type": "get_state", "session": one}))
        .await;
    client
        .send(json!({"id": "1", "type": "get_state", "session": two}))
        .await;
    let mut answered = Vec::new();
    while answered.len() < 2 {
        let message = client.recv().await;
        if message["type"] == "response" {
            assert_eq!(message["id"], "1");
            answered.push(message["session"].as_str().unwrap().to_owned());
        }
    }
    answered.sort();
    let mut expected = vec![one.clone(), two];
    expected.sort();
    assert_eq!(answered, expected);

    client
        .send(json!({"id": "1", "type": "get_state", "session": "missing"}))
        .await;
    loop {
        let message = client.recv().await;
        if message["type"] == "response" {
            assert_eq!(message["success"], false);
            assert_eq!(message["session"], "missing");
            break;
        }
    }
}

#[tokio::test]
async fn lists_the_directory_of_the_session() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let cwd = project(dir.path(), "a");
    client.create(&cwd, json!({})).await;
    let listed = client
        .request(json!({"id": "l", "type": "host.list"}))
        .await;
    let reported = listed["data"]["sessions"][0]["cwd"].as_str().unwrap();
    assert_eq!(
        fs::canonicalize(reported).unwrap(),
        fs::canonicalize(&cwd).unwrap()
    );
}

#[tokio::test]
async fn refuses_new_sessions_after_shutdown() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let mut client = Client::connect(&host).await;
    let session = client.create(&project(dir.path(), "a"), json!({})).await;
    host.shutdown().await;
    let listed = client
        .request(json!({"id": "l", "type": "host.list"}))
        .await;
    assert_eq!(listed["data"]["sessions"][0]["state"], "closed");
    assert_eq!(listed["data"]["sessions"][0]["session"], session);
    let refused = client
        .request(json!({
            "id": "c", "type": "host.create", "cwd": project(dir.path(), "b"), "args": MODEL_ARGS,
        }))
        .await;
    assert_eq!(refused["success"], false);
    assert!(
        refused["error"].as_str().unwrap().contains("shutting down"),
        "{refused}"
    );
}

#[tokio::test]
async fn host_shutdown_acknowledges_repeats_and_refuses_new_sessions() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let mut one = Client::connect(&host).await;
    let mut two = Client::connect(&host).await;
    let cwd = project(dir.path(), "a");
    let session = one.create(&cwd, json!({})).await;

    for (client, id) in [(&mut one, "first"), (&mut two, "repeat")] {
        let reply = client
            .request(json!({"id": id, "type": "host.shutdown"}))
            .await;
        assert_eq!(
            reply,
            json!({"id": id, "type": "response", "command": "host.shutdown", "success": true})
        );
    }
    for request in [
        json!({"id": "attach", "type": "host.attach", "session": session}),
        json!({"id": "create", "type": "host.create", "cwd": cwd, "args": MODEL_ARGS}),
    ] {
        let reply = two.request(request).await;
        assert_eq!(reply["success"], false, "{reply}");
        assert_eq!(reply["error"], "The host is shutting down");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn does_not_delete_a_file_that_is_not_a_stale_socket() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let socket = pixy_serve::endpoint(host.environment()).unwrap();
    fs::write(&socket, "keep me").unwrap();
    let outcome = pixy_serve::run(host, std::future::pending()).await;
    assert_eq!(
        outcome.unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_to_string(&socket).unwrap(), "keep me");
}

#[tokio::test]
async fn live_events_produced_during_a_blocked_replay_arrive_in_order_without_a_disconnect() {
    let dir = TempDir::new().unwrap();
    let host = host_queued(dir.path(), mock_llm(Duration::ZERO), 1024, 64);
    let mut first = Client::connect(&host).await;
    let session = first.create(&project(dir.path(), "a"), json!({})).await;
    for turn in 0..8 {
        first
            .send_scoped(json!({"id": format!("p{turn}"), "type": "prompt", "session": session, "message": "alpha-prompt"}))
            .await;
        first.collect_until_agent_end(&session).await;
    }

    let mut late = Client::connect_through(&host, 256).await;
    let attached = late
        .request(json!({"id": "a", "type": "host.attach", "session": session, "since": 0}))
        .await;
    let last = attached["data"]["lastSeq"].as_u64().unwrap();
    assert!(last > 72, "{attached}");

    first
        .send_scoped(
            json!({"id": "live", "type": "prompt", "session": session, "message": "beta-prompt"}),
        )
        .await;
    first.collect_until_agent_end(&session).await;

    let mut next = 1;
    loop {
        let message = late.recv().await;
        if message["type"] == "response" {
            continue;
        }
        assert_eq!(message["seq"], next, "{message}");
        next += 1;
        if message["type"] == "agent_end" && next > last + 1 {
            break;
        }
    }
}

#[cfg(unix)]
async fn set_name(client: &mut Client, session: &str, name: &str) {
    let response = client
        .request_scoped(json!({
            "id": "rename", "type": "set_session_name", "session": session, "name": name,
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
}

#[cfg(unix)]
#[tokio::test]
async fn two_replays_share_a_small_queue_with_live_events_and_responses() {
    let dir = TempDir::new().unwrap();
    let host = host_queued(dir.path(), 0, 16, 1);
    let mut owner = Client::socket(&host).await;
    let sessions = [
        owner.create(&project(dir.path(), "a"), json!({})).await,
        owner.create(&project(dir.path(), "b"), json!({})).await,
    ];
    let payload = "a".repeat(256 * 1024);
    for session in &sessions {
        for index in 1..=4 {
            set_name(&mut owner, session, &format!("{index}-{payload}")).await;
        }
    }

    let mut late = Client::socket(&host).await;
    for (id, session) in sessions.iter().enumerate() {
        late.send(json!({"id": id, "type": "host.attach", "session": session, "since": 0}))
            .await;
    }
    late.send(json!({"id": "list", "type": "host.list"})).await;
    late.send(json!({"id": "state", "type": "get_state", "session": sessions[1]}))
        .await;

    for session in &sessions {
        set_name(&mut owner, session, "live").await;
    }

    let mut attached = [false; 2];
    let mut seen = [0; 2];
    let mut controls = [false; 2];
    while seen != [5, 5] || controls != [true; 2] {
        let wire = late.recv().await;
        if wire["type"] == "response" {
            assert_eq!(wire["success"], true, "{wire}");
            if let Some(index @ 0..=1) = wire["id"].as_u64() {
                let index = index as usize;
                assert_eq!(wire["data"]["session"], sessions[index]);
                assert_eq!(wire["data"]["lastSeq"], 4);
                assert_eq!(wire["data"]["gap"], false);
                attached[index] = true;
            } else {
                let index = match wire["id"].as_str() {
                    Some("list") => 0,
                    Some("state") => {
                        assert_eq!(wire["session"], sessions[1]);
                        1
                    }
                    _ => panic!("unexpected response {wire}"),
                };
                assert_ne!(seen, [5, 5]);
                assert!(!controls[index], "{wire}");
                controls[index] = true;
            }
            continue;
        }
        assert_eq!(wire["type"], "session_info_changed");
        let index = sessions
            .iter()
            .position(|id| wire["session"] == *id)
            .unwrap();
        assert!(attached[index]);
        seen[index] += 1;
        assert_eq!(wire["seq"], seen[index]);
        if seen[index] == 4 {
            assert!(seen[1 - index] > 0, "one replay starved the other");
        }
        if seen[index] == 5 {
            assert_eq!(wire["name"], "live");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_slow_subscription_reports_a_gap_and_resyncs_on_the_same_connection() {
    let dir = TempDir::new().unwrap();
    let host = host_queued(dir.path(), 0, 3, 1);
    let mut owner = Client::socket(&host).await;
    let session = owner.create(&project(dir.path(), "a"), json!({})).await;
    let mut slow = Client::socket(&host).await;
    let attached = slow
        .request(json!({"id": "attach", "type": "host.attach", "session": session, "since": 0}))
        .await;
    assert_eq!(attached["data"]["gap"], false);

    let payload = "a".repeat(256 * 1024);
    for index in 1..=8 {
        set_name(&mut owner, &session, &format!("{index}-{payload}")).await;
    }
    set_name(&mut owner, &session, "snapshot title").await;

    let mut seen = 0;
    let first = loop {
        let wire = slow.recv().await;
        assert_eq!(wire["session"], session);
        if wire["type"] == "host.gap" {
            break wire["firstSeq"].as_u64().unwrap();
        }
        seen += 1;
        assert_eq!(wire["seq"], seen);
    };
    assert_eq!(first, 7);
    assert!(first > seen + 1);
    for seq in first..=9 {
        assert_eq!(slow.recv().await["seq"], seq);
    }

    let recovered = snapshot(&mut slow, &session).await;
    assert_eq!(recovered["snapshotSeq"], 9);
    assert_eq!(recovered["state"]["sessionName"], "snapshot title");
    set_name(&mut owner, &session, "after snapshot").await;
    let live = slow.recv().await;
    assert_eq!(live["seq"], 10);
    assert_eq!(live["name"], "after snapshot");
}

fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn a_session_home_override_decides_where_tilde_paths_resolve() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let home = project(dir.path(), "other-home");
    let created = client
        .request(json!({
            "id": "c", "type": "host.create", "cwd": project(dir.path(), "a"),
            "args": ["--model", "mock/mock-1", "--session-dir", "~/sessions"],
            "env": {"HOME": home.to_string_lossy(), "USERPROFILE": home.to_string_lossy()},
        }))
        .await;
    assert_eq!(created["success"], true, "{created}");
    let session = created["data"]["session"].as_str().unwrap().to_owned();
    client
        .send_scoped(
            json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    client.collect_until_agent_end(&session).await;
    for _ in 0..100 {
        if !files_under(&home.join("sessions")).is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no session file under {}", home.join("sessions").display());
}

#[tokio::test]
async fn lists_stored_sessions_from_the_configured_session_directory() {
    let dir = TempDir::new().unwrap();
    let custom = dir.path().join("custom-sessions");
    let environment = environment_with(
        dir.path(),
        mock_llm(Duration::ZERO),
        vec![(
            "PIXY_CODING_AGENT_SESSION_DIR".to_owned(),
            custom.to_string_lossy().into_owned(),
        )],
    );
    let host = Host::new(HostConfig::new(environment, dir.path().join("package")));
    let mut client = Client::connect(&host).await;
    let cwd = project(dir.path(), "a");
    let created = client
        .request(json!({
            "id": "c", "type": "host.create", "cwd": cwd, "args": ["--model", "mock/mock-1"],
        }))
        .await;
    assert_eq!(created["success"], true, "{created}");
    let session = created["data"]["session"].as_str().unwrap().to_owned();
    client
        .send_scoped(
            json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    client.collect_until_agent_end(&session).await;

    for all in [false, true] {
        let mut found = 0;
        for _ in 0..100 {
            let listed = client
                .request(json!({"id": "l", "type": "host.list_stored", "cwd": cwd, "all": all}))
                .await;
            assert_eq!(listed["success"], true, "{listed}");
            found = listed["data"]["sessions"].as_array().unwrap().len();
            if found == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(found, 1, "all={all}");
    }
}

fn tunnel_proxy() -> (u16, std::sync::mpsc::Receiver<String>) {
    use std::net::TcpStream;

    let (sent, received) = std::sync::mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        while let Ok((mut client, _)) = listener.accept() {
            let mut buffer = [0_u8; 2048];
            let read = client.read(&mut buffer).unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let line = text.lines().next().unwrap_or("").to_owned();
            let target = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            let _ = sent.send(line);
            let Ok(mut upstream) = TcpStream::connect(&target) else {
                continue;
            };
            let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            let (mut client_read, mut upstream_write) =
                (client.try_clone().unwrap(), upstream.try_clone().unwrap());
            thread::spawn(move || {
                let _ = std::io::copy(&mut client_read, &mut upstream_write);
            });
            let _ = std::io::copy(&mut upstream, &mut client);
        }
    });
    (port, received)
}

#[tokio::test]
async fn sends_session_requests_through_the_global_http_proxy() {
    let dir = TempDir::new().unwrap();
    let origin = mock_llm(Duration::ZERO);
    let (proxy, proxied) = tunnel_proxy();
    let host = host_with(dir.path(), origin, 4096);
    fs::write(
        dir.path().join("agent").join("settings.json"),
        json!({"httpProxy": format!("http:{}127.0.0.1:{proxy}", "//")}).to_string(),
    )
    .unwrap();
    let mut client = Client::connect(&host).await;
    let session = client
        .create(&project(dir.path(), "proxied"), json!({}))
        .await;

    client
        .send_scoped(
            json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}),
        )
        .await;
    let events = client.collect_until_agent_end(&session).await;

    assert!(texts(&events).contains("reply-alpha"));
    let expected = format!("CONNECT 127.0.0.1:{origin} HTTP/1.1");
    let mut seen = Vec::new();
    while !seen.contains(&expected) {
        seen.push(proxied.recv_timeout(WAIT).unwrap());
    }
}

#[tokio::test]
async fn removes_the_terminal_token_from_the_session_environment() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    let session = client
        .create(
            &project(dir.path(), "a"),
            json!({"env": {"OSC7577_TOKEN": "secret-token"}}),
        )
        .await;
    let response = client
        .request_scoped(json!({
            "id": "bash", "type": "bash", "session": session,
            "command": "echo \"[$OSC7577_TOKEN]\"",
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["output"], "[]\n");
}

#[tokio::test]
async fn pins_a_relative_agent_dir_to_the_folder_the_session_started_in() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let start = project(dir.path(), "start");
    let relative = start.join("rel-agent");
    fs::create_dir_all(&relative).unwrap();
    fs::copy(
        dir.path().join("agent").join("models.json"),
        relative.join("models.json"),
    )
    .unwrap();
    let other = project(dir.path(), "other");
    let stored = dir.path().join("stored.jsonl");
    fs::write(
        &stored,
        format!(
            "{}\n",
            json!({
                "type": "session", "version": 3,
                "id": "11111111-2222-4333-8444-555555555555",
                "timestamp": "2026-01-01T00:00:00.000Z",
                "cwd": other.to_string_lossy(),
            })
        ),
    )
    .unwrap();
    let mut client = Client::connect(&host).await;
    let response = client
        .request(json!({
            "id": "create", "type": "host.create", "cwd": start,
            "args": ["--session", stored, "--model", "mock/mock-1"],
            "env": {"PIXY_CODING_AGENT_DIR": "rel-agent"},
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
}

#[tokio::test]
async fn hosted_rpc_delivers_session_diagnostics_as_stderr() {
    let _run_without_stdout = |runtime, process, input, host| {
        pixy_core::modes::rpc::rpc_mode::run_hosted_rpc_mode(runtime, process, input, host)
    };

    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 16);
    let cwd = project(dir.path(), "a");
    let pattern = r#"{"type":"agent_start"}"#;
    fs::write(
        dir.path().join("agent/settings.json"),
        json!({"enabledModels": [pattern]}).to_string(),
    )
    .unwrap();
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, Value::Null).await;
    client
        .send_scoped(json!({"id": "new", "type": "new_session", "session": session}))
        .await;

    let mut diagnostics = Vec::new();
    let mut changed = None;
    loop {
        let message = client.recv().await;
        match message["type"].as_str().unwrap() {
            "host.conversation_changed" => changed = message["seq"].as_u64(),
            "host.stderr" => diagnostics.push(message),
            "response" => {
                assert_eq!(message["id"], "new");
                assert_eq!(message["success"], true, "{message}");
                break;
            }
            kind => panic!("unexpected {kind} message: {message}"),
        }
    }
    assert_eq!(
        diagnostics,
        [json!({
            "type": "host.stderr",
            "text": format!("Warning: No models match pattern \"{pattern}\""),
            "session": session,
            "seq": changed.unwrap() + 1,
        })]
    );
}

#[tokio::test]
async fn reports_a_broken_extra_ca_file_once_in_the_session_diagnostics() {
    let dir = TempDir::new().unwrap();
    let broken = dir.path().join("broken.pem");
    fs::write(&broken, "not a certificate").unwrap();
    let broken_path = broken.to_string_lossy().into_owned();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut client = Client::connect(&host).await;
    client
        .send(json!({
            "id": "create", "type": "host.create",
            "cwd": project(dir.path(), "a"), "args": MODEL_ARGS,
            "env": {"NODE_EXTRA_CA_CERTS": broken_path.clone()},
        }))
        .await;
    let mut warnings = 0;
    loop {
        let message = client.recv().await;
        if message["type"] == "response" && message["id"] == "create" {
            assert_eq!(message["success"], true, "{message}");
            let session = message["data"]["session"].as_str().unwrap().to_owned();
            client
                .keys
                .insert(session.clone(), message["data"]["key"].clone());
            client
                .send_scoped(json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}))
                .await;
        }
        if message["type"] == "host.stderr"
            && message["text"].as_str().is_some_and(|text| {
                text.contains(&format!("Ignoring extra certs from `{broken_path}`"))
            })
        {
            warnings += 1;
        }
        if message["type"] == "agent_end" {
            break;
        }
    }
    assert_eq!(warnings, 1);
}

fn faux_model(cwd: &Path) -> Value {
    let agent = cwd.parent().unwrap().join("agent");
    let extensions = agent.join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(agent.join("settings.json"), r#"{"toolMode":"direct"}"#).unwrap();
    let path = extensions.join("faux.ts");
    let source = r#"
import { AssistantMessageEventStream } from "$AI_MODULE";
import { Type } from "typebox";

export default function (pixy) {
  const waitFor = async (path) => {
    for (;;) {
      try {
        await pixy.fs.readFile(path, { encoding: "utf-8" });
        return;
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    }
  };
  pixy.registerTool({
    name: "gated_tool", label: "Gated Tool", description: "Wait for the test",
    parameters: Type.Object({}),
    async execute(_id, _params, _signal, update, ctx) {
      update?.({ content: [{ type: "text", text: "running" }] });
      const answer = await ctx.ui.input("Finish tool");
      return { content: [{ type: "text", text: `tool finished: ${answer}` }] };
    },
  });
  pixy.registerCommand("ask-ui", {
    async handler(args, ctx) {
      ctx.ui.notify("Starting question");
      await ctx.ui.input("Standalone question", undefined, { timeout: Number(args) });
    },
  });
  pixy.registerCommand("replace-with-late-output", {
    async handler(_args, ctx) {
      await ctx.newSession({ withSession() { throw new Error("old conversation"); } });
    },
  });
  pixy.registerProvider("faux", {
    baseUrl: "https://example.test", apiKey: "test-key", api: "faux-api",
    models: [{ id: "faux-1", name: "Faux", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 128000, maxTokens: 4096 }],
    streamSimple(model, context) {
      const stream = new AssistantMessageEventStream();
      (async () => {
        await pixy.fs.writeFile("calls", "call\n", { flag: "a" });
        const last = context.messages.at(-1);
        const callTool = last.role === "user" && JSON.stringify(last).includes("gated");
        const message = {
          role: "assistant", content: [{ type: "text", text: "" }],
          api: model.api, provider: model.provider, model: model.id, timestamp: 1,
          usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } },
          stopReason: callTool ? "toolUse" : "stop",
        };
        stream.push({ type: "start", partial: message });
        stream.push({ type: "text_start", contentIndex: 0, partial: message });
        message.content[0].text = "first";
        stream.push({ type: "text_delta", contentIndex: 0, delta: "first", partial: message });
        if (callTool) {
          await waitFor("finish-text");
          message.content[0].text += " second";
          stream.push({ type: "text_delta", contentIndex: 0, delta: " second", partial: message });
        }
        stream.push({ type: "text_end", contentIndex: 0, content: message.content[0].text, partial: message });
        if (callTool) {
          const toolCall = { type: "toolCall", id: "tool-1", name: "gated_tool", arguments: {} };
          message.content.push(toolCall);
          stream.push({ type: "toolcall_start", contentIndex: 1, partial: message });
          stream.push({ type: "toolcall_end", contentIndex: 1, toolCall, partial: message });
          if (JSON.stringify(last).includes("gated replay")) await waitFor("finish-assistant");
        }
        stream.push({ type: "done", reason: message.stopReason, message });
        stream.end();
      })();
      return stream;
    },
  });
}
"#;
    fs::write(
        &path,
        source.replace("$AI_MODULE", pixy_identity::EXTENSION_AI_MODULE),
    )
    .unwrap();
    json!(["--no-builtin-tools"])
}

async fn select_faux(client: &mut Client, session: &str, expected: &Value) {
    let response = client
        .request(json!({
            "id": "faux", "type": "set_model", "session": session, "expected": expected,
            "provider": "faux", "modelId": "faux-1",
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
}

async fn snapshot(client: &mut Client, session: &str) -> Value {
    let response = client
        .request(json!({"id": "snapshot", "type": "get_messages", "session": session}))
        .await;
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["key"], response["data"]["key"]);
    response["data"].clone()
}

#[cfg(unix)]
fn assert_activity(summary: &Value, seq: &Value, streaming: bool, pending: u64) {
    assert_eq!(summary["lastSeq"], *seq, "{summary}");
    assert_eq!(summary["isStreaming"], streaming, "{summary}");
    assert_eq!(summary["pendingUiRequestCount"], pending, "{summary}");
    assert!(summary.get("messages").is_none(), "{summary}");
}

#[cfg(unix)]
async fn listed_session(client: &mut Client, session: &str) -> Value {
    let listed = client
        .request(json!({"id": "list", "type": "host.list"}))
        .await;
    listed["data"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["session"] == session)
        .unwrap()
        .clone()
}

#[cfg(unix)]
#[tokio::test]
async fn hosted_reads_and_writes_use_conversation_identity() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let ready = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_acceptance = Some(Arc::new({
        let (ready, release) = (ready.clone(), release.clone());
        move |command| {
            (command.get("message") == Some(&json!("held prompt"))).then(|| {
                let (ready, release) = (ready.clone(), release.clone());
                Box::pin(async move {
                    ready.notify_one();
                    release.notified().await;
                }) as futures::future::BoxFuture<'static, ()>
            })
        }
    }));
    let host = Host::new(config);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let key = one.keys[&session].clone();
    select_faux(&mut one, &session, &key).await;
    let before = snapshot(&mut one, &session).await;
    let first = &before["key"];
    assert_eq!(first["generation"], 1);
    assert_eq!(before["state"]["model"]["provider"], "faux", "{before}");

    let attached = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session, "since": before["snapshotSeq"]}))
        .await;
    assert_eq!(attached["data"]["key"], *first);
    let a_file = attached["data"]["sessionFile"].clone();
    assert!(a_file.is_string(), "{attached}");
    assert_eq!(attached["data"]["lastSeq"], before["snapshotSeq"]);
    assert_eq!(attached["data"]["cwd"], json!(cwd));
    assert!(attached["data"].get("title").is_some());
    assert!(attached["data"].get("messages").is_none());

    one.send(json!({"id": "held", "type": "prompt", "session": session, "message": "held prompt", "expected": first})).await;
    tokio::time::timeout(WAIT, ready.notified()).await.unwrap();
    two.send(json!({"id": "switch", "type": "new_session", "session": session, "expected": first}))
        .await;
    let changed = two.recv().await;
    assert_eq!(changed["type"], "host.conversation_changed");
    assert_eq!(changed["previous"], *first);
    assert_eq!(
        changed["seq"].as_u64().unwrap(),
        before["snapshotSeq"].as_u64().unwrap() + 1
    );
    assert_eq!(one.recv().await, changed);
    let switched = two.recv().await;
    let second = &changed["current"];
    assert_eq!(switched["key"], *first);
    assert_eq!(switched["data"]["current"], *second);
    assert_eq!(second["generation"], 2);

    let b_before = snapshot(&mut two, &session).await;
    release.notify_one();
    let delayed = one.recv().await;
    assert_eq!(delayed["id"], "held");
    for response in [
        delayed,
        one.request(json!({"id": "stale", "type": "prompt", "session": session, "message": "alpha-prompt", "expected": first})).await,
    ] {
        assert_eq!(response["success"], false);
        assert_eq!(response["code"], "stale_conversation");
        assert_eq!(response["key"], *first);
        assert_eq!(response["data"]["current"], *second);
        assert!(response["error"].is_string());
    }
    let missing = one.request(json!({"id": "missing", "type": "prompt", "session": session, "message": "alpha-prompt"})).await;
    assert_eq!(missing["code"], "missing_expected");
    assert_eq!(missing["data"]["current"], *second);
    let b_after = snapshot(&mut one, &session).await;
    assert_eq!(b_after["messages"], b_before["messages"]);
    assert_eq!(b_after["queue"], b_before["queue"]);
    assert!(!cwd.join("calls").exists());

    let stale_attach = two.request(json!({
        "id": "attach", "type": "host.attach", "session": session, "expectedConversationId": first["conversationId"]
    })).await;
    assert_eq!(stale_attach["code"], "stale_conversation");
    assert_eq!(stale_attach["data"]["current"], *second);
    let listed = two
        .request(json!({"id": "list", "type": "host.list"}))
        .await;
    let row = &listed["data"]["sessions"][0];
    assert_eq!(row["key"], *second);
    assert_eq!(row["sessionFile"], changed["sessionFile"]);
    assert_eq!(row["lastSeq"], changed["seq"]);
    assert!(row.get("messages").is_none());

    let closed = one
        .request(json!({"id": "close", "type": "host.close", "session": session}))
        .await;
    assert_eq!(closed["success"], true);
    let closed_event = one.recv().await;
    assert_eq!(closed_event["type"], "host.session_closed");
    let listed = two
        .request(json!({"id": "closed-list", "type": "host.list"}))
        .await;
    let closed = &listed["data"]["sessions"][0];
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["key"], *second);
    assert_eq!(closed["sessionFile"], row["sessionFile"]);
    assert_activity(closed, &closed_event["seq"], false, 0);
    let attached = two
        .request(json!({"id": "closed-attach", "type": "host.attach", "session": session, "since": closed["lastSeq"]}))
        .await;
    assert_eq!(attached["data"]["state"], "closed");
    assert_activity(&attached["data"], &closed_event["seq"], false, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn an_accepted_prompt_and_late_extension_output_keep_the_original_key() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let first = one.keys[&session].clone();
    select_faux(&mut one, &session, &first).await;
    let before = snapshot(&mut one, &session).await;
    let attached = two.request(json!({
        "id": "attach", "type": "host.attach", "session": session, "since": before["snapshotSeq"]
    })).await;

    let accepted = one.request(json!({
        "id": "prompt", "type": "prompt", "session": session, "message": "accepted before switch", "expected": first
    })).await;
    assert_eq!(accepted["success"], true, "{accepted}");
    assert_eq!(accepted["key"], first);
    let old_events = one.collect_until_agent_end(&session).await;
    assert!(texts(&old_events).contains("first"), "{old_events:?}");
    loop {
        if one.recv().await["type"] == "agent_settled" {
            break;
        }
    }
    let old = snapshot(&mut one, &session).await;
    let replacement = one.request(json!({
        "id": "replace", "type": "prompt", "session": session, "message": "/replace-with-late-output", "expected": first
    })).await;
    assert_eq!(replacement["key"], first);

    let mut previous_seq = old["snapshotSeq"].as_u64().unwrap();
    let mut second = None;
    loop {
        let event = two.recv().await;
        let Some(seq) = event["seq"].as_u64() else {
            continue;
        };
        if seq <= previous_seq {
            continue;
        }
        assert_eq!(seq, previous_seq + 1);
        previous_seq = seq;
        if event["type"] == "host.conversation_changed" {
            assert_eq!(event["previous"], first);
            second = Some(event["current"].clone());
        }
        if event["type"] == "extension_error"
            && event["error"]
                .as_str()
                .unwrap_or_default()
                .contains("old conversation")
        {
            assert!(second.is_some(), "{event}");
            assert_eq!(event["key"], first);
            break;
        }
    }
    let after_switch = snapshot(&mut one, &session).await;
    assert_eq!(after_switch["key"], second.unwrap());
    assert_eq!(after_switch["messages"], json!([]));
    assert_eq!(fs::read_to_string(cwd.join("calls")).unwrap(), "call\n");
    let reopened = two
        .request(json!({
            "id": "reopen", "type": "switch_session", "session": session,
            "sessionPath": attached["data"]["sessionFile"], "expected": after_switch["key"]
        }))
        .await;
    assert_eq!(reopened["success"], true, "{reopened}");
    assert_eq!(
        snapshot(&mut two, &session).await["messages"],
        old["messages"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn replay_preserves_live_bytes_across_switch_and_late_output() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let host = host_with(dir.path(), 0, 16);
    let mut owner = Client::connect(&host).await;
    let mut live = Client::connect(&host).await;
    let session = owner.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let first = owner.keys[&session].clone();
    select_faux(&mut owner, &session, &first).await;
    let initial = snapshot(&mut owner, &session).await;
    let since = initial["snapshotSeq"].as_u64().unwrap();
    let attached = live
        .request(json!({"id": "live", "type": "host.attach", "session": session, "since": since}))
        .await;
    assert_eq!(attached["success"], true, "{attached}");
    set_name(&mut owner, &session, r#"이전 "key": null"#).await;
    let replaced = owner
        .request(json!({
            "id": "replace", "type": "prompt", "session": session,
            "message": "/replace-with-late-output", "expected": first,
        }))
        .await;
    assert_eq!(replaced["success"], true, "{replaced}");

    let mut lines = Vec::new();
    let mut second = None;
    let late_seq = loop {
        let line = live.recv_line().await;
        let event: Value = serde_json::from_str(&line).unwrap();
        lines.push(line);
        match event["type"].as_str() {
            Some("session_info_changed") => assert_eq!(event["key"], first),
            Some("host.conversation_changed") => {
                assert_eq!(event["previous"], first);
                second = Some(event["current"].clone());
            }
            Some("extension_error") => {
                assert!(second.is_some(), "{event}");
                assert_eq!(event["key"], first);
                break event["seq"].as_u64().unwrap();
            }
            _ => {}
        }
    };
    let second = second.unwrap();
    let renamed = owner
        .request(json!({
            "id": "after", "type": "set_session_name", "session": session,
            "name": "after switch", "expected": second,
        }))
        .await;
    assert_eq!(renamed["success"], true, "{renamed}");
    let last_seq = loop {
        let line = live.recv_line().await;
        let event: Value = serde_json::from_str(&line).unwrap();
        lines.push(line);
        if event["type"] == "session_info_changed" {
            assert_eq!(event["key"], second);
            break event["seq"].as_u64().unwrap();
        }
    };

    for resume_from in [since, late_seq - 1] {
        let mut replay = Client::connect(&host).await;
        let attached = replay
            .request(json!({
                "id": "replay", "type": "host.attach", "session": session, "since": resume_from,
            }))
            .await;
        assert_eq!(attached["success"], true, "{attached}");
        assert_eq!(attached["data"]["gap"], false, "{attached}");
        assert_eq!(attached["data"]["lastSeq"], last_seq);
        assert_eq!(lines.len() as u64, last_seq - since);
        for expected in &lines[(resume_from - since) as usize..] {
            assert_eq!(replay.recv_line().await.as_bytes(), expected.as_bytes());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_excludes_an_appended_message_until_its_replacement_is_emitted() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let args = faux_model(&cwd);
    fs::write(
        dir.path().join("agent/extensions/message-end.ts"),
        r#"
export default function (pixy) {
  pixy.on("message_end", async (event, ctx) => {
    if (event.message.role !== "assistant") return;
    ctx.ui.notify("message appended");
    for (;;) {
      try {
        await pixy.fs.readFile("finish-message", { encoding: "utf-8" });
        break;
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    }
    return { message: { ...event.message, content: [{ type: "text", text: "replaced" }] } };
  });
}
"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": args})).await;
    let key = one.keys[&session].clone();
    select_faux(&mut one, &session, &key).await;
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");

    let prompted = one
        .request_scoped(json!({"id": "prompt", "type": "prompt", "session": session, "message": "before replacement"}))
        .await;
    assert_eq!(prompted["success"], true, "{prompted}");
    let paused = receive_until(&mut one, |wire| wire["message"] == "message appended").await;
    let during = snapshot(&mut two, &session).await;
    assert_eq!(during["snapshotSeq"], paused["seq"]);
    let prefix = during["messages"].as_array().unwrap();
    assert_eq!(
        prefix
            .iter()
            .map(|message| &message["role"])
            .collect::<Vec<_>>(),
        ["system", "user"]
    );

    fs::write(cwd.join("finish-message"), "").unwrap();
    let mut events = Vec::new();
    collect_through(
        &mut one,
        &mut events,
        during["snapshotSeq"].as_u64().unwrap(),
        |event| event["type"] == "agent_settled",
    )
    .await;
    let completed: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "message_end")
        .collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0]["key"], key);
    assert!(completed[0]["seq"].as_u64().unwrap() > during["snapshotSeq"].as_u64().unwrap());
    assert_eq!(completed[0]["message"]["content"][0]["text"], "replaced");
    let after = snapshot(&mut two, &session).await;
    let mut expected = prefix.clone();
    expected.push(completed[0]["message"].clone());
    assert_eq!(after["messages"], json!(expected));
}

#[cfg(unix)]
#[tokio::test]
async fn a_held_snapshot_response_keeps_the_sequence_from_its_capture() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let args = faux_model(&cwd);
    let captured = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_snapshot_response = Some(Arc::new({
        let captured = captured.clone();
        let release = release.clone();
        move || {
            let captured = captured.clone();
            let release = release.clone();
            Box::pin(async move {
                captured.notify_one();
                release.notified().await;
            })
        }
    }));
    let host = Host::new(config);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": args})).await;
    let key = one.keys[&session].clone();
    select_faux(&mut one, &session, &key).await;
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");
    two.send(json!({"id": "held", "type": "get_messages", "session": session}))
        .await;
    tokio::time::timeout(WAIT, captured.notified())
        .await
        .unwrap();

    one.send_scoped(
        json!({"id": "p", "type": "prompt", "session": session, "message": "after capture"}),
    )
    .await;
    let completed = receive_until(&mut two, |wire| {
        wire["type"] == "message_end" && wire["message"]["role"] == "user"
    })
    .await;
    assert_eq!(completed["key"], key);
    release.notify_one();
    let response = receive_until(&mut two, |wire| {
        wire["type"] == "response" && wire["id"] == "held"
    })
    .await;
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["messages"], json!([]));
    assert_eq!(response["data"]["snapshotSeq"], attach["data"]["lastSeq"]);
    assert!(completed["seq"].as_u64().unwrap() > response["data"]["snapshotSeq"].as_u64().unwrap());
}

#[cfg(unix)]
fn configure_compaction(root: &Path, extension: &str) {
    fs::write(
        root.join("agent/settings.json"),
        r#"{"toolMode":"direct","compaction":{"enabled":false,"keepRecentTokens":1}}"#,
    )
    .unwrap();
    fs::write(root.join("agent/extensions/compaction.ts"), extension).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn same_length_compaction_preserves_the_previous_cut_and_late_output_keeps_its_key() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let mut args = faux_model(&cwd).as_array().unwrap().clone();
    let stored = dir.path().join("compaction.jsonl");
    let timestamp = "2026-01-01T00:00:00.000Z";
    let system = json!({"role": "system", "content": [{"type": "text", "text": "old system"}], "timestamp": 1});
    let user = json!({"role": "user", "content": "old question", "timestamp": 2});
    let assistant = json!({
        "role": "assistant", "content": [{"type": "text", "text": "omitted answer"}],
        "api": "faux-api", "provider": "faux", "model": "faux-1", "stopReason": "stop", "timestamp": 3,
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
    });
    let records = [
        json!({"type": "session", "version": 3, "id": "compaction-test", "timestamp": timestamp, "cwd": cwd}),
        json!({"type": "message", "id": "sys", "parentId": null, "timestamp": timestamp, "message": system}),
        json!({"type": "message", "id": "user", "parentId": "sys", "timestamp": timestamp, "message": user}),
        json!({"type": "message", "id": "answer", "parentId": "user", "timestamp": timestamp, "message": assistant}),
        json!({"type": "context_edit", "id": "omit", "parentId": "answer", "timestamp": timestamp,
            "targetId": "answer", "replacement": null}),
    ];
    let jsonl = records
        .iter()
        .map(|record| format!("{record}\n"))
        .collect::<String>();
    fs::write(&stored, jsonl).unwrap();
    args.extend([json!("--session"), json!(stored)]);
    configure_compaction(
        dir.path(),
        r#"
export default function (pixy) {
  pixy.on("session_before_compact", (event) => ({
    compaction: {
      summary: "compacted",
      tokensBefore: event.preparation.tokensBefore,
    },
  }));
  pixy.registerCommand("navigate-with-late-output", {
    async handler(_args, ctx) {
      await ctx.navigateTree("answer", { summarize: false });
      throw new Error("old tree projection");
    },
  });
  pixy.on("session_compact", async (_event, ctx) => {
    ctx.ui.notify("history replaced internally");
    for (;;) {
      try {
        await pixy.fs.readFile("finish-compaction", { encoding: "utf-8" });
        return;
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    }
  });
}
"#,
    );
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": args})).await;
    let key = one.keys[&session].clone();
    select_faux(&mut one, &session, &key).await;
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");
    let before = snapshot(&mut two, &session).await;
    assert_eq!(before["messages"], json!([system, user]));

    one.send_scoped(json!({"id": "compact", "type": "compact", "session": session}))
        .await;
    let paused = receive_until(&mut one, |wire| {
        wire["message"] == "history replaced internally" || wire["id"] == "compact"
    })
    .await;
    assert_eq!(paused["message"], "history replaced internally", "{paused}");
    let during = snapshot(&mut two, &session).await;
    assert_eq!(during["snapshotSeq"], paused["seq"]);
    assert_eq!(during["state"]["isCompacting"], true);
    assert_eq!(during["messages"], before["messages"]);

    fs::write(cwd.join("finish-compaction"), "").unwrap();
    let compacted = receive_until(&mut one, |wire| wire["type"] == "compaction_end").await;
    let after = snapshot(&mut two, &session).await;
    assert_eq!(after["snapshotSeq"], compacted["seq"]);
    assert_eq!(after["key"], key);
    assert_eq!(after["messages"], compacted["messages"]);
    assert_eq!(after["messages"].as_array().unwrap().len(), 2);
    assert_eq!(after["messages"][0]["role"], "system");
    assert_eq!(after["messages"][0]["content"], "old system");
    assert_ne!(after["messages"][0], system);
    assert_eq!(after["messages"][1]["summary"], "compacted");

    one.send_scoped(json!({
        "id": "switch", "type": "prompt", "session": session, "message": "/navigate-with-late-output",
    })).await;
    let changed = receive_until(&mut one, |wire| wire["type"] == "host.conversation_changed").await;
    let late = receive_until(&mut one, |wire| wire["type"] == "extension_error").await;
    assert_eq!(late["key"], key);
    assert!(
        late["error"]
            .as_str()
            .unwrap()
            .contains("old tree projection")
    );
    assert!(late["seq"].as_u64().unwrap() > changed["seq"].as_u64().unwrap());
    let current = snapshot(&mut two, &session).await;
    assert_eq!(current["key"], changed["current"]);
    assert_eq!(current["messages"], json!([system, user, assistant]));
}

async fn collect_through(
    client: &mut Client,
    events: &mut Vec<Value>,
    initial_seq: u64,
    mut predicate: impl FnMut(&Value) -> bool,
) {
    loop {
        let event = client.recv().await;
        let done = predicate(&event);
        if let Some(seq) = event["seq"].as_u64() {
            assert_eq!(
                seq,
                events
                    .last()
                    .map_or(initial_seq + 1, |previous| previous["seq"]
                        .as_u64()
                        .unwrap()
                        + 1)
            );
            events.push(event);
        }
        if done {
            return;
        }
    }
}

fn assert_snapshot_replay(initial: &Value, events: &[Value], checkpoint: &Value) {
    let mut replay = initial.clone();
    let seq = checkpoint["snapshotSeq"].as_u64().unwrap();
    for event in events
        .iter()
        .take_while(|event| event["seq"].as_u64().unwrap() <= seq)
    {
        match event["type"].as_str().unwrap() {
            "agent_start" => {
                replay["state"]["isStreaming"] = json!(true);
                replay["activeTurn"] = json!({"assistant": null, "tools": []});
            }
            "agent_settled" => {
                replay["state"]["isStreaming"] = json!(false);
                replay["activeTurn"] = Value::Null;
            }
            "message_start" if event["message"]["role"] == "assistant" => {
                replay["activeTurn"]["assistant"] = event["message"].clone();
            }
            "message_update" => {
                let delta = &event["assistantMessageEvent"];
                let assistant = &mut replay["activeTurn"]["assistant"];
                assistant["usage"] = event["usage"].clone();
                let content = assistant["content"].as_array_mut().unwrap();
                let index = delta["contentIndex"].as_u64().unwrap() as usize;
                match delta["type"].as_str().unwrap() {
                    "text_start" => content[index] = json!({"type":"text","text":""}),
                    "text_delta" => {
                        content[index]["text"] = json!(format!(
                            "{}{}",
                            content[index]["text"].as_str().unwrap(),
                            delta["delta"].as_str().unwrap()
                        ));
                    }
                    "text_end" => content[index]["text"] = delta["content"].clone(),
                    "toolcall_start" => content.push(json!({
                        "type": "toolCall", "id": delta["id"], "name": delta["toolName"],
                        "arguments": {}, "partialJson": "",
                    })),
                    "toolcall_end" => {
                        content[index] = delta["toolCall"].clone();
                        content[index]["type"] = json!("toolCall");
                    }
                    other => panic!("unexpected faux-model delta {other}"),
                }
            }
            "message_end" => {
                replay["messages"]
                    .as_array_mut()
                    .unwrap()
                    .push(event["message"].clone());
                if event["message"]["role"] == "assistant" {
                    replay["activeTurn"]["assistant"] = Value::Null;
                }
            }
            "tool_execution_start" | "tool_execution_update" => {
                let mut tool = json!({
                    "toolCallId": event["toolCallId"], "toolName": event["toolName"], "args": event["args"],
                });
                if let Some(result) = event.get("partialResult") {
                    tool["partialResult"] = result.clone();
                }
                let tools = replay["activeTurn"]["tools"].as_array_mut().unwrap();
                tools.retain(|entry| entry["toolCallId"] != tool["toolCallId"]);
                tools.push(tool);
            }
            "tool_execution_end" => replay["activeTurn"]["tools"]
                .as_array_mut()
                .unwrap()
                .retain(|tool| tool["toolCallId"] != event["toolCallId"]),
            "queue_update" => {
                replay["queue"] =
                    json!({"steering": event["steering"], "followUp": event["followUp"]});
            }
            "extension_ui_request" if event["method"] == "input" => {
                replay["pendingUiRequests"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({
                        "key": event["key"], "requestId": event["id"], "method": "input",
                        "requestedAt": event["requestedAt"], "payload": {"title": event["title"]},
                    }));
            }
            "extension_ui_resolved" => replay["pendingUiRequests"]
                .as_array_mut()
                .unwrap()
                .retain(|request| request["requestId"] != event["requestId"]),
            "compaction_start" => replay["state"]["isCompacting"] = json!(true),
            "compaction_end" => replay["state"]["isCompacting"] = json!(false),
            "session_state_changed" => {
                if let Some(state) = event["state"].as_object() {
                    replay["state"]
                        .as_object_mut()
                        .unwrap()
                        .extend(state.clone());
                }
            }
            _ => {}
        }
        if matches!(
            event["type"].as_str(),
            Some("compaction_end" | "agent_settled" | "session_state_changed")
        ) && let Some(messages) = event.get("messages")
        {
            replay["messages"] = messages.clone();
        }
    }
    replay["state"]["messageCount"] = json!(replay["messages"].as_array().unwrap().len());
    replay["state"]["pendingMessageCount"] = json!(
        replay["queue"]["steering"].as_array().unwrap().len()
            + replay["queue"]["followUp"].as_array().unwrap().len()
    );
    for field in [
        "messages",
        "state",
        "activeTurn",
        "queue",
        "pendingUiRequests",
    ] {
        assert_eq!(
            checkpoint[field], replay[field],
            "snapshot {seq}, field {field}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn streamed_assistant_tool_call_snapshot_matches_event_replay() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let args = faux_model(&cwd);
    let host = host_with(dir.path(), 0, 256);
    let mut owner = Client::connect(&host).await;
    let mut observer = Client::connect(&host).await;
    let session = owner.create(&cwd, json!({"args": args})).await;
    let key = owner.keys[&session].clone();
    select_faux(&mut owner, &session, &key).await;
    let initial = snapshot(&mut owner, &session).await;
    let attached = observer
        .request(json!({
            "id": "attach", "type": "host.attach", "session": session, "since": initial["snapshotSeq"],
        }))
        .await;
    assert_eq!(attached["success"], true, "{attached}");
    let initial_seq = initial["snapshotSeq"].as_u64().unwrap();
    owner
        .send(json!({
            "id": "prompt", "type": "prompt", "session": session,
            "message": "gated replay", "expected": key,
        }))
        .await;
    let mut events = Vec::new();
    collect_through(&mut owner, &mut events, initial_seq, |event| {
        event["assistantMessageEvent"]["delta"] == "first"
    })
    .await;
    let partial = snapshot(&mut observer, &session).await;
    assert_eq!(partial["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_snapshot_replay(&initial, &events, &partial);

    fs::write(cwd.join("finish-text"), "").unwrap();
    collect_through(&mut owner, &mut events, initial_seq, |event| {
        event["assistantMessageEvent"]["type"] == "toolcall_end"
    })
    .await;
    let with_call = snapshot(&mut observer, &session).await;
    assert_eq!(with_call["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(
        with_call["activeTurn"]["assistant"]["content"],
        json!([
            {"type": "text", "text": "first second"},
            {"type": "toolCall", "id": "tool-1", "name": "gated_tool", "arguments": {}},
        ])
    );
    assert_snapshot_replay(&initial, &events, &with_call);

    fs::write(cwd.join("finish-assistant"), "").unwrap();
    let (mut asked, mut updated) = (false, false);
    collect_through(&mut owner, &mut events, initial_seq, |event| {
        asked |= event["type"] == "extension_ui_request" && event["method"] == "input";
        updated |= event["type"] == "tool_execution_update";
        asked && updated
    })
    .await;
    let question = events
        .iter()
        .find(|event| event["type"] == "extension_ui_request")
        .unwrap()["id"]
        .clone();
    let running = snapshot(&mut observer, &session).await;
    assert_eq!(running["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_snapshot_replay(&initial, &events, &running);
    let answer = observer
        .request(json!({
            "id": "answer", "type": "extension_ui_response", "session": session, "expected": key,
            "requestId": question, "answer": {"value": "done"},
        }))
        .await;
    assert_eq!(answer["success"], true, "{answer}");
    collect_through(&mut owner, &mut events, initial_seq, |event| {
        event["type"] == "agent_settled"
    })
    .await;
    let settled = snapshot(&mut observer, &session).await;
    assert_eq!(settled["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_snapshot_replay(&initial, &events, &settled);
}

#[cfg(unix)]
#[tokio::test]
async fn small_ring_snapshot_replays_partial_text_and_a_running_tool() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let args = faux_model(&cwd);
    configure_compaction(
        dir.path(),
        r#"
export default function (pixy) {
  pixy.on("session_before_compact", (event) => ({
    compaction: {
      summary: "replay summary",
      firstKeptEntryId: event.preparation.firstKeptEntryId,
      tokensBefore: event.preparation.tokensBefore,
    },
  }));
  pixy.on("message_end", async (event, ctx) => {
    if (event.message.role !== "toolResult") return;
    ctx.ui.notify("tool result pending");
    for (;;) {
      try {
        await pixy.fs.readFile("finish-tool-result", { encoding: "utf-8" });
        return;
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
    }
  });
}
"#,
    );
    let host = host_with(dir.path(), 0, 3);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": args})).await;
    let key = &one.keys[&session].clone();
    select_faux(&mut one, &session, key).await;
    let initial = snapshot(&mut one, &session).await;
    one.send(json!({"id": "prompt", "type": "prompt", "session": session, "message": "gated", "expected": key})).await;
    let mut events = Vec::new();
    let initial_seq = initial["snapshotSeq"].as_u64().unwrap();
    collect_through(&mut one, &mut events, initial_seq, |event| {
        event["assistantMessageEvent"]["delta"] == "first"
    })
    .await;
    let listed = listed_session(&mut two, &session).await;
    assert_activity(&listed, &events.last().unwrap()["seq"], true, 0);
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");
    assert_eq!(attach["data"]["gap"], true);
    assert_eq!(attach["data"]["key"], *key);
    let partial = snapshot(&mut two, &session).await;
    assert_eq!(partial["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_activity(&attach["data"], &partial["snapshotSeq"], true, 0);
    assert_eq!(
        partial["activeTurn"]["assistant"]["content"][0]["text"],
        "first"
    );
    assert_eq!(partial["activeTurn"]["tools"], json!([]));
    assert_eq!(partial["state"]["isStreaming"], true);
    let completed: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "message_end")
        .map(|event| &event["message"])
        .collect();
    assert_eq!(partial["messages"], json!(completed));
    assert_eq!(
        partial["messages"].as_array().unwrap().last().unwrap()["role"],
        "user"
    );

    let queued = two.request(json!({
        "id": "queue", "type": "follow_up", "session": session, "expected": key, "message": "queued"
    })).await;
    assert_eq!(queued["success"], true, "{queued}");
    collect_through(&mut one, &mut events, initial_seq, |event| {
        event["type"] == "queue_update"
    })
    .await;
    let queued_snapshot = snapshot(&mut two, &session).await;
    assert_eq!(
        queued_snapshot["snapshotSeq"],
        events.last().unwrap()["seq"]
    );
    assert_eq!(
        queued_snapshot["queue"],
        json!({"steering": [], "followUp": ["queued"]})
    );
    let cleared = two
        .request(json!({"id": "clear", "type": "clear_queue", "session": session, "expected": key}))
        .await;
    assert_eq!(cleared["success"], true, "{cleared}");

    fs::write(cwd.join("finish-text"), "").unwrap();
    let mut asked = false;
    let mut updated = false;
    collect_through(&mut one, &mut events, initial_seq, |event| {
        asked |= event["type"] == "extension_ui_request";
        updated |= event["type"] == "tool_execution_update";
        asked && updated
    })
    .await;
    let question = events
        .iter()
        .find(|event| event["type"] == "extension_ui_request")
        .unwrap()
        .clone();
    let tool = snapshot(&mut two, &session).await;
    assert_eq!(tool["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(tool["activeTurn"]["assistant"], Value::Null);
    assert_eq!(
        tool["activeTurn"]["tools"],
        json!([{"toolCallId": "tool-1", "toolName": "gated_tool", "args": {},
            "partialResult": {"content": [{"type": "text", "text": "running"}]}}])
    );
    let completed_assistant = tool["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(completed_assistant["role"], "assistant");
    let partial_seq = partial["snapshotSeq"].as_u64().unwrap();
    let replayed_text: String = std::iter::once(
        partial["activeTurn"]["assistant"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .chain(
        events
            .iter()
            .filter(|event| event["seq"].as_u64().unwrap() > partial_seq)
            .filter(|event| event["assistantMessageEvent"]["type"] == "text_delta")
            .filter_map(|event| event["assistantMessageEvent"]["delta"].as_str()),
    )
    .collect();
    assert_eq!(completed_assistant["content"][0]["text"], replayed_text);
    assert_eq!(replayed_text, "first second");

    assert!(question["requestedAt"].as_u64().is_some());
    let pending = json!([{
        "key": key, "requestId": question["id"], "method": "input", "requestedAt": question["requestedAt"],
        "payload": {"title": "Finish tool"},
    }]);
    assert_eq!(tool["pendingUiRequests"], pending);
    for mode in ["all", "one-at-a-time", "all", "one-at-a-time"] {
        let response = two
            .request(json!({
                "id": "mode", "type": "set_steering_mode", "session": session,
                "expected": key, "mode": mode,
            }))
            .await;
        assert_eq!(response["success"], true, "{response}");
        collect_through(&mut one, &mut events, initial_seq, |event| {
            event["type"] == "session_state_changed"
        })
        .await;
    }
    drop(two);
    let mut two = Client::socket(&host).await;
    let listed = listed_session(&mut two, &session).await;
    assert_activity(&listed, &events.last().unwrap()["seq"], true, 1);
    let attach = two
        .request(json!({"id": "reattach", "type": "host.attach", "session": session, "since": question["seq"]}))
        .await;
    assert_eq!(attach["data"]["gap"], true, "{attach}");
    let waiting = snapshot(&mut two, &session).await;
    assert_activity(&attach["data"], &waiting["snapshotSeq"], true, 1);
    assert_eq!(waiting["pendingUiRequests"], pending);

    let stale = two
        .request(json!({
            "id": "stale", "type": "extension_ui_response", "session": session,
            "expected": {"conversationId": key["conversationId"], "generation": 0},
            "requestId": question["id"], "answer": {"value": "stale"},
        }))
        .await;
    assert_eq!(stale["code"], "stale_conversation", "{stale}");
    assert_eq!(stale["data"]["current"], *key);
    let invalid = two
        .request(json!({
            "id": "invalid", "type": "extension_ui_response", "session": session,
            "expected": key, "requestId": question["id"], "answer": {"value": false},
        }))
        .await;
    assert_eq!(invalid["success"], false, "{invalid}");

    let bash_pending = two
        .request(json!({
            "id": "defer-bash", "type": "bash", "session": session, "expected": key,
            "command": "printf deferred-bash",
        }))
        .await;
    assert_eq!(bash_pending["success"], true, "{bash_pending}");

    let answer = |value| {
        json!({
            "id": value, "type": "extension_ui_response", "session": session,
            "expected": key, "requestId": question["id"], "answer": {"value": value},
        })
    };
    let ((), ()) = tokio::join!(one.send(answer("one")), two.send(answer("two")));
    let mut first = None;
    collect_through(&mut one, &mut events, initial_seq, |event| {
        if event["id"] == "one" && event["type"] == "response" {
            first = Some(event.clone());
        }
        first.is_some()
    })
    .await;
    let broadcast = receive_until(&mut two, |wire| wire["type"] == "extension_ui_resolved").await;
    let second = receive_until(&mut two, |wire| wire["id"] == "two").await;
    let first = first.unwrap();
    let (winner, loser) = if first["success"] == true {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(winner["success"], true, "{winner}");
    assert_eq!(loser["success"], false, "{loser}");
    assert_eq!(loser["code"], "already_resolved", "{loser}");
    assert_eq!(loser["data"], json!({"requestId": pending[0]["requestId"]}));
    assert!(loser["error"].is_string(), "{loser}");
    if !events
        .iter()
        .any(|event| event["message"] == "tool result pending")
    {
        collect_through(&mut one, &mut events, initial_seq, |event| {
            event["message"] == "tool result pending"
        })
        .await;
    }
    let resolved = snapshot(&mut two, &session).await;
    assert_eq!(resolved["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(resolved["pendingUiRequests"], json!([]));
    assert_eq!(resolved["state"]["isStreaming"], true);
    fs::write(cwd.join("finish-tool-result"), "").unwrap();
    if !events.iter().any(|event| event["type"] == "agent_settled") {
        collect_through(&mut one, &mut events, initial_seq, |event| {
            event["type"] == "agent_settled"
        })
        .await;
    }
    let resolutions: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "extension_ui_resolved")
        .collect();
    assert_eq!(resolutions.len(), 1);
    assert_eq!(*resolutions[0], broadcast);
    assert_eq!(resolutions[0]["key"], *key);
    assert_eq!(resolutions[0]["requestId"], pending[0]["requestId"]);
    assert_eq!(resolutions[0]["reason"], "answered");
    let tool_results: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "message_end" && event["message"]["role"] == "toolResult")
        .collect();
    assert_eq!(tool_results.len(), 1);
    assert_eq!(
        tool_results[0]["message"]["content"][0]["text"],
        format!("tool finished: {}", winner["id"].as_str().unwrap())
    );
    let settled = snapshot(&mut two, &session).await;
    assert_eq!(settled["snapshotSeq"], events.last().unwrap()["seq"]);
    let listed = listed_session(&mut two, &session).await;
    assert_activity(&listed, &settled["snapshotSeq"], false, 0);
    let attach = two
        .request(json!({"id": "settled-attach", "type": "host.attach", "session": session, "since": listed["lastSeq"]}))
        .await;
    assert_activity(&attach["data"], &settled["snapshotSeq"], false, 0);
    assert_eq!(settled["activeTurn"], Value::Null);
    assert_eq!(settled["state"]["isStreaming"], false);
    assert_eq!(settled["messages"], events.last().unwrap()["messages"]);
    assert_eq!(
        settled["messages"].as_array().unwrap().last().unwrap()["role"],
        "bashExecution"
    );
    assert_eq!(settled["queue"], json!({"steering": [], "followUp": []}));
    assert_eq!(settled["pendingUiRequests"], json!([]));
    let compact = two
        .request(json!({
            "id": "compact", "type": "compact", "session": session, "expected": key,
        }))
        .await;
    assert_eq!(compact["success"], true, "{compact}");
    collect_through(&mut one, &mut events, initial_seq, |event| {
        event["type"] == "compaction_end"
    })
    .await;
    let compacted = snapshot(&mut two, &session).await;
    assert_eq!(compacted["snapshotSeq"], events.last().unwrap()["seq"]);
    assert!(
        compacted["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "compactionSummary" && message["summary"] == "replay summary"
            })
    );

    let bash = two
        .request(json!({
            "id": "bash", "type": "bash", "session": session, "expected": key,
            "command": "printf idle-bash",
        }))
        .await;
    assert_eq!(bash["success"], true, "{bash}");
    collect_through(&mut one, &mut events, initial_seq, |event| {
        event["type"] == "session_state_changed" && event["messages"].is_array()
    })
    .await;
    let after_bash = snapshot(&mut two, &session).await;
    assert_eq!(after_bash["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(
        after_bash["messages"].as_array().unwrap().last().unwrap()["output"],
        "idle-bash"
    );

    for checkpoint in [
        &partial,
        &queued_snapshot,
        &tool,
        &waiting,
        &resolved,
        &settled,
        &compacted,
        &after_bash,
    ] {
        assert_snapshot_replay(&initial, &events, checkpoint);
    }
    assert!(events.iter().all(|event| event["key"] == *key));
}

async fn receive_until(client: &mut Client, mut predicate: impl FnMut(&Value) -> bool) -> Value {
    loop {
        let wire = client.recv().await;
        if predicate(&wire) {
            return wire;
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_question_in_session_start_can_be_answered_from_another_connection() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let args = faux_model(&cwd);
    fs::write(
        dir.path().join("agent/extensions/start.ts"),
        r#"export default function(pixy) {
  pixy.on("session_start", async (_event, ctx) => {
    const answer = await ctx.ui.input("Startup question");
    ctx.ui.notify(answer);
  });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": args})).await;
    let opened = receive_until(&mut one, |wire| wire["method"] == "input").await;
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");
    let pending = snapshot(&mut two, &session).await;
    assert_activity(&attach["data"], &opened["seq"], false, 1);
    assert_eq!(pending["snapshotSeq"], opened["seq"]);
    let question = &pending["pendingUiRequests"][0];
    assert_eq!(question["payload"]["title"], "Startup question");
    assert_eq!(question["requestId"], opened["id"]);
    let response = two.request(json!({
        "id": "answer", "type": "extension_ui_response", "session": session,
        "expected": pending["key"], "requestId": question["requestId"], "answer": {"value": "ready"},
    })).await;
    assert_eq!(response["success"], true, "{response}");
    let notice = receive_until(&mut one, |wire| wire["method"] == "notify").await;
    assert_eq!(notice["message"], "ready");
    let listed = listed_session(&mut two, &session).await;
    assert_activity(&listed, &notice["seq"], false, 0);
}

#[cfg(unix)]
#[tokio::test]
async fn extension_questions_resolve_on_timeout_cancel_generation_change_and_close() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::socket(&host).await;
    let mut two = Client::socket(&host).await;
    let session = one.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let mut key = one.keys[&session].clone();
    select_faux(&mut one, &session, &key).await;
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");

    for (prompt, reason) in [
        ("/ask-ui 100", "expired"),
        ("/ask-ui 60000", "cancelled"),
        ("/ask-ui", "superseded"),
        ("/ask-ui", "closed"),
    ] {
        one.send(json!({
            "id": "ask", "type": "prompt", "session": session, "message": prompt, "expected": key,
        }))
        .await;
        let notice = receive_until(&mut one, |wire| wire["method"] == "notify").await;
        assert_eq!(notice["message"], "Starting question");
        let question = receive_until(&mut one, |wire| wire["method"] == "input").await;
        assert_eq!(question["key"], key);
        assert!(question["requestedAt"].as_u64().is_some());
        if reason != "expired" {
            let mut snapshot = snapshot(&mut two, &session).await;
            assert_eq!(
                snapshot["pendingUiRequests"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("requestedAt")
                    .unwrap(),
                question["requestedAt"]
            );
            let mut expected = json!({
                "key": key, "requestId": question["id"], "method": "input",
                "payload": {"title": "Standalone question"},
            });
            if reason == "cancelled" {
                assert!(
                    snapshot["pendingUiRequests"][0]
                        .as_object_mut()
                        .unwrap()
                        .remove("expiresAt")
                        .unwrap()
                        .as_u64()
                        .is_some()
                );
                expected["payload"]["timeout"] = question["timeout"].clone();
            }
            assert_eq!(snapshot["pendingUiRequests"], json!([expected]));
            let action = if reason == "cancelled" {
                json!({"type": "extension_ui_response", "requestId": question["id"], "answer": {"cancelled": true}})
            } else {
                json!({"type": if reason == "closed" { "host.close" } else { "new_session" }})
            };
            let mut command = json!({"id": "end", "session": session, "expected": key});
            command
                .as_object_mut()
                .unwrap()
                .extend(action.as_object().unwrap().clone());
            two.send(command).await;
        }
        let resolution =
            receive_until(&mut one, |wire| wire["type"] == "extension_ui_resolved").await;
        let broadcast =
            receive_until(&mut two, |wire| wire["type"] == "extension_ui_resolved").await;
        assert_eq!(resolution, broadcast);
        assert_eq!(resolution["key"], key);
        assert_eq!(resolution["requestId"], question["id"]);
        assert_eq!(resolution["reason"], reason);
        assert!(resolution["seq"].as_u64().unwrap() > question["seq"].as_u64().unwrap());
        if reason == "closed" {
            receive_until(&mut one, |wire| wire["type"] == "host.session_closed").await;
        } else {
            if reason != "expired" {
                let response = receive_until(&mut two, |wire| wire["id"] == "end").await;
                assert_eq!(response["success"], true, "{response}");
                if reason == "superseded" {
                    key = response["data"]["current"].clone();
                }
            }
            assert_eq!(
                snapshot(&mut two, &session).await["pendingUiRequests"],
                json!([])
            );
        }
    }
}

#[tokio::test]
async fn refuses_excess_pending_snapshots_on_one_connection() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    config.before_snapshot_response = Some(Arc::new({
        let release = release.clone();
        move || {
            let release = release.clone();
            Box::pin(async move { release.acquire().await.unwrap().forget() })
        }
    }));
    let host = Host::new(config);
    let mut slow = Client::connect(&host).await;
    let session = slow.create(&cwd, json!({})).await;
    for id in 0..64 {
        slow.send(json!({"id": id, "type": "get_messages", "session": session}))
            .await;
    }
    slow.send(json!({"id": "barrier", "type": "host.list"}))
        .await;

    let refused = slow.recv().await;
    assert_eq!(refused["code"], "too_many_pending", "{refused}");
    assert_eq!(refused["success"], false, "{refused}");
    assert_eq!(refused["command"], "get_messages");
    assert_eq!(refused["session"], session);

    let mut other = Client::connect(&host).await;
    let listed = other
        .request(json!({"id": "other", "type": "host.list"}))
        .await;
    assert_eq!(listed["success"], true, "{listed}");

    release.add_permits(64);
    let mut snapshots = 1;
    let mut barrier = false;
    while snapshots < 64 || !barrier {
        let response = slow.recv().await;
        if response["id"] == "barrier" {
            barrier = true;
        } else {
            assert_eq!(response["command"], "get_messages", "{response}");
            snapshots += 1;
        }
    }
    let recovered = slow
        .request(json!({"id": "recovered", "type": "host.list"}))
        .await;
    assert_eq!(recovered["success"], true, "{recovered}");
}

#[tokio::test]
async fn an_open_startup_question_can_be_answered_with_all_general_slots_pending() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("start.ts"),
        r#"export default function(pixy) {
  pixy.on("session_start", async (_event, ctx) => {
    const answer = await ctx.ui.input("Startup question");
    ctx.ui.notify(answer);
  });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    let question = receive_until(&mut client, |wire| wire["method"] == "input").await;

    for id in 0..32 {
        client
            .send(json!({"id": id, "type": "get_state", "session": session}))
            .await;
    }
    let unknown = client
        .request_scoped(json!({
            "id": "unknown", "type": "extension_ui_response", "session": session,
            "requestId": "unknown-question", "answer": {"value": "ignored"},
        }))
        .await;
    assert_eq!(unknown["code"], "too_many_pending", "{unknown}");
    client
        .send_scoped(json!({
            "id": "answer", "type": "extension_ui_response", "session": session,
            "requestId": question["id"], "answer": {"value": "ready"},
        }))
        .await;

    let mut states = std::collections::HashSet::new();
    let (mut answered, mut notified) = (false, false);
    while states.len() < 32 || !answered || !notified {
        let wire = client.recv().await;
        if wire["id"] == "answer" {
            assert_eq!(wire["success"], true, "{wire}");
            answered = true;
        } else if wire["command"] == "get_state" {
            assert_eq!(wire["success"], true, "{wire}");
            assert!(states.insert(wire["id"].as_u64().unwrap()), "{wire}");
        } else if wire["method"] == "notify" {
            assert_eq!(wire["message"], "ready");
            notified = true;
        }
    }
}

#[tokio::test]
async fn new_session_publishes_setup_history_and_title_with_the_new_key() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("seed.ts"),
        r#"export default function(pixy) {
  pixy.registerCommand("seed", { async handler(_args, ctx) {
    await ctx.newSession({ setup: async (manager) => {
      manager.appendMessage({ role: "user", content: [{ type: "text", text: "seed message" }], timestamp: 1 });
      manager.appendSessionInfo("Seed title");
    } });
  } });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    client
        .send_scoped(json!({
            "id": "seed", "type": "prompt", "session": session, "message": "/seed",
        }))
        .await;
    let change = loop {
        let wire = client.recv().await;
        if wire["type"] == "host.conversation_changed" {
            break wire;
        }
        assert_ne!(wire["id"], "seed", "{wire}");
    };

    let data = snapshot(&mut client, &session).await;
    assert_eq!(data["key"], change["current"]);
    assert_eq!(
        data["messages"][0]["content"][0]["text"], "seed message",
        "{data}"
    );
    let listed = client
        .request(json!({"id": "list", "type": "host.list"}))
        .await;
    let listed = &listed["data"]["sessions"][0];
    assert_eq!(listed["key"], change["current"]);
    assert_eq!(listed["title"], "Seed title", "{listed}");
}

#[tokio::test]
async fn replacing_a_reasoning_model_definition_clamps_published_thinking() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("reasoning.ts"),
        r#"export default function(pixy) {
  const register = reasoning => pixy.registerProvider("mock", {
    baseUrl: "https://example.test", apiKey: "test-key", api: "openai-completions",
    models: [{
      id: "mock-1", name: "Mock", reasoning, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 128000, maxTokens: 4096,
    }],
  });
  register(true);
  pixy.registerCommand("disable-reasoning", { handler() { register(false); } });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    let level = client
        .request_scoped(json!({
            "id": "level", "type": "set_thinking_level", "session": session, "level": "high",
        }))
        .await;
    assert_eq!(level["success"], true, "{level}");
    let before = snapshot(&mut client, &session).await;
    assert_eq!(before["state"]["thinkingLevel"], "high");

    client
        .send_scoped(json!({
            "id": "refresh", "type": "prompt", "session": session, "message": "/disable-reasoning",
        }))
        .await;
    let update = receive_until(&mut client, |wire| {
        wire["type"] == "session_state_changed" && wire["state"]["model"]["reasoning"] == false
    })
    .await;
    assert_eq!(
        update["state"]["model"]["id"],
        before["state"]["model"]["id"]
    );
    assert_eq!(update["state"]["thinkingLevel"], "off");
    let after = snapshot(&mut client, &session).await;
    assert_eq!(after["state"]["model"]["reasoning"], false);
    assert_eq!(after["state"]["thinkingLevel"], "off");
}

#[tokio::test]
async fn html_export_requires_the_current_branch_key_before_writing() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({"args": faux_model(&cwd)})).await;
    let key = client.keys[&session].clone();
    select_faux(&mut client, &session, &key).await;
    for text in ["First branch entry", "Second branch entry"] {
        client
            .send_scoped(json!({
                "id": "prompt", "type": "prompt", "session": session, "message": text,
            }))
            .await;
        receive_until(&mut client, |wire| wire["type"] == "agent_settled").await;
    }
    let entries = client
        .request(json!({
            "id": "entries", "type": "get_entries", "session": session,
        }))
        .await;
    let branch = entries["data"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["message"]["role"] == "assistant")
        .unwrap();
    let switched = client
        .request_scoped(json!({
            "id": "back", "type": "navigate_tree", "session": session, "targetId": branch["id"],
        }))
        .await;
    assert_eq!(switched["success"], true, "{switched}");
    let current = &switched["data"]["current"];
    assert_eq!(current["conversationId"], key["conversationId"]);
    assert_ne!(current["generation"], key["generation"]);

    let export = json!({
        "id": "export", "type": "export_html", "session": session, "outputPath": "branch.html",
    });
    let missing = client.request(export.clone()).await;
    assert_eq!(missing["code"], "missing_expected", "{missing}");
    assert_eq!(missing["data"]["current"], *current);
    let mut export = export;
    export["expected"] = key;
    let stale = client.request(export.clone()).await;
    assert_eq!(stale["code"], "stale_conversation", "{stale}");
    assert_eq!(stale["data"]["current"], *current);
    let path = cwd.join("branch.html");
    assert!(!path.exists());

    export["expected"] = current.clone();
    let success = client.request(export).await;
    assert_eq!(success["success"], true, "{success}");
    assert_eq!(success["key"], *current);
    assert_eq!(Path::new(success["data"]["path"].as_str().unwrap()), path);
    assert!(path.is_file());
}

#[tokio::test]
async fn model_changes_publish_once_from_extension_and_rpc() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("model.ts"),
        r#"export default function(pixy) {
  pixy.registerProvider("mock", {
    baseUrl: "https://example.test", apiKey: "test-key", api: "openai-completions",
    models: ["mock-1", "mock-2"].map(id => ({
      id, name: id, reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 128000, maxTokens: 4096
    })),
  });
  pixy.registerCommand("change-model", { async handler(_args, ctx) {
    const next = ctx.modelRegistry.find("mock", "mock-2");
    if (!await pixy.setModel(next)) throw new Error("setModel failed");
  } });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    for (mut request, model) in [
        (
            json!({"type": "prompt", "message": "/change-model"}),
            "mock-2",
        ),
        (
            json!({"type": "set_model", "provider": "mock", "modelId": "mock-1"}),
            "mock-1",
        ),
    ] {
        request["id"] = json!("change");
        request["session"] = json!(session);
        client.send_scoped(request).await;
        let mut changes = Vec::new();
        loop {
            let wire = client.recv().await;
            if wire["type"] == "response" && wire["id"] == "change" {
                assert_eq!(wire["success"], true, "{wire}");
                break;
            }
            if wire["type"] == "session_state_changed" {
                changes.push(wire);
            }
            assert!(
                changes
                    .last()
                    .is_none_or(|wire| wire["key"] == client.keys[&session])
            );
        }
        let live = client
            .request(json!({"id": "state", "type": "get_state", "session": session}))
            .await;
        assert_eq!(live["data"]["model"]["id"], model, "{live}");
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0]["state"]["model"]["id"], model);
        let data = snapshot(&mut client, &session).await;
        assert_eq!(data["state"]["model"]["id"], model, "{data}");
    }
}

fn install_model_publication_extension(root: &Path) {
    let extensions = root.join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("model.ts"),
        r#"export default function(pixy) {
  const register = contextWindow => pixy.registerProvider("mock", {
    baseUrl: "https://example.test", apiKey: "test-key", api: "openai-completions",
    models: ["mock-1", "mock-2"].map(id => ({
      id, name: id, reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow, maxTokens: 4096
    })),
  });
  register(128000);
  pixy.on("model_select", async (_event, ctx) => {
    await ctx.ui.input("Model selected");
  });
  pixy.registerCommand("change-model", { async handler(_args, ctx) {
    const next = ctx.modelRegistry.find("mock", "mock-2");
    if (!await pixy.setModel(next)) throw new Error("setModel failed");
  } });
  pixy.registerCommand("refresh-model", { handler() { register(256000); } });
}"#,
    )
    .unwrap();
}

#[tokio::test]
async fn model_selection_is_published_while_the_hook_waits_for_an_answer() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    install_model_publication_extension(dir.path());
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    for (mut request, model) in [
        (
            json!({"type": "prompt", "message": "/change-model"}),
            "mock-2",
        ),
        (
            json!({"type": "set_model", "provider": "mock", "modelId": "mock-1"}),
            "mock-1",
        ),
        (json!({"type": "cycle_model"}), "mock-2"),
    ] {
        request["id"] = json!("change");
        request["session"] = json!(session);
        client.send_scoped(request).await;
        let question = receive_until(&mut client, |wire| {
            assert_ne!(wire["id"], "change", "{wire}");
            wire["method"] == "input"
        })
        .await;
        let live = client
            .request(json!({"id": "state", "type": "get_state", "session": session}))
            .await;
        assert_eq!(live["data"]["model"]["id"], model, "{live}");
        let data = snapshot(&mut client, &session).await;
        assert_eq!(data["state"]["model"], live["data"]["model"], "{data}");
        assert_eq!(
            data["state"]["thinkingLevel"],
            live["data"]["thinkingLevel"]
        );

        client
            .send_scoped(json!({
                "id": "answer", "type": "extension_ui_response", "session": session,
                "requestId": question["id"], "answer": {"value": "ready"},
            }))
            .await;
        let (mut answered, mut changed) = (false, false);
        while !answered || !changed {
            let wire = client.recv().await;
            if wire["id"] == "answer" {
                assert_eq!(wire["success"], true, "{wire}");
                answered = true;
            } else if wire["id"] == "change" {
                assert_eq!(wire["success"], true, "{wire}");
                changed = true;
            }
        }
    }
}

#[tokio::test]
async fn answering_a_question_during_model_selection_matches_event_replay() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    install_model_publication_extension(dir.path());
    let host = host_with(dir.path(), 0, 16);
    let mut events_client = Client::connect(&host).await;
    let mut answers = Client::connect(&host).await;
    let session = events_client.create(&cwd, json!({})).await;
    let initial = snapshot(&mut events_client, &session).await;
    let initial_seq = initial["snapshotSeq"].as_u64().unwrap();
    let attached = answers
        .request(json!({
            "id": "attach", "type": "host.attach", "session": session, "since": initial_seq,
        }))
        .await;
    assert_eq!(attached["success"], true, "{attached}");

    events_client.send_scoped(json!({
        "id": "change", "type": "set_model", "session": session, "provider": "mock", "modelId": "mock-2",
    })).await;
    let mut events = Vec::new();
    collect_through(&mut events_client, &mut events, initial_seq, |event| {
        assert_ne!(event["id"], "change", "{event}");
        event["type"] == "extension_ui_request"
    })
    .await;
    for (command, args, state) in [
        (
            "set_steering_mode",
            json!({"mode": "all"}),
            json!({"steeringMode": "all"}),
        ),
        (
            "set_follow_up_mode",
            json!({"mode": "all"}),
            json!({"followUpMode": "all"}),
        ),
        (
            "set_auto_compaction",
            json!({"enabled": false}),
            json!({"autoCompactionEnabled": false}),
        ),
    ] {
        let mut request = args;
        request["id"] = json!(command);
        request["type"] = json!(command);
        request["session"] = json!(session);
        let response = answers.request_scoped(request).await;
        assert_eq!(response["success"], true, "{response}");
        collect_through(&mut events_client, &mut events, initial_seq, |event| {
            assert_ne!(event["id"], "change", "{event}");
            event["type"] == "session_state_changed"
        })
        .await;
        assert_eq!(events.last().unwrap()["state"], state);
    }
    let opened = snapshot(&mut answers, &session).await;
    assert_eq!(opened["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(opened["state"]["model"]["id"], "mock-2");
    assert_snapshot_replay(&initial, &events, &opened);
    let question = &opened["pendingUiRequests"][0];
    assert_eq!(question["method"], "input");

    let answer = |value| {
        json!({
            "id": "answer", "type": "extension_ui_response", "session": session,
            "expected": opened["key"], "requestId": question["requestId"], "answer": value,
        })
    };
    let invalid = answers.request(answer(json!({"confirmed": true}))).await;
    assert_eq!(invalid["success"], false, "{invalid}");
    assert_eq!(
        invalid["error"],
        "Invalid answer for the extension UI request"
    );
    assert_eq!(snapshot(&mut answers, &session).await, opened);

    let answered = answers.request(answer(json!({"value": "ready"}))).await;
    assert_eq!(answered["success"], true, "{answered}");
    collect_through(&mut events_client, &mut events, initial_seq, |event| {
        if event["id"] == "change" {
            assert_eq!(event["success"], true, "{event}");
            return true;
        }
        false
    })
    .await;
    let resolved = snapshot(&mut answers, &session).await;
    assert_eq!(resolved["snapshotSeq"], events.last().unwrap()["seq"]);
    assert_eq!(resolved["pendingUiRequests"], json!([]));
    assert_eq!(events.last().unwrap()["reason"], "answered");
    assert_snapshot_replay(&initial, &events, &resolved);
}

#[tokio::test]
async fn replacing_the_active_model_definition_updates_the_snapshot() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    install_model_publication_extension(dir.path());
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    let before = snapshot(&mut client, &session).await;
    assert_eq!(before["state"]["model"]["id"], "mock-1");
    assert_eq!(before["state"]["model"]["contextWindow"], 128000);
    let response = client
        .request_scoped(json!({
            "id": "refresh", "type": "prompt", "session": session, "message": "/refresh-model",
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
    let live = client
        .request(json!({"id": "state", "type": "get_state", "session": session}))
        .await;
    assert_eq!(live["data"]["model"]["id"], "mock-1");
    assert_eq!(live["data"]["model"]["contextWindow"], 256000, "{live}");
    let after = snapshot(&mut client, &session).await;
    assert_eq!(after["state"]["model"], live["data"]["model"], "{after}");
}

#[tokio::test]
async fn refreshing_the_active_model_definition_updates_the_snapshot() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("model.ts"),
        r#"export default function(pixy) {
  const model = contextWindow => ({
    id: "refreshable-1", name: "Refreshable", reasoning: false, input: ["text"],
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    contextWindow, maxTokens: 4096,
  });
  pixy.registerCommand("register-refreshable", { handler(_args, ctx) {
    pixy.registerProvider("refreshable", {
      baseUrl: "https://example.test", apiKey: "test-key", api: "openai-completions",
      models: [model(128000)],
      async refreshModels() {
        await ctx.ui.input("Finish model refresh");
        return [model(256000)];
      },
    });
  } });
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut client = Client::connect(&host).await;
    let session = client.create(&cwd, json!({})).await;
    client
        .send_scoped(json!({
            "id": "register", "type": "prompt", "session": session, "message": "/register-refreshable",
        }))
        .await;
    let question = receive_until(&mut client, |wire| {
        if wire["id"] == "register" {
            assert_eq!(wire["success"], true, "{wire}");
        }
        wire["method"] == "input"
    })
    .await;
    let response = client
        .request_scoped(json!({
            "id": "select", "type": "set_model", "session": session,
            "provider": "refreshable", "modelId": "refreshable-1",
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
    let before = snapshot(&mut client, &session).await;
    assert_eq!(before["state"]["model"]["id"], "refreshable-1");
    assert_eq!(before["state"]["model"]["contextWindow"], 128000);

    let response = client
        .request_scoped(json!({
            "id": "finish", "type": "extension_ui_response", "session": session,
            "requestId": question["id"], "answer": {"value": "ready"},
        }))
        .await;
    assert_eq!(response["success"], true, "{response}");
    let live = tokio::time::timeout(WAIT, async {
        loop {
            let live = client
                .request(json!({"id": "state", "type": "get_state", "session": session}))
                .await;
            assert_eq!(live["success"], true, "{live}");
            if live["data"]["model"]["contextWindow"] == 256000 {
                break live;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("provider refresh did not update the registry");
    let after = snapshot(&mut client, &session).await;
    assert_eq!(after["state"]["model"], live["data"]["model"], "{after}");
    assert!(after["snapshotSeq"].as_u64().unwrap() > before["snapshotSeq"].as_u64().unwrap());
}

#[tokio::test]
async fn before_switch_confirm_accepts_both_proceed_and_cancel_answers() {
    let dir = TempDir::new().unwrap();
    let cwd = project(dir.path(), "a");
    let extensions = dir.path().join("agent/extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("confirm.ts"),
        r#"export default function(pixy) {
  pixy.on("session_before_switch", async (_event, ctx) => ({
    cancel: !await ctx.ui.confirm("Switch?", "Create a new session"),
  }));
}"#,
    )
    .unwrap();
    let host = host_with(dir.path(), 0, 16);
    let mut one = Client::connect(&host).await;
    let mut two = Client::connect(&host).await;
    let session = one.create(&cwd, json!({})).await;
    let key = one.keys[&session].clone();
    let attach = two
        .request(json!({"id": "attach", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attach["success"], true, "{attach}");
    for confirmed in [false, true] {
        one.send_scoped(json!({"id": "switch", "type": "new_session", "session": session}))
            .await;
        let question = loop {
            let wire = one.recv().await;
            if wire["type"] == "extension_ui_request" {
                break wire;
            }
            assert_ne!(wire["id"], "switch", "{wire}");
        };
        assert_eq!(question["method"], "confirm");
        assert_eq!(question["key"], key);
        let pending = snapshot(&mut two, &session).await;
        assert_eq!(pending["pendingUiRequests"][0]["requestId"], question["id"]);
        let answered = two
            .request_scoped(json!({
                "id": "answer", "type": "extension_ui_response", "session": session,
                "requestId": question["id"], "answer": {"confirmed": confirmed},
            }))
            .await;
        assert_eq!(answered["success"], true, "{answered}");
        let result = loop {
            let wire = one.recv().await;
            if wire["type"] == "response" && wire["id"] == "switch" {
                break wire;
            }
        };
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(result["data"]["cancelled"], !confirmed, "{result}");
        let after = snapshot(&mut two, &session).await;
        assert_eq!(after["key"], result["data"]["current"]);
        assert_eq!(after["key"] != key, confirmed, "{after}");
    }
}

#[tokio::test]
async fn shutdown_is_requested_when_the_client_closes_before_the_acknowledgment() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 16);
    let (near, far) = tokio::io::duplex(1024);
    let (host_reader, host_writer) = tokio::io::split(far);
    let done = tokio::spawn(host.clone().serve_connection(host_reader, host_writer));
    let (reader, writer) = tokio::io::split(near);
    let mut gone = Client::from_stream(reader, writer).await;
    gone.send(json!({"id": "shutdown", "type": "host.shutdown"}))
        .await;
    drop(gone);
    tokio::time::timeout(WAIT, done).await.unwrap().unwrap();

    let mut other = Client::connect(&host).await;
    let refused = other
        .request(json!({
            "id": "c", "type": "host.create", "cwd": project(dir.path(), "a"), "args": MODEL_ARGS,
        }))
        .await;
    assert_eq!(refused["error"], "The host is shutting down", "{refused}");
}
