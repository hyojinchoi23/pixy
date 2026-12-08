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
    BoxedStream, Client, ClientConfig, ClientError, ConnectionState, Connector,
    ConversationErrorCode, ConversationKey, CreateOptions, EventStream, ReconnectPolicy, Session,
    SessionEvent, SessionState, StoredQuery,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, copy_bidirectional},
    task::AbortHandle,
};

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
        .request(
            "prompt",
            &session.attach_info().key,
            [("message", json!(text))],
        )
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

    let key = &alpha.attach_info().key;
    let state = alpha.request("get_state", key, []).await.unwrap();
    assert_eq!(state["success"], true, "{state}");
    assert_eq!(state["key"], json!(key));
    let refused = alpha
        .request("no_such_command", key, [])
        .await
        .err()
        .unwrap();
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
    let state = session
        .request("get_state", &session.attach_info().key, [])
        .await
        .unwrap();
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
    let (shared, mut shared_events) = other.attach(session.id(), None, None).await.unwrap();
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
        let snapshot = reopened.snapshot().await.unwrap();
        let text = json!(snapshot.messages).to_string();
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

    let duplicate = client
        .attach(session.id(), Some(0), None)
        .await
        .err()
        .unwrap();
    assert!(
        matches!(duplicate, ClientError::AlreadyAttached(_)),
        "{duplicate}"
    );

    let mut second = session.events().await.unwrap();
    session.detach().await.unwrap();
    assert!(events.next().await.is_none());
    assert!(second.next().await.is_none());

    let (again, mut replay) = client
        .attach(session.id(), Some(last - 2), None)
        .await
        .unwrap();
    assert_eq!(again.attach_info().last_seq, last);
    assert_eq!(
        numbered(&[next_event(&mut replay).await, next_event(&mut replay).await]),
        [last - 1, last]
    );

    let unknown = client.attach("nope", None, None).await.err().unwrap();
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

#[tokio::test]
async fn command_arguments_cannot_redirect_a_session_request() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let client = client_of(&Wire::to(&host)).await;
    let (one, _) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    let (two, _) = client
        .create(CreateOptions::new(project(dir.path(), "b")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    let key = &one.attach_info().key;
    let response = one
        .request(
            "set_session_name",
            key,
            [
                ("type", json!("get_state")),
                ("session", json!(two.id())),
                ("expected", json!(two.attach_info().key)),
                ("id", json!("wrong-id")),
                ("name", json!("intended")),
            ],
        )
        .await
        .unwrap();
    assert_eq!(response["command"], "set_session_name");
    assert_eq!(response["session"], one.id());
    assert_ne!(response["id"], "wrong-id");
    assert_eq!(
        one.snapshot().await.unwrap().state["sessionName"],
        "intended"
    );
    assert_ne!(
        two.snapshot().await.unwrap().state["sessionName"],
        "intended"
    );
}

#[tokio::test]
async fn conversation_errors_report_the_current_key_without_retrying() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let client = client_of(&Wire::to(&host)).await;
    let (session, mut events) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    let previous = &session.attach_info().key;
    let switched = session.request("new_session", previous, []).await.unwrap();
    let SessionEvent::Event(change) = next_event(&mut events).await else {
        panic!("expected a conversation change");
    };
    assert_eq!(change.kind(), "host.conversation_changed");
    assert_eq!(change.body["previous"], json!(previous));
    let current = session.snapshot().await.unwrap().key;
    assert_eq!(current.generation, previous.generation + 1);
    assert_eq!(change.body["current"], json!(current));
    assert_eq!(switched["key"], json!(previous));
    assert_eq!(switched["data"]["current"], json!(current));

    let failed_switch = session
        .request("switch_session", &current, [])
        .await
        .unwrap_err();
    assert!(
        matches!(&failed_switch, ClientError::Command(error)
        if error.key.as_ref() == Some(&current) && error.current.as_ref() == Some(&current)),
        "{failed_switch}"
    );

    let stale = session
        .request("set_session_name", previous, [("name", json!("stale"))])
        .await
        .unwrap_err();
    assert!(
        matches!(stale, ClientError::Conversation {
        code: ConversationErrorCode::StaleConversation,
        current: ref key,
        key: Some(ref origin),
        ..
    } if key == &current && origin == previous),
        "{stale}"
    );
    let stale_answer = session
        .send(
            "extension_ui_response",
            previous,
            [("requestId", json!("old-request"))],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(stale_answer, ClientError::Conversation {
        code: ConversationErrorCode::StaleConversation,
        current: ref key,
        ..
    } if key == &current),
        "{stale_answer}"
    );
    let resolved = session
        .send(
            "extension_ui_response",
            &current,
            [
                ("requestId", json!("old-request")),
                ("answer", json!({"value": "done"})),
            ],
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&resolved, ClientError::AlreadyResolved {request_id, key: Some(key), ..}
            if request_id == "old-request" && key == &current),
        "{resolved}"
    );

    let missing = client
        .request(serde_json::Map::from_iter([
            ("type".into(), json!("set_session_name")),
            ("session".into(), json!(session.id())),
            ("name".into(), json!("missing")),
        ]))
        .await
        .unwrap_err();
    assert!(
        matches!(missing, ClientError::Conversation {
        code: ConversationErrorCode::MissingExpected,
        current: ref key,
        ..
    } if key == &current),
        "{missing}"
    );
    assert_eq!(
        session.snapshot().await.unwrap().state["sessionName"],
        json!(null)
    );

    let other = client_of(&Wire::to(&host)).await;
    let rejected = other
        .attach(
            session.id(),
            Some(change.seq),
            Some(&previous.conversation_id),
        )
        .await
        .err()
        .expect("attached to a different conversation");
    assert!(
        matches!(rejected, ClientError::Conversation {
        code: ConversationErrorCode::StaleConversation,
        current: ref key,
        ..
    } if key == &current),
        "{rejected}"
    );
    let (attached, _) = other
        .attach(
            session.id(),
            Some(change.seq),
            Some(&current.conversation_id),
        )
        .await
        .unwrap();
    assert_eq!(attached.attach_info().key, current);
}

#[tokio::test]
async fn sends_the_exact_expected_key_supplied_by_the_caller() {
    let dir = TempDir::new().unwrap();
    let (observed, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let mut config = HostConfig::new(environment(dir.path(), 0), dir.path().join("package"));
    config.before_acceptance = Some(Arc::new(move |command| {
        observed.send(command["expected"].clone()).unwrap();
        None
    }));
    let client = client_of(&Wire::to(&Host::new(config))).await;
    let (session, _) = client
        .create(CreateOptions::new(project(dir.path(), "a")).args(NO_SESSION_FILE))
        .await
        .unwrap();
    let expected = ConversationKey {
        conversation_id: "caller-supplied".into(),
        generation: 9_007_199_254_740_993,
    };
    let error = session
        .request(
            "abort",
            &expected,
            [("expected", json!(session.attach_info().key))],
        )
        .await
        .unwrap_err();
    assert_eq!(
        commands.try_recv().unwrap(),
        json!({"conversationId": "caller-supplied", "generation": 9_007_199_254_740_993_u64})
    );
    assert!(
        matches!(
            error,
            ClientError::Conversation {
                code: ConversationErrorCode::StaleConversation,
                ..
            }
        ),
        "{error}"
    );
}

#[tokio::test]
async fn round_trips_the_hosted_snapshot_and_session_metadata() {
    let dir = TempDir::new().unwrap();
    let host = host_with(dir.path(), 0, 4096);
    let client = client_of(&Wire::to(&host)).await;
    let cwd = project(dir.path(), "a");
    let (session, mut events) = client
        .create(CreateOptions::new(&cwd).args(PERSISTED))
        .await
        .unwrap();
    let info = session.attach_info();
    assert_eq!(info.cwd, cwd);
    assert!(info.session_file.is_some());
    assert_eq!(info.title, None);
    let snapshot = session.snapshot().await.unwrap();
    assert_eq!(snapshot.key, info.key);
    assert_eq!(snapshot.snapshot_seq, info.last_seq);
    assert!(snapshot.messages.is_empty());
    assert_eq!(snapshot.active_turn, None);
    assert_eq!(snapshot.queue, json!({"steering": [], "followUp": []}));
    assert!(snapshot.pending_ui_requests.is_empty());

    let enabled = !snapshot.state["autoCompactionEnabled"].as_bool().unwrap();
    session
        .request(
            "set_auto_compaction",
            &snapshot.key,
            [("enabled", json!(enabled))],
        )
        .await
        .unwrap();
    let SessionEvent::Event(changed) = next_event(&mut events).await else {
        panic!("expected a session state event");
    };
    assert_eq!(changed.kind(), "session_state_changed");
    assert_eq!(changed.key().as_ref(), Some(&snapshot.key));
    assert_eq!(changed.body["state"]["autoCompactionEnabled"], enabled);
    let updated = session.snapshot().await.unwrap();
    assert_eq!(updated.key, snapshot.key);
    assert_eq!(updated.snapshot_seq, changed.seq);
    assert_eq!(updated.state["autoCompactionEnabled"], enabled);
    let listed = client.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].key, updated.key);
    assert_eq!(listed[0].last_seq, updated.snapshot_seq);
    assert_eq!(listed[0].cwd, info.cwd);
    assert_eq!(listed[0].session_file, info.session_file);
    assert_eq!(listed[0].title, info.title);
}

struct ActivityHost;

impl Connector for ActivityHost {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async {
            let (client, host) = tokio::io::duplex(1 << 20);
            tokio::spawn(async move {
                let (reader, mut writer) = tokio::io::split(host);
                let mut lines = BufReader::new(reader).lines();
                writer
                    .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
                    .await
                    .unwrap();
                for (kind, session, pending) in [
                    ("host.create", "created", 1),
                    ("host.attach", "attached", 2),
                ] {
                    let command: Value =
                        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    assert_eq!(command["type"], kind);
                    let response = json!({
                        "type": "response", "command": kind, "id": command["id"], "success": true,
                        "data": {
                            "session": session, "cwd": "/", "state": "running", "firstSeq": 1,
                            "lastSeq": 3, "gap": false, "isStreaming": true, "pendingUiRequestCount": pending,
                            "key": {"conversationId": "conversation", "generation": 1},
                        },
                    });
                    writer
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                }
            });
            Ok(Box::new(client) as BoxedStream)
        })
    }
}

#[tokio::test]
async fn parses_activity_from_create_and_attach() {
    let client = Client::connect_with(ActivityHost, quick_config())
        .await
        .unwrap();
    let (created, _created_events) = client.create(CreateOptions::new("/")).await.unwrap();
    let (attached, _attached_events) = client.attach("attached", Some(3), None).await.unwrap();
    for (session, pending) in [(&created, 1), (&attached, 2)] {
        assert!(session.attach_info().is_streaming);
        assert_eq!(session.attach_info().pending_ui_request_count, pending);
        assert_eq!(session.attach_info().last_seq, 3);
    }
}

struct SnapshotHost(Value);

impl Connector for SnapshotHost {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        let snapshot = self.0.clone();
        Box::pin(async move {
            let (client, host) = tokio::io::duplex(1 << 20);
            tokio::spawn(async move {
                let (reader, mut writer) = tokio::io::split(host);
                let mut lines = BufReader::new(reader).lines();
                writer
                    .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
                    .await
                    .unwrap();
                let attach = json!({"data": {
                    "session": "hosted", "cwd": "/", "state": "running", "firstSeq": 1,
                    "lastSeq": 0, "gap": false, "isStreaming": false, "pendingUiRequestCount": 0,
                    "key": {"conversationId": "conversation", "generation": 1},
                }});
                for (kind, mut response) in [("host.attach", attach), ("get_messages", snapshot)] {
                    let command: Value =
                        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                    assert_eq!(command["type"], kind);
                    response["type"] = json!("response");
                    response["command"] = json!(kind);
                    response["id"] = command["id"].clone();
                    response["success"] = json!(true);
                    writer
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .unwrap();
                }
            });
            Ok(Box::new(client) as BoxedStream)
        })
    }
}

#[tokio::test]
async fn snapshot_rejects_missing_or_different_conversation_keys() {
    let key = json!({"conversationId": "conversation", "generation": 1});
    let data = json!({
        "key": key, "snapshotSeq": 0, "messages": [], "state": {}, "activeTurn": null,
        "queue": {"steering": [], "followUp": []}, "pendingUiRequests": [],
    });
    let mut without_inner = data.clone();
    without_inner.as_object_mut().unwrap().remove("key");
    for (reply, expected) in [
        (json!({"data": data}), "missing key"),
        (
            json!({"key": {"conversationId": "conversation", "generation": 2}, "data": data}),
            "key does not match data.key",
        ),
        (
            json!({"key": key, "data": without_inner}),
            "missing data.key",
        ),
    ] {
        let client = Client::connect_with(SnapshotHost(reply), quick_config())
            .await
            .unwrap();
        let (session, _) = client.attach("hosted", None, None).await.unwrap();
        let error = session.snapshot().await.unwrap_err();
        assert!(
            matches!(error, ClientError::Protocol(ref message) if message.contains(expected)),
            "{error}"
        );
    }
}

struct OneConnection(Mutex<Option<DuplexStream>>);

impl Connector for OneConnection {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async {
            self.0
                .lock()
                .unwrap()
                .take()
                .map(|stream| Box::new(stream) as BoxedStream)
                .ok_or_else(|| io::Error::from(io::ErrorKind::ConnectionRefused))
        })
    }
}

async fn shutdown_test_connection() -> (Client, BufReader<DuplexStream>) {
    let (client, mut host) = tokio::io::duplex(1024);
    host.write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
        .await
        .unwrap();
    let client = Client::connect_with(OneConnection(Mutex::new(Some(client))), quick_config())
        .await
        .unwrap();
    (client, BufReader::new(host))
}

#[tokio::test(start_paused = true)]
async fn long_operations_can_complete_after_the_request_timeout() {
    let (client, mut host) = shutdown_test_connection().await;
    let mut request = std::pin::pin!(
        client.request(
            json!({"type": "compact", "session": "test", "expected": {
                "conversationId": "conversation", "generation": 1,
            }})
            .as_object()
            .unwrap()
            .clone()
        )
    );
    let mut line = String::new();
    tokio::select! {
        outcome = &mut request => panic!("request finished before the host read it: {outcome:?}"),
        count = host.read_line(&mut line) => assert!(count.unwrap() > 0),
    }
    let wire: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(wire["type"], "compact");
    tokio::select! {
        outcome = &mut request => panic!("request finished before the host replied: {outcome:?}"),
        () = tokio::time::sleep(WAIT + Duration::from_secs(1)) => {}
    }

    let reply = json!({
        "id": wire["id"], "type": "response", "command": "compact", "success": true,
    });
    host.write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(request.await.unwrap(), reply);
}

#[tokio::test]
async fn host_shutdown_waits_for_peer_close_without_reconnecting() {
    let (requester, mut host) = shutdown_test_connection().await;
    let (observer, mut other_host) = shutdown_test_connection().await;
    let mut observer_state = observer.watch_state();
    let stop = tokio::spawn({
        let requester = requester.clone();
        async move { requester.shutdown_host().await }
    });

    tokio::time::timeout(WAIT, async {
        for kind in ["host.shutdown", "host.list"] {
            let list = if kind == "host.list" {
                Some(tokio::spawn({
                    let requester = requester.clone();
                    async move { requester.list().await.unwrap() }
                }))
            } else {
                None
            };
            let mut line = String::new();
            host.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], kind);
            let reply = json!({
                "id": request["id"], "type": "response", "command": kind,
                "success": true, "data": {"sessions": []},
            });
            host.write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            if let Some(list) = list {
                assert!(list.await.unwrap().is_empty());
            }
        }
        assert!(
            !stop.is_finished(),
            "shutdown completed before the host closed"
        );
        other_host
            .write_all(b"{\"type\":\"host.shutdown\"}\n")
            .await
            .unwrap();
        drop(other_host);
        drop(host);
        stop.await.unwrap().unwrap();
        assert_eq!(requester.state(), ConnectionState::Closed);
        observer_state
            .wait_for(|state| *state != ConnectionState::Connected)
            .await
            .unwrap();
        assert_eq!(observer.state(), ConnectionState::Closed);
    })
    .await
    .unwrap();
}

struct Stalled(u64);

impl Connector for Stalled {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        let protocol = self.0;
        Box::pin(async move {
            let (client_end, mut far) = tokio::io::duplex(64);
            tokio::spawn(async move {
                let hello =
                    format!("{{\"type\":\"host.hello\",\"protocol\":{protocol},\"client\":1}}\n");
                let _ = tokio::io::AsyncWriteExt::write_all(&mut far, hello.as_bytes()).await;
                std::future::pending::<()>().await;
            });
            Ok(Box::new(client_end) as BoxedStream)
        })
    }
}

#[tokio::test]
async fn rejects_a_v1_host_with_a_version_mismatch() {
    let error = Client::connect_with(Stalled(1), quick_config())
        .await
        .err()
        .expect("accepted a protocol v1 host");
    assert!(matches!(
        error,
        ClientError::VersionMismatch {
            expected: 2,
            actual: 1
        }
    ));
    assert!(error.to_string().contains("expected 2, got 1"), "{error}");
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
    let client = Client::connect_with(Stalled(2), config).await.unwrap();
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
