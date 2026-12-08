use std::{
    fs,
    future::Future,
    io::{self, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use pixy_core::core::session_environment::SessionEnvironment;
use pixy_serve::{Host, HostConfig};
use pixy_serve_client::{
    BoxedStream, Client, ClientConfig, ClientError, ConnectionState, Connector, CreateOptions,
    EventStream, ReconnectPolicy, Session, SessionEvent, SessionState, StoredQuery,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::{io::copy_bidirectional, task::AbortHandle};

const WAIT: Duration = Duration::from_secs(60);
const NO_SESSION_FILE: [&str; 3] = ["--no-session", "--model", "mock/mock-1"];
const PERSISTED: [&str; 2] = ["--model", "mock/mock-1"];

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
        (name == "PIXY_CODING_AGENT_DIR").then(|| agent_dir.clone())
    })
}

fn host_with(root: &Path, port: u16, event_buffer: usize) -> Arc<Host> {
    let mut config = HostConfig::new(environment(root, port), root.join("package"));
    config.event_buffer = event_buffer;
    Host::new(config)
}

struct Link {
    host: Mutex<Arc<Host>>,
    refuse: AtomicBool,
    pumps: Mutex<Vec<AbortHandle>>,
}

#[derive(Clone)]
struct Wire(Arc<Link>);

impl Wire {
    fn to(host: &Arc<Host>) -> Self {
        Self(Arc::new(Link {
            host: Mutex::new(host.clone()),
            refuse: AtomicBool::new(false),
            pumps: Mutex::new(Vec::new()),
        }))
    }

    fn sever(&self) {
        for pump in self.0.pumps.lock().unwrap().drain(..) {
            pump.abort();
        }
    }

    fn refuse(&self, refuse: bool) {
        self.0.refuse.store(refuse, Ordering::SeqCst);
    }

    fn replace_host(&self, host: &Arc<Host>) {
        *self.0.host.lock().unwrap() = host.clone();
    }
}

impl Connector for Wire {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async move {
            if self.0.refuse.load(Ordering::SeqCst) {
                return Err(io::Error::from(io::ErrorKind::ConnectionRefused));
            }
            let host = self.0.host.lock().unwrap().clone();
            let (client_end, mut near) = tokio::io::duplex(1 << 20);
            let (mut far, host_end) = tokio::io::duplex(1 << 20);
            let (reader, writer) = tokio::io::split(host_end);
            tokio::spawn(host.serve_connection(reader, writer));
            let pump = tokio::spawn(async move {
                let _ = copy_bidirectional(&mut near, &mut far).await;
            });
            self.0.pumps.lock().unwrap().push(pump.abort_handle());
            Ok(Box::new(client_end) as BoxedStream)
        })
    }
}

fn quick_config() -> ClientConfig {
    ClientConfig {
        request_timeout: WAIT,
        write_timeout: WAIT,
        reconnect: Some(ReconnectPolicy {
            initial_delay: Duration::from_millis(20),
            max_delay: Duration::from_millis(100),
            max_attempts: None,
        }),
    }
}

async fn client_of(wire: &Wire) -> Client {
    Client::connect_with(wire.clone(), quick_config())
        .await
        .unwrap()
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

async fn until_settled(events: &mut EventStream) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    loop {
        let event = next_event(events).await;
        let done = matches!(&event, SessionEvent::Event(event) if event.kind() == "agent_settled");
        seen.push(event);
        if done {
            return seen;
        }
    }
}

fn numbered(events: &[SessionEvent]) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Event(event) => Some(event.seq),
            _ => None,
        })
        .collect()
}

fn message_text(events: &[SessionEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Event(event) if event.kind() == "message_end" => {
                Some(event.body["message"].to_string())
            }
            _ => None,
        })
        .collect()
}

async fn prompt(session: &Session, text: &str) {
    session
        .request("prompt", [("message", json!(text))])
        .await
        .unwrap();
}

#[tokio::test]
async fn one_client_follows_two_sessions() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let client = client_of(&Wire::to(&host)).await;
    let (alpha, mut alpha_events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    let (beta, mut beta_events) = client
        .create(CreateOptions::new(project(dir.path(), "b")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    assert_ne!(alpha.id(), beta.id());
    assert!(!alpha.attach_info().gap);

    prompt(&alpha, "alpha-prompt").await;
    prompt(&beta, "beta-prompt").await;
    let alpha_seen = until_settled(&mut alpha_events).await;
    let beta_seen = until_settled(&mut beta_events).await;
    assert!(message_text(&alpha_seen).contains("reply-alpha"));
    assert!(message_text(&beta_seen).contains("reply-beta"));
    let expected: Vec<u64> = (1..=alpha_seen.len() as u64).collect();
    assert_eq!(numbered(&alpha_seen), expected);
    assert_eq!(alpha.last_seq(), expected.len() as u64);

    let listed = client.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .all(|entry| entry.state == SessionState::Running)
    );
    assert_eq!(
        listed
            .iter()
            .find(|entry| entry.session == alpha.id())
            .unwrap()
            .last_seq,
        alpha.last_seq()
    );

    let state = alpha.request("get_state", []).await.unwrap();
    assert_eq!(state["success"], true, "{state}");
    let refused = alpha.request("no_such_command", []).await.err().unwrap();
    assert!(matches!(refused, ClientError::Command(_)), "{refused}");
}

#[tokio::test]
async fn reconnecting_continues_the_stream_without_gaps_or_repeats() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::from_millis(600)), 4096);
    let wire = Wire::to(&host);
    let client = client_of(&wire).await;
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    prompt(&session, "alpha-prompt").await;
    let mut seen = Vec::new();
    loop {
        let event = next_event(&mut events).await;
        let started =
            matches!(&event, SessionEvent::Event(event) if event.kind() == "message_start");
        seen.push(event);
        if started {
            break;
        }
    }
    wire.sever();
    seen.extend(until_settled(&mut events).await);

    let expected: Vec<u64> = (1..=numbered(&seen).len() as u64).collect();
    assert_eq!(numbered(&seen), expected);
    let notices: Vec<&SessionEvent> = seen
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Event(_)))
        .collect();
    assert_eq!(
        notices,
        [&SessionEvent::Disconnected, &SessionEvent::Reconnected]
    );
    assert!(message_text(&seen).contains("reply-alpha"));
    assert_eq!(client.state(), ConnectionState::Connected);
    let state = session.request("get_state", []).await.unwrap();
    assert_eq!(state["success"], true);
}

#[tokio::test]
async fn requests_fail_fast_while_the_connection_is_down() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let wire = Wire::to(&host);
    let client = client_of(&wire).await;
    wire.refuse(true);
    wire.sever();
    let mut states = client.watch_state();
    tokio::time::timeout(
        WAIT,
        states.wait_for(|state| matches!(state, ConnectionState::Reconnecting { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    let error = client.list().await.err().unwrap();
    assert!(matches!(error, ClientError::Disconnected), "{error}");

    wire.refuse(false);
    tokio::time::timeout(
        WAIT,
        states.wait_for(|state| *state == ConnectionState::Connected),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(client.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn reports_a_gap_when_the_host_dropped_missed_events() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4);
    let away = Wire::to(&host);
    let client = client_of(&away).await;
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    assert_eq!(session.last_seq(), 0);
    away.refuse(true);
    away.sever();

    let other = client_of(&Wire::to(&host)).await;
    let (shared, mut shared_events) = other.attach(session.id(), None).await.unwrap();
    prompt(&shared, "alpha-prompt").await;
    until_settled(&mut shared_events).await;

    away.refuse(false);
    let mut notices = Vec::new();
    while !notices
        .iter()
        .any(|notice| matches!(notice, SessionEvent::Gap { .. }))
    {
        let event = next_event(&mut events).await;
        if !matches!(event, SessionEvent::Event(_)) {
            notices.push(event);
        }
    }
    assert_eq!(notices[0], SessionEvent::Disconnected);
    assert_eq!(notices[1], SessionEvent::Reconnected);
    let SessionEvent::Gap { first_seq } = notices[2] else {
        panic!("expected a gap, got {notices:?}");
    };
    assert!(first_seq > 1);
}

#[tokio::test]
async fn a_restarted_host_loses_its_sessions_and_the_client_starts_over() {
    let dir = TempDir::new().unwrap();
    let port = mock_llm(Duration::ZERO);
    let wire = Wire::to(&host_with(dir.path(), port, 4096));
    let client = client_of(&wire).await;
    let (_session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();

    wire.replace_host(&host_with(dir.path(), port, 4096));
    wire.sever();
    assert_eq!(next_event(&mut events).await, SessionEvent::Disconnected);
    assert_eq!(next_event(&mut events).await, SessionEvent::Lost);
    assert!(
        tokio::time::timeout(WAIT, events.next())
            .await
            .unwrap()
            .is_none()
    );

    assert!(client.list().await.unwrap().is_empty());
    let (fresh, mut fresh_events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    prompt(&fresh, "alpha-prompt").await;
    let seen = until_settled(&mut fresh_events).await;
    assert!(message_text(&seen).contains("reply-alpha"));
}

#[tokio::test]
async fn lists_saved_sessions_and_reopens_them_by_path_or_continue() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let client = client_of(&Wire::to(&host)).await;
    let cwd = project(dir.path(), "a");
    let query = StoredQuery {
        cwd: Some(cwd.clone()),
        ..StoredQuery::default()
    };
    assert!(client.list_stored(query.clone()).await.unwrap().is_empty());

    let (session, mut events) = client
        .create(CreateOptions::new(&cwd).args(PERSISTED))
        .await
        .unwrap();
    prompt(&session, "alpha-prompt").await;
    until_settled(&mut events).await;
    session.close().await.unwrap();

    let mut stored = Vec::new();
    for _ in 0..200 {
        stored = client.list_stored(query.clone()).await.unwrap();
        if stored.first().is_some_and(|entry| entry.message_count >= 2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(stored.len(), 1, "{stored:?}");
    let entry = &stored[0];
    assert_eq!(entry.cwd, cwd);
    assert_eq!(entry.first_message, "alpha-prompt");
    assert!(entry.path.is_file());
    assert!(entry.all_messages_text.is_none());
    assert!(entry.modified > 0 && entry.created.is_some());

    let elsewhere = StoredQuery {
        cwd: Some(project(dir.path(), "b")),
        ..StoredQuery::default()
    };
    assert!(client.list_stored(elsewhere).await.unwrap().is_empty());
    let everywhere = StoredQuery {
        all: true,
        include_text: true,
        ..StoredQuery::default()
    };
    let all = client.list_stored(everywhere).await.unwrap();
    assert_eq!(all.len(), 1);
    assert!(
        all[0]
            .all_messages_text
            .as_deref()
            .unwrap()
            .contains("reply-alpha")
    );

    for extra in [
        vec![
            "--session".to_owned(),
            entry.path.to_string_lossy().into_owned(),
        ],
        vec!["--continue".to_owned()],
    ] {
        let args: Vec<String> = PERSISTED
            .iter()
            .map(|arg| (*arg).to_owned())
            .chain(extra)
            .collect();
        let (reopened, _events) = client
            .create(CreateOptions::new(&cwd).args(args))
            .await
            .unwrap();
        let messages = reopened.request("get_messages", []).await.unwrap();
        let text = messages["data"].to_string();
        assert!(text.contains("alpha-prompt"), "{text}");
        assert!(text.contains("reply-alpha"), "{text}");
        reopened.close().await.unwrap();
    }
}

#[tokio::test]
async fn detaching_ends_the_stream_and_attaching_again_replays_from_since() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let client = client_of(&Wire::to(&host)).await;
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    prompt(&session, "alpha-prompt").await;
    let seen = until_settled(&mut events).await;
    let last = session.last_seq();
    assert_eq!(numbered(&seen).last(), Some(&last));

    let duplicate = client.attach(session.id(), Some(0)).await.err().unwrap();
    assert!(
        matches!(duplicate, ClientError::AlreadyAttached(_)),
        "{duplicate}"
    );

    let mut second = session.events().await.unwrap();
    session.detach().await.unwrap();
    assert!(events.next().await.is_none());
    assert!(second.next().await.is_none());

    let (again, mut replay) = client.attach(session.id(), Some(last - 2)).await.unwrap();
    assert_eq!(again.attach_info().last_seq, last);
    assert_eq!(
        numbered(&[next_event(&mut replay).await, next_event(&mut replay).await]),
        [last - 1, last]
    );

    let unknown = client.attach("nope", None).await.err().unwrap();
    assert!(matches!(unknown, ClientError::Command(_)), "{unknown}");
}

#[cfg(unix)]
#[tokio::test]
async fn connects_to_the_host_socket_by_endpoint() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), mock_llm(Duration::ZERO), 4096);
    let socket = pixy_serve_client::endpoint_in(&dir.path().join("agent"));
    assert_eq!(socket, pixy_serve::endpoint(host.environment()).unwrap());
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

    let client = Client::connect(&socket).await.unwrap();
    assert!(client.list().await.unwrap().is_empty());
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    prompt(&session, "alpha-prompt").await;
    until_settled(&mut events).await;

    client.shutdown();
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    let refused = Client::connect(&socket).await.err().unwrap();
    assert!(matches!(refused, ClientError::Io(_)), "{refused}");
}

struct Stalled;

impl Connector for Stalled {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async {
            let (client_end, mut far) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let _ = tokio::io::AsyncWriteExt::write_all(
                    &mut far,
                    b"{\"type\":\"host.hello\",\"protocol\":1,\"client\":1}\n",
                )
                .await;
                std::future::pending::<()>().await;
            });
            Ok(Box::new(client_end) as BoxedStream)
        })
    }
}

#[tokio::test]
async fn a_host_that_stops_reading_fails_the_request_and_still_lets_the_client_shut_down() {
    let config = ClientConfig {
        request_timeout: WAIT,
        write_timeout: Duration::from_millis(200),
        reconnect: Some(ReconnectPolicy {
            initial_delay: Duration::from_millis(20),
            max_delay: Duration::from_millis(100),
            max_attempts: None,
        }),
    };
    let client = Client::connect_with(Stalled, config).await.unwrap();
    let mut message = serde_json::Map::new();
    message.insert("type".into(), json!("host.list"));
    message.insert("padding".into(), json!("x".repeat(8192)));
    let error = client.request(message).await.err().unwrap();
    assert!(matches!(error, ClientError::Disconnected), "{error}");

    let mut states = client.watch_state();
    client.shutdown();
    tokio::time::timeout(
        WAIT,
        states.wait_for(|state| *state == ConnectionState::Closed),
    )
    .await
    .unwrap()
    .unwrap();
    let after = client.list().await.err().unwrap();
    assert!(matches!(after, ClientError::Closed), "{after}");
}

#[test]
fn keeps_environment_values_and_arguments_out_of_debug_output() {
    let options = CreateOptions::new("/work/project")
        .args(["--api-key", "fake-key-in-args"])
        .env("PIXY_FAKE_TOKEN", "fake-key-in-env");

    let printed = format!("{options:?} {options:#?}");

    assert!(!printed.contains("fake-key-in-args"), "{printed}");
    assert!(!printed.contains("fake-key-in-env"), "{printed}");
    assert!(printed.contains("PIXY_FAKE_TOKEN"), "{printed}");
    assert!(printed.contains("arg_count"), "{printed}");
}
