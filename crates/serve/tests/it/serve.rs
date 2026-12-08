use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};

use pixy_core::core::session_environment::SessionEnvironment;
use pixy_serve::{Host, HostConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};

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
    reader: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    writer: WriteHalf<DuplexStream>,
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
        let mut client = Self {
            reader: BufReader::new(reader).lines(),
            writer,
        };
        let hello = client.recv().await;
        assert_eq!(hello["type"], "host.hello");
        assert_eq!(hello["protocol"], 1);
        client
    }

    async fn send(&mut self, value: Value) {
        self.writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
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

    one.send(json!({"id": "1", "type": "prompt", "session": alpha, "message": "alpha-prompt"}))
        .await;
    two.send(json!({"id": "1", "type": "prompt", "session": beta, "message": "beta-prompt"}))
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
        .send(json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}))
        .await;
    let mut checked = 0;
    loop {
        let line = client.recv_line().await;
        let mut wire: serde_json::Map<String, Value> = serde_json::from_str(&line).unwrap();
        if wire["type"] == "response" {
            continue;
        }
        let keys: Vec<&String> = wire.keys().collect();
        assert_eq!(&keys[keys.len() - 2..], ["session", "seq"], "{line}");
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
        .send(json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
        .send(json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
            .request(json!({
                "id": "bash", "type": "bash", "session": session,
                "command": "echo $PIXY_SERVE_PROBE",
            }))
            .await;
        assert_eq!(response["success"], true, "{response}");
        assert_eq!(response["data"]["output"], format!("{expected}\n"));
    }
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
async fn a_response_to_a_detached_client_is_dropped_not_broadcast() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let mut one = Client::connect(&host).await;
    let mut two = Client::connect(&host).await;
    let session = one.create(&project(dir.path(), "a"), json!({})).await;
    let attached = two
        .request(json!({"id": "a", "type": "host.attach", "session": session}))
        .await;
    assert_eq!(attached["success"], true);

    one.send(json!({"id": "slow", "type": "bash", "session": session, "command": "sleep 1"}))
        .await;
    let detached = one
        .request(json!({"id": "d", "type": "host.detach", "session": session}))
        .await;
    assert_eq!(detached["data"]["detached"], true);
    tokio::time::sleep(Duration::from_millis(1500)).await;

    two.send(json!({"id": "m", "type": "get_state", "session": session}))
        .await;
    loop {
        let message = two.recv().await;
        if message["type"] == "response" {
            assert_eq!(message["id"], "m", "{message}");
            break;
        }
    }
}

#[tokio::test]
async fn replays_more_events_than_the_client_queue_holds_and_continues_live() {
    let dir = TempDir::new().unwrap();
    let host = host_queued(dir.path(), mock_llm(Duration::ZERO), 256, 8);
    let mut first = Client::connect(&host).await;
    let session = first.create(&project(dir.path(), "a"), json!({})).await;
    for turn in 0..4 {
        first
            .send(json!({"id": format!("p{turn}"), "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
    late.send(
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
        .send(json!({"id": "mine", "type": "bash", "session": session, "command": "echo a; sleep 0.3; echo b"}))
        .await;
    client
        .send(json!({"type": "bash", "session": session, "command": "echo c"}))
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
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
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
            .send(json!({"id": format!("p{turn}"), "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
        .send(json!({"id": "live", "type": "prompt", "session": session, "message": "beta-prompt"}))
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
        .send(json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
        .send(json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
        .send(json!({"id": "1", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
        .request(json!({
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
                .send(json!({"id": "p", "type": "prompt", "session": session, "message": "alpha-prompt"}))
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
