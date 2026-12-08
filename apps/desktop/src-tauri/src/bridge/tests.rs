use std::{
    future::{Future, ready},
    io,
    pin::Pin,
};

use pixy_serve_client::{BoxedStream, ClientConfig, Connector, ReconnectPolicy};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
    sync::oneshot,
};

use super::*;

struct MemoryConnector(Mutex<Option<BoxedStream>>);

impl Connector for MemoryConnector {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(ready(
            lock(&self.0)
                .take()
                .ok_or_else(|| io::ErrorKind::NotConnected.into()),
        ))
    }
}

pub(crate) async fn memory_bridge(client_stream: DuplexStream) -> Bridge {
    let client = Client::connect_with(
        MemoryConnector(Mutex::new(Some(Box::new(client_stream)))),
        ClientConfig {
            reconnect: None,
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();
    let bridge = Bridge::new(Environment::default(), None);
    install_memory_client(&bridge, client).await;
    bridge
}

async fn install_memory_client(bridge: &Bridge, client: Client) {
    let info = Arc::new(ConnectInfo {
        agent_dir: "/agent".into(),
        endpoint: "/agent/serve.sock".into(),
        started: false,
        protocol: 2,
    });
    let watcher = watch_connection(
        client.watch_state(),
        bridge.batcher.clone(),
        bridge.sessions.clone(),
        info.clone(),
    );
    *bridge.connection.lock().await = ConnectionSlot::Open(Connection {
        client,
        info,
        pid: None,
        watcher,
    });
}

async fn reply(writer: &mut (impl AsyncWrite + Unpin), request: &Value, data: Value) {
    writer.write_all(format!("{}\n", json!({
        "type": "response", "success": true, "id": request["id"], "command": request["type"], "data": data,
    })).as_bytes()).await.unwrap();
}

#[tokio::test]
async fn connect_returns_the_current_state_and_also_queues_it_for_polling() {
    let (client_stream, mut host_stream) = tokio::io::duplex(4096);
    host_stream
        .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
        .await
        .unwrap();
    let bridge = memory_bridge(client_stream).await;
    let reply = bridge.connect().await.unwrap();
    assert!(matches!(
        &reply.connection,
        BridgeItem::Connection {
            state: ConnectionKind::Connected,
            revision: 1,
            ..
        }
    ));
    assert_eq!(reply.info.protocol, 2);
    let batch = bridge.next_batch(0).await.unwrap();
    assert_eq!(batch.items, vec![reply.connection]);
}

#[tokio::test]
async fn stopping_sessions_without_a_connection_can_quit() {
    let bridge = Bridge::new(Environment::default(), None);
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

#[tokio::test]
async fn quit_reports_a_protocol_mismatch_until_the_serve_is_gone() {
    let (client, mut host) = tokio::io::duplex(4096);
    host.write_all(b"{\"type\":\"host.hello\",\"protocol\":1}\n")
        .await
        .unwrap();
    let bridge = Bridge::new(Environment::default(), None);
    let error = bridge
        .connect_using(async {
            let error = Client::connect_with(
                MemoryConnector(Mutex::new(Some(Box::new(client)))),
                ClientConfig::default(),
            )
            .await
            .err()
            .unwrap();
            Err(error.into())
        })
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
    assert_eq!(bridge.shutdown_host(ready(false)).await.unwrap_err(), error);
    drop(host);
    bridge.shutdown_host(ready(true)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stopping_sessions_after_the_connection_closed_can_quit() {
    let (client, mut host) = tokio::io::duplex(4096);
    host.write_all(b"{\"type\":\"host.hello\",\"protocol\":2}\n")
        .await
        .unwrap();
    let bridge = memory_bridge(client).await;
    let mut state = bridge.client().await.unwrap().watch_state();
    drop(host);
    state
        .wait_for(|state| *state == ConnectionState::Closed)
        .await
        .unwrap();
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

struct ReconnectMemory {
    initial: MemoryConnector,
    attempt: tokio::sync::Mutex<oneshot::Receiver<Option<DuplexStream>>>,
}

impl Connector for ReconnectMemory {
    fn connect(&self) -> Pin<Box<dyn Future<Output = io::Result<BoxedStream>> + Send + '_>> {
        Box::pin(async {
            if let Ok(stream) = self.initial.connect().await {
                return Ok(stream);
            }
            (&mut *self.attempt.lock().await)
                .await
                .ok()
                .flatten()
                .map(|stream| Box::new(stream) as BoxedStream)
                .ok_or_else(|| io::ErrorKind::NotConnected.into())
        })
    }
}

async fn reconnecting_bridge() -> (Bridge, oneshot::Sender<Option<DuplexStream>>) {
    let (client, mut host) = tokio::io::duplex(4096);
    host.write_all(b"{\"type\":\"host.hello\",\"protocol\":2}\n")
        .await
        .unwrap();
    let (release, attempt) = oneshot::channel();
    let client = Client::connect_with(
        ReconnectMemory {
            initial: MemoryConnector(Mutex::new(Some(Box::new(client)))),
            attempt: tokio::sync::Mutex::new(attempt),
        },
        ClientConfig {
            reconnect: Some(ReconnectPolicy {
                max_attempts: Some(1),
                ..ReconnectPolicy::default()
            }),
            ..ClientConfig::default()
        },
    )
    .await
    .unwrap();
    let mut state = client.watch_state();
    let bridge = Bridge::new(Environment::default(), None);
    install_memory_client(&bridge, client).await;
    drop(host);
    state
        .wait_for(|state| matches!(state, ConnectionState::Reconnecting { .. }))
        .await
        .unwrap();
    (bridge, release)
}

#[tokio::test(start_paused = true)]
async fn quit_waits_for_reconnect_and_then_for_host_shutdown() {
    let (bridge, release) = reconnecting_bridge().await;
    let mut quit = std::pin::pin!(bridge.stop_sessions(QUIT_DEADLINE));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(quit.as_mut().poll(cx).is_pending()))
            .await
    );
    let (client, host) = tokio::io::duplex(4096);
    release.send(Some(client)).unwrap();
    let serve = async {
        let (reader, mut writer) = tokio::io::split(host);
        writer
            .write_all(b"{\"type\":\"host.hello\",\"protocol\":2}\n")
            .await
            .unwrap();
        let request: Value = serde_json::from_str(
            &BufReader::new(reader)
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(request["type"], "host.shutdown");
        reply(&mut writer, &request, Value::Null).await;
        writer
            .write_all(b"{\"type\":\"host.shutdown\"}\n")
            .await
            .unwrap();
    };
    let (stopped, ()) = tokio::join!(quit, serve);
    stopped.unwrap();
}

#[tokio::test(start_paused = true)]
async fn quit_exits_when_reconnect_fails_and_times_out_when_it_stalls() {
    let (bridge, release) = reconnecting_bridge().await;
    release.send(None).unwrap();
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();

    let (bridge, _waiting_for_reconnect) = reconnecting_bridge().await;
    let start = tokio::time::Instant::now();
    let error = bridge.stop_sessions(QUIT_DEADLINE).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert_eq!(start.elapsed(), QUIT_DEADLINE);
}

#[tokio::test(start_paused = true)]
async fn quit_uses_the_remaining_deadline_to_wait_for_serve_to_close() {
    let (bridge, release) = reconnecting_bridge().await;
    let (client, host) = tokio::io::duplex(4096);
    let start = tokio::time::Instant::now();
    let serve = async {
        tokio::time::sleep(Duration::from_secs(4)).await;
        release.send(Some(client)).unwrap();
        let (reader, mut writer) = tokio::io::split(host);
        writer
            .write_all(b"{\"type\":\"host.hello\",\"protocol\":2}\n")
            .await
            .unwrap();
        let request: Value = serde_json::from_str(
            &BufReader::new(reader)
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(request["type"], "host.shutdown");
        reply(&mut writer, &request, Value::Null).await;
        writer
    };
    let (stopped, host) = tokio::join!(bridge.stop_sessions(QUIT_DEADLINE), serve);
    assert_eq!(stopped.unwrap_err().kind, ErrorKind::Timeout);
    assert_eq!(start.elapsed(), QUIT_DEADLINE);
    drop(host);
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

#[tokio::test]
async fn forwards_v2_commands_and_preserves_snapshot_response_keys_and_errors() {
    let key = json!({"conversationId": "c1", "generation": 1});
    let next = json!({"conversationId": "c2", "generation": 2});
    let summary = json!({
        "session": "s1", "key": key, "sessionFile": "/work/one.jsonl", "title": "One",
        "cwd": "/work", "state": "running", "lastSeq": 4, "firstSeq": 1, "gap": false,
        "isStreaming": true, "pendingUiRequestCount": 2,
    });
    let snapshot = json!({
        "key": next, "snapshotSeq": 5,
        "messages": [{"role": "user", "content": "hello"}], "state": {"thinkingLevel": "off"},
        "activeTurn": {"assistant": null, "tools": []},
        "futureSnapshotField": {"preserved": true},
        "queue": {"steering": ["next"], "followUp": []}, "pendingUiRequests": [],
    });
    let answer = json!({"value": "choice"});
    let command = json!({
        "type": "extension_ui_response", "session": "s1", "expected": key, "requestId": "q1", "answer": answer,
    });
    let mut listed = summary.clone();
    listed.as_object_mut().unwrap().remove("firstSeq");
    listed.as_object_mut().unwrap().remove("gap");
    listed["exitCode"] = Value::Null;
    listed["attached"] = 1.into();
    let exchanges = [
        (
            json!({"type": "host.list"}),
            json!({"success": true, "data": {"sessions": [listed]}}),
        ),
        (
            json!({"type": "host.attach", "session": "s1", "since": 4, "expectedConversationId": "c1"}),
            json!({"success": true, "data": summary}),
        ),
        (command.clone(), json!({"success": true, "key": key})),
        (
            command,
            json!({"success": false, "error": "Question unavailable", "key": key}),
        ),
        (
            json!({"type": "clear_queue", "session": "s1", "expected": key}),
            json!({"success": false, "error": "Conversation changed", "code": "stale_conversation", "data": {"current": next}, "key": key}),
        ),
        (
            json!({"type": "get_messages", "session": "s1"}),
            json!({"success": true, "key": next, "data": snapshot}),
        ),
        (
            json!({"type": "get_messages", "session": "s1"}),
            json!({"success": true, "key": key, "data": snapshot}),
        ),
        (
            json!({"type": "get_messages", "session": "s1"}),
            json!({"success": true, "data": snapshot}),
        ),
    ];
    let (client_stream, host_stream) = tokio::io::duplex(4096);
    let host = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(host_stream);
        let mut lines = BufReader::new(reader).lines();
        writer
            .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
            .await
            .unwrap();
        for (expected, mut reply) in exchanges {
            let line = lines.next_line().await.unwrap().unwrap();
            let mut request: Map<String, Value> = serde_json::from_str(&line).unwrap();
            reply["id"] = request.remove("id").unwrap();
            assert_eq!(Value::Object(request), expected);
            reply["type"] = json!("response");
            reply["command"] = expected["type"].clone();
            writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let bridge = memory_bridge(client_stream).await;
    assert_eq!(bridge.list_sessions().await.unwrap(), vec![listed]);
    assert_eq!(
        bridge.attach_session("s1", 4, Some("c1")).await.unwrap(),
        summary
    );
    let expected = Map::from_iter([("expected".into(), key.clone())]);
    let mut fields = expected.clone();
    fields.insert("requestId".into(), json!("q1"));
    fields.insert("answer".into(), answer);
    let reply = bridge
        .session_request("s1", "extension_ui_response", fields.clone())
        .await
        .unwrap();
    assert_eq!(reply, json!({"key": key, "data": null}));
    let error = bridge
        .session_request("s1", "extension_ui_response", fields)
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({"kind": "command", "message": "Question unavailable"})
    );
    let error = bridge
        .session_request("s1", "clear_queue", expected)
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({"kind": "command", "message": "Conversation changed", "code": "stale_conversation", "data": {"current": next}})
    );
    let reply = bridge
        .session_request("s1", "get_messages", Map::new())
        .await
        .unwrap();
    assert_eq!(reply, json!({"key": next, "data": snapshot}));
    for _ in 0..2 {
        let error = bridge
            .session_request("s1", "get_messages", Map::new())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Protocol);
    }
    host.await.unwrap();
}

fn summary(id: &str, seq: u64, pending: u64) -> Value {
    json!({
        "session": id, "key": {"conversationId": id, "generation": 1}, "sessionFile": null,
        "cwd": "/work", "title": null, "state": "running", "lastSeq": seq,
        "isStreaming": pending > 0, "pendingUiRequestCount": pending, "exitCode": null, "attached": 1,
    })
}

fn attachment(id: &str, seq: u64, pending: u64) -> Value {
    let mut data = summary(id, seq, pending);
    let fields = data.as_object_mut().unwrap();
    fields.remove("exitCode");
    fields.remove("attached");
    data["firstSeq"] = 1.into();
    data["gap"] = false.into();
    data
}

#[tokio::test(start_paused = true)]
async fn another_session_can_attach_while_the_first_host_reply_is_pending() {
    let (client_stream, host_stream) = tokio::io::duplex(4096);
    let (reading_first, first_seen) = oneshot::channel();
    let (second_finished, release_first) = oneshot::channel();
    let host = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(host_stream);
        let mut lines = BufReader::new(reader).lines();
        writer
            .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
            .await
            .unwrap();
        let list: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(list["type"], "host.list");
        reply(
            &mut writer,
            &list,
            json!({"sessions": [summary("first", 0, 0), summary("second", 0, 0)]}),
        )
        .await;
        let first: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(first["session"], "first");
        reading_first.send(()).unwrap();
        let second: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(second["session"], "second");
        reply(&mut writer, &second, attachment("second", 0, 0)).await;
        release_first.await.unwrap();
        reply(&mut writer, &first, attachment("first", 0, 0)).await;
    });
    let bridge = memory_bridge(client_stream).await;
    bridge.list_sessions().await.unwrap();
    timeout(Duration::from_secs(1), async {
        tokio::join!(
            async {
                assert_eq!(
                    bridge.attach_session("first", 0, None).await.unwrap()["session"],
                    "first"
                );
            },
            async {
                first_seen.await.unwrap();
                assert_eq!(
                    bridge.attach_session("second", 0, None).await.unwrap()["session"],
                    "second"
                );
                second_finished.send(()).unwrap();
            }
        );
    })
    .await
    .unwrap();
    host.await.unwrap();
}

#[tokio::test]
async fn create_and_attach_forward_status_without_an_extra_list() {
    let (client_stream, host_stream) = tokio::io::duplex(4096);
    let (finish, finished) = oneshot::channel();
    let host = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(host_stream);
        let mut lines = BufReader::new(reader).lines();
        writer
            .write_all(b"{\"type\":\"host.hello\",\"protocol\":2,\"client\":1}\n")
            .await
            .unwrap();
        for (kind, id, seq, pending) in [
            ("host.create", "new", 1, 1),
            ("host.attach", "running", 3, 2),
        ] {
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["type"], kind);
            reply(&mut writer, &request, attachment(id, seq, pending)).await;
        }
        finished.await.unwrap();
    });
    let bridge = memory_bridge(client_stream).await;
    assert_eq!(
        bridge.create_session("/work".into(), vec![]).await.unwrap(),
        attachment("new", 1, 1)
    );
    assert_eq!(
        bridge.attach_session("running", 3, None).await.unwrap(),
        attachment("running", 3, 2)
    );
    finish.send(()).unwrap();
    host.await.unwrap();
}
