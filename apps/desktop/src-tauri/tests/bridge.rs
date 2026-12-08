#![cfg(unix)]

use std::time::Duration;

use pixy_desktop_lib::bridge::{Bridge, Environment, ErrorCode, ErrorKind, QUIT_DEADLINE};
use pixy_serve_client::endpoint_in;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::{io::AsyncWriteExt, net::UnixListener, task::JoinHandle, time::timeout};

const HELLO: &str = "{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n";
const REQUEST_KINDS: [&str; 10] = [
    "prompt",
    "abort",
    "clear_queue",
    "set_model",
    "set_thinking_level",
    "get_messages",
    "get_state",
    "get_session_stats",
    "get_available_models",
    "extension_ui_response",
];

fn command_fields() -> Map<String, Value> {
    Map::from_iter([(
        "expected".into(),
        json!({"conversationId": "c1", "generation": 1}),
    )])
}

struct SilentHost {
    root: TempDir,
    accepting: JoinHandle<()>,
}

impl Drop for SilentHost {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

fn silent_host(hello: &'static str) -> SilentHost {
    let root = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(endpoint_in(root.path())).unwrap();
    let accepting = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            if stream.write_all(hello.as_bytes()).await.is_ok() {
                open.push(stream);
            }
        }
    });
    SilentHost { root, accepting }
}

fn bridge_to(host: &SilentHost) -> Bridge {
    let agent_dir = host.root.path().to_string_lossy().into_owned();
    Bridge::new(
        Environment::new([("PIXY_CODING_AGENT_DIR", agent_dir)]),
        None,
    )
}

#[tokio::test]
async fn another_protocol_number_is_a_protocol_mismatch() {
    let host = silent_host("{\"type\":\"host.hello\",\"protocol\":1,\"client\":1}\n");
    let error = bridge_to(&host).connect().await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
}

#[tokio::test]
async fn quit_returns_the_connect_error_for_a_live_incompatible_serve() {
    let host = silent_host("{\"type\":\"host.hello\",\"protocol\":1,\"client\":1}\n");
    let bridge = bridge_to(&host);
    let error = bridge.connect().await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
    assert_eq!(
        bridge.stop_sessions(QUIT_DEADLINE).await.unwrap_err(),
        error
    );
}

#[tokio::test]
async fn quit_succeeds_if_the_incompatible_serve_has_gone_away() {
    let mut host = silent_host("{\"type\":\"host.hello\",\"protocol\":1,\"client\":1}\n");
    let bridge = bridge_to(&host);
    assert_eq!(
        bridge.connect().await.unwrap_err().kind,
        ErrorKind::ProtocolMismatch
    );
    host.accepting.abort();
    assert!((&mut host.accepting).await.unwrap_err().is_cancelled());
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

#[tokio::test]
async fn a_hello_that_is_wrong_in_another_way_is_a_protocol_error() {
    for hello in [
        "not json\n",
        "{\"type\":\"host.goodbye\",\"protocol\":2}\n",
        "{\"type\":\"host.hello\"}\n",
    ] {
        let host = silent_host(hello);
        let error = bridge_to(&host).connect().await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol, "{hello}");
    }
}

#[tokio::test]
async fn stopping_the_sessions_gives_up_at_the_deadline() {
    let host = silent_host(HELLO);
    let bridge = bridge_to(&host);
    assert!(!bridge.connect().await.unwrap().info.started);
    let stopping = bridge.stop_sessions(Duration::from_millis(50));
    let error = timeout(Duration::from_secs(10), stopping)
        .await
        .expect("stop_sessions ran past its own deadline")
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout);
}

#[tokio::test]
async fn refuses_commands_the_screen_does_not_send() {
    let bridge = Bridge::new(Environment::default(), None);
    for kind in [
        "bash",
        "steer",
        "follow_up",
        "export_html",
        "new_session",
        "host.create",
        "host.close",
        "host.prompt",
        "",
    ] {
        let error = bridge
            .session_request("s1", kind, Map::new())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Command, "request {kind}");
    }
}

#[tokio::test]
async fn rejects_unknown_fields_on_extension_ui_responses() {
    let bridge = Bridge::new(Environment::default(), None);
    for name in ["unknown", "id", "value", "confirmed", "cancelled"] {
        let mut fields = command_fields();
        fields.insert(name.into(), true.into());
        let error = bridge
            .session_request("s1", "extension_ui_response", fields)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Command, "field {name}");
        assert!(error.message.contains(name));
    }
}

#[tokio::test]
async fn lets_the_commands_of_the_screen_reach_the_connection() {
    let bridge = Bridge::new(Environment::default(), None);
    for kind in REQUEST_KINDS {
        let fields = if kind == "get_messages" {
            Map::new()
        } else {
            command_fields()
        };
        let error = bridge
            .session_request("s1", kind, fields)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Disconnected, "request {kind}");
    }
}

#[tokio::test]
async fn refuses_missing_or_invalid_expected_before_accessing_the_connection() {
    let bridge = Bridge::new(Environment::default(), None);
    for invalid in [
        None,
        Some(Value::Null),
        Some(json!({"conversationId": "c1"})),
        Some(json!({"conversationId": "", "generation": 1})),
        Some(json!({"conversationId": "c1", "generation": 0})),
        Some(json!({"conversationId": "c1", "generation": -1})),
        Some(json!({"conversationId": "c1", "generation": 1.5})),
        Some(json!({"conversationId": "c1", "generation": 9_007_199_254_740_992_u64})),
    ] {
        let fields = Map::from_iter(invalid.map(|expected| ("expected".into(), expected)));
        let request = bridge
            .session_request("s1", "prompt", fields)
            .await
            .unwrap_err();
        assert_eq!(request.kind, ErrorKind::Command);
        assert_eq!(request.code, Some(ErrorCode::MissingExpected));
        assert_eq!(request.data, None);
    }
}

#[tokio::test]
async fn refuses_fields_that_could_override_the_command_envelope() {
    let bridge = Bridge::new(Environment::default(), None);
    for name in ["type", "id", "session", "command"] {
        let mut fields = command_fields();
        fields.insert(name.into(), json!("host.close"));
        let error = bridge
            .session_request("s1", "prompt", fields)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Command);
        assert!(error.message.contains(name));
    }
}
