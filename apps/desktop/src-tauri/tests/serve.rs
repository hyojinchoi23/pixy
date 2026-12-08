mod support;

use std::{
    fs,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

use pixy_desktop_lib::bridge::{
    Bridge, BridgeItem, ConnectionKind, Environment, ErrorKind, QUIT_DEADLINE,
};
use serde_json::{Map, Value, json};

use support::{
    LaunchedServe, args, closed, collect_event, collect_until, event, fields, hello_back, host,
    host_with_mock, launch, open, running, session_file, stop, stream_reply,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launches_serve_streams_a_turn_and_stops_every_session() {
    let host = host();
    let (bridge, mut batches) = open(&host);
    let _serve = launch(&bridge).await;
    let connected = bridge.connect().await.unwrap();
    assert_eq!(connected.info.agent_dir, host.agent.to_string_lossy());
    assert!(matches!(
        connected.connection,
        BridgeItem::Connection {
            state: ConnectionKind::Connected,
            ..
        }
    ));

    let attach = bridge
        .create_session(
            host.work.clone(),
            args(&["--no-session", "--model", "mock/mock-1"]),
        )
        .await
        .unwrap();
    let session = attach["session"].as_str().unwrap().to_owned();
    let key = &attach["key"];
    bridge.set_open_sessions(vec![session.clone()]);
    assert_eq!(attach["state"], "running");
    assert_eq!(attach["cwd"], host.work);
    assert!(key["conversationId"].is_string());
    assert_eq!(key["generation"], 1);

    let prompt = bridge
        .session_request(&session, "prompt", fields(key, &[("message", "hello")]))
        .await
        .unwrap();
    assert_eq!(&prompt["key"], key);
    let items = collect_event(&mut batches, &session, "agent_settled").await;
    for item in &items {
        if let BridgeItem::Event {
            session: owner,
            key: origin,
            body,
            ..
        } = item
            && owner == &session
            && matches!(body["type"].as_str(), Some("agent_start" | "agent_settled"))
        {
            assert_eq!(json!(origin), *key);
        }
    }

    let events: Vec<(u64, &str)> = items
        .iter()
        .filter_map(|item| event(item, &session))
        .collect();
    assert!(
        events.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "seq is not strictly increasing: {events:?}"
    );
    let position = |kind: &str| events.iter().position(|(_, found)| *found == kind);
    let start = position("agent_start").expect("agent_start arrived");
    let end = position("agent_settled").expect("agent_settled arrived");
    assert!(
        start < end,
        "agent_start came after agent_settled: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|(_, kind)| !matches!(*kind, "turn_start" | "turn_end" | "agent_end"))
    );
    assert!(items.iter().any(|item| matches!(item, BridgeItem::Advance { session: owner, view_safe: true, .. } if owner == &session)));

    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
    let mut items = Vec::new();
    collect_until(&mut batches, &mut items, "the closed connection", closed).await;
    assert!(
        items.iter().any(
            |item| event(item, &session).is_some_and(|(_, kind)| kind == "host.session_closed")
        ),
        "serve closed the session before it stopped: {items:?}"
    );
    let info = bridge.connect().await.unwrap().info;
    assert!(info.started, "the next connect must start a new pixy serve");
    let _restarted = LaunchedServe(
        bridge
            .launched_pid()
            .await
            .expect("pixy serve was launched again"),
    );
    assert!(running(&bridge).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopened_app_finds_the_running_session_by_its_file() {
    let host = host();
    let (first, mut batches) = open(&host);
    let _serve = launch(&first).await;
    let attach = first
        .create_session(host.work.clone(), args(&["--model", "mock/mock-1"]))
        .await
        .unwrap();
    let session = attach["session"].as_str().unwrap().to_owned();
    let key = &attach["key"];
    first
        .session_request(&session, "prompt", fields(key, &[("message", "hello")]))
        .await
        .unwrap();
    collect_event(&mut batches, &session, "agent_settled").await;
    let file = session_file(&first, &session, key).await;
    assert_eq!(attach["sessionFile"], file);
    let stored = first.list_stored(None, true).await.unwrap();
    assert!(
        stored.iter().any(|entry| entry["path"] == file.as_str()),
        "host.list_stored does not list {file}: {stored:?}"
    );
    drop(first);
    drop(batches);

    let (second, mut batches) = open(&host);
    let info = second.connect().await.unwrap().info;
    assert!(!info.started, "the reopened app must reuse pixy serve");
    assert_eq!(second.launched_pid().await, None);
    assert_eq!(running(&second).await, std::slice::from_ref(&session));

    let listed = second.list_sessions().await.unwrap();
    let summary = listed
        .iter()
        .find(|entry| entry["session"] == session)
        .unwrap();
    assert_eq!(&summary["key"], key);
    assert_eq!(summary["sessionFile"], file);
    let expected = summary["key"]["conversationId"].as_str();
    let attach = second.attach_session(&session, 0, expected).await.unwrap();
    assert_eq!(attach["state"], "running");
    assert_eq!(attach["gap"], false);
    assert_eq!(&attach["key"], key);
    assert_eq!(attach["title"], summary["title"]);
    assert_eq!(attach["lastSeq"], summary["lastSeq"]);
    assert_eq!(session_file(&second, &session, key).await, file);
    let replayed = collect_event(&mut batches, &session, "agent_settled").await;
    assert!(
        replayed
            .iter()
            .any(|item| event(item, &session).is_some_and(|(_, kind)| kind == "agent_start")),
        "the host did not replay the turn: {replayed:?}"
    );

    let again = second.attach_session(&session, 0, None).await.unwrap();
    assert_eq!(again["session"], session.as_str());
    collect_event(&mut batches, &session, "agent_settled").await;
    assert_eq!(session_file(&second, &session, key).await, file);
    let snapshot = second
        .session_request(&session, "get_messages", Map::new())
        .await
        .unwrap();
    assert_eq!(&snapshot["key"], key);
    assert_eq!(&snapshot["data"]["key"], key);
    assert_eq!(snapshot["data"]["snapshotSeq"], again["lastSeq"]);
    assert!(
        snapshot["data"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "assistant")
    );

    for kind in ["bash", "host.close"] {
        let refused = second
            .session_request(&session, kind, fields(key, &[("command", "echo refused")]))
            .await
            .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Command, "{kind}");
    }
    assert_eq!(running(&second).await, std::slice::from_ref(&session));

    second.close_session(&session).await.unwrap();
    collect_event(&mut batches, &session, "host.session_closed").await;
    let resumed = second
        .create_session(
            host.work.clone(),
            args(&["--session", &file, "--model", "mock/mock-1"]),
        )
        .await
        .unwrap();
    let resumed_session = resumed["session"].as_str().unwrap();
    assert_ne!(resumed_session, session);
    assert_eq!(
        session_file(&second, resumed_session, &resumed["key"]).await,
        file
    );

    second.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_serve_closes_the_connection_and_the_next_connect_starts_another() {
    let host = host();
    let (bridge, mut batches) = open(&host);
    let crashed = launch(&bridge).await;
    let first = crashed.0;
    let attach = bridge
        .create_session(
            host.work.clone(),
            args(&["--no-session", "--model", "mock/mock-1"]),
        )
        .await
        .unwrap();
    let session = attach["session"].as_str().unwrap().to_owned();

    assert!(stop(first, true), "pixy serve {first} could not be killed");
    std::mem::forget(crashed);
    let mut items = Vec::new();
    collect_until(&mut batches, &mut items, "the closed connection", closed).await;
    let lost = items
        .iter()
        .position(|item| matches!(item, BridgeItem::Lost { session: owner } if *owner == session))
        .unwrap_or_else(|| panic!("no lost item for {session}: {items:?}"));
    let end = items.iter().position(closed).unwrap();
    assert!(lost < end, "the lost item came after closed: {items:?}");
    assert!(
        items.iter().any(|item| matches!(
            item,
            BridgeItem::Connection {
                state: ConnectionKind::Reconnecting,
                ..
            }
        )),
        "the client did not try to reconnect first: {items:?}"
    );

    let forgotten = bridge
        .session_request(&session, "get_state", fields(&attach["key"], &[]))
        .await
        .unwrap_err();
    assert_eq!(forgotten.kind, ErrorKind::NotAttached);
    bridge
        .stop_sessions(QUIT_DEADLINE)
        .await
        .expect("a serve that is already gone counts as stopped");

    let info = bridge.connect().await.unwrap().info;
    assert!(info.started, "connect must start pixy serve again");
    let second = bridge
        .launched_pid()
        .await
        .expect("pixy serve was launched again");
    let _serve = LaunchedServe(second);
    assert_ne!(first, second);
    assert!(running(&bridge).await.is_empty());
}

const PARTIAL_ASSISTANT: &str = concat!(
    "data: {\"id\":\"call\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Starting tool.\"}}]}\n\n",
    "data: {\"id\":\"call\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"tool-1\",\"type\":\"function\",\"function\":{\"name\":\"gated_tool\",\"arguments\":\"{\\\"label\\\":\"}}]}}]}\n\n",
);

const FINISH_ASSISTANT: &str = concat!(
    "data: {\"id\":\"call\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"ready\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

const GATED_TOOL: &str = r#"
import { Type } from "typebox";

export default function (pixy) {
  pixy.registerTool({
    name: "gated_tool",
    label: "Gated Tool",
    description: "Ask for an answer",
    parameters: Type.Object({ label: Type.String() }),
    async execute(_id, params, _signal, update, ctx) {
      update?.({ content: [{ type: "text", text: params.label }] });
      const answer = await ctx.ui.input("Finish tool", "Your answer", { timeout: 60_000 });
      return { content: [{ type: "text", text: `Answer: ${answer}` }] };
    },
  });
}
"#;

const TWO_READS: &str = concat!(
    "data: {\"id\":\"reads\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[",
    "{\"index\":0,\"id\":\"read-a\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}},",
    "{\"index\":1,\"id\":\"read-b\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"b.txt\\\"}\"}}",
    "]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
    "data: [DONE]\n\n",
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_session_takes_capped_tool_output_without_a_resync() {
    let calls = AtomicUsize::new(0);
    let host = host_with_mock(
        move |stream| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                stream_reply(stream, TWO_READS, "", || {});
            } else {
                hello_back(stream);
            }
        },
        None,
    );
    fs::write(host.agent.join("settings.json"), r#"{"toolMode":"direct"}"#).unwrap();
    let text: String = (0..2000)
        .map(|line| format!("line {line:04} \"quoted\" \\ padding that JSON has to escape\n"))
        .collect();
    for name in ["a.txt", "b.txt"] {
        fs::write(Path::new(&host.work).join(name), &text).unwrap();
    }

    let (bridge, mut batches) = open(&host);
    let _serve = launch(&bridge).await;
    let created = bridge
        .create_session(host.work.clone(), args(&["--model", "mock/mock-1"]))
        .await
        .unwrap();
    let session = created["session"].as_str().unwrap().to_owned();
    bridge.set_open_sessions(vec![session.clone()]);
    bridge
        .session_request(
            &session,
            "prompt",
            fields(&created["key"], &[("message", "Read both files.")]),
        )
        .await
        .unwrap();
    let items = collect_event(&mut batches, &session, "agent_settled").await;

    let recoveries = items
        .iter()
        .filter(|item| {
            matches!(item, BridgeItem::Resync { session: owner, .. } | BridgeItem::Gap { session: owner, .. } if *owner == session)
        })
        .count();
    let outputs: Vec<usize> = items
        .iter()
        .filter_map(|item| match item {
            BridgeItem::Event {
                session: owner,
                body,
                ..
            } if *owner == session && body["type"] == "tool_execution_end" => Some(
                body["result"]["content"][0]["text"]
                    .as_str()
                    .map_or(0, str::len),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(recoveries, 0, "capped tool output forced a resync");
    assert_eq!(outputs.len(), 2, "both reads finished: {outputs:?}");
    assert!(
        outputs.iter().all(|length| *length >= 45 * 1024),
        "each read returned capped output: {outputs:?}"
    );
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_or_checks_the_serve_v2_exchange() {
    let (release, gate) = mpsc::channel();
    let first_reply = Mutex::new(Some(gate));
    let package_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../packages/coding-agent")
        .canonicalize()
        .unwrap();
    let host = host_with_mock(
        move |stream| {
            let gate = first_reply.lock().unwrap().take();
            if let Some(gate) = gate {
                stream_reply(stream, PARTIAL_ASSISTANT, FINISH_ASSISTANT, || {
                    let _ = gate.recv();
                });
            } else {
                hello_back(stream);
            }
        },
        Some(&package_dir),
    );
    fs::write(host.agent.join("settings.json"), r#"{"toolMode":"direct"}"#).unwrap();
    let extensions = host.agent.join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(extensions.join("gated.ts"), GATED_TOOL).unwrap();

    let (bridge, mut batches) = open(&host);
    let _serve = launch(&bridge).await;
    let info = bridge.connect().await.unwrap().info;
    let created = bridge
        .create_session(
            host.work.clone(),
            args(&["--model", "mock/mock-1", "--no-builtin-tools"]),
        )
        .await
        .unwrap();
    let session = created["session"].as_str().unwrap();
    let key = &created["key"];
    bridge.set_open_sessions(vec![session.into()]);
    let idle = bridge.list_sessions().await.unwrap();
    let mut exchange = vec![
        json!({"kind": "connect", "value": info}),
        json!({"kind": "create", "value": created}),
        json!({"kind": "host.list", "phase": "idle", "value": idle}),
        snapshot_line(&bridge, session, "idle").await,
    ];
    bridge
        .session_request(
            session,
            "prompt",
            fields(key, &[("message", "Run the gated tool.")]),
        )
        .await
        .unwrap();

    let mut items = Vec::new();
    collect_until(&mut batches, &mut items, "partial tool arguments", |item| {
        matches!(item, BridgeItem::Event { session: owner, body, .. }
            if owner == session && body["type"] == "message_update" && body["assistantMessageEvent"]["type"] == "toolcall_delta")
    }).await;
    append_events(&mut exchange, &mut items, session);
    let assistant = snapshot_line(&bridge, session, "assistant").await;
    let content = &assistant["value"]["data"]["activeTurn"]["assistant"]["content"];
    assert_eq!(content[0]["text"], "Starting tool.");
    assert_eq!(content[1]["partialJson"], "{\"label\":");
    exchange.push(assistant);
    release.send(()).unwrap();

    let mut updated = false;
    let mut asked = false;
    collect_until(
        &mut batches,
        &mut items,
        "the running tool and its question",
        |item| {
            updated |=
                event(item, session).is_some_and(|(_, kind)| kind == "tool_execution_update");
            asked |= event(item, session).is_some_and(|(_, kind)| kind == "extension_ui_request");
            updated && asked
        },
    )
    .await;
    let request = items
        .iter()
        .find_map(|item| match item {
            BridgeItem::Event {
                session: owner,
                body,
                ..
            } if owner == session && body["type"] == "extension_ui_request" => Some(body),
            _ => None,
        })
        .unwrap();
    assert_eq!(request["method"], "input");
    assert_eq!(request["title"], "Finish tool");
    assert_eq!(request["placeholder"], "Your answer");
    let request_id = request["id"].as_str().unwrap().to_owned();
    append_events(&mut exchange, &mut items, session);

    let waiting = bridge.list_sessions().await.unwrap();
    let summary = waiting
        .iter()
        .find(|summary| summary["session"] == session)
        .unwrap();
    assert_eq!(summary["isStreaming"], true);
    assert_eq!(summary["pendingUiRequestCount"], 1);
    exchange.push(json!({"kind": "host.list", "phase": "waiting", "value": waiting}));
    let tool = snapshot_line(&bridge, session, "tool").await;
    let snapshot = &tool["value"]["data"];
    assert_eq!(
        snapshot["activeTurn"]["tools"][0]["partialResult"]["content"][0]["text"],
        "ready"
    );
    assert_eq!(snapshot["pendingUiRequests"][0]["requestId"], request_id);
    assert!(snapshot["pendingUiRequests"][0]["expiresAt"].is_number());
    exchange.push(tool);

    let mut answer = fields(key, &[("requestId", &request_id)]);
    answer.insert("answer".into(), json!({"value": "done"}));
    bridge
        .session_request(session, "extension_ui_response", answer)
        .await
        .unwrap();
    collect_until(&mut batches, &mut items, "agent settlement", |item| {
        event(item, session).is_some_and(|(_, kind)| kind == "agent_settled")
    })
    .await;
    let resolution = items
        .iter()
        .find_map(|item| match item {
            BridgeItem::Event {
                session: owner,
                body,
                ..
            } if owner == session && body["type"] == "extension_ui_resolved" => Some(body),
            _ => None,
        })
        .expect("the host broadcast the resolution");
    assert_eq!(resolution["requestId"], request_id);
    assert_eq!(resolution["reason"], "answered");
    assert!(
        items
            .iter()
            .any(|item| event(item, session).is_some_and(|(_, kind)| kind == "tool_execution_end"))
    );
    append_events(&mut exchange, &mut items, session);
    bridge.stop_sessions(QUIT_DEADLINE).await.unwrap();

    let conversation = key["conversationId"].as_str().unwrap();
    let session_file = created["sessionFile"].as_str().unwrap();
    let ids = [
        (session, "s1"),
        (conversation, "c1"),
        (request_id.as_str(), "q1"),
    ];
    let paths = path_placeholders(&[
        (session_file, "/fixture/session.jsonl"),
        (info.endpoint.as_str(), "/fixture/agent/serve.sock"),
        (info.agent_dir.as_str(), "/fixture/agent"),
        (host.work.as_str(), "/fixture/work"),
        package_placeholder(package_dir.to_str().unwrap()),
    ]);
    for line in &mut exchange {
        normalize(line, &ids, &paths);
    }
    check_recording(&exchange);
}

async fn snapshot_line(bridge: &Bridge, session: &str, phase: &str) -> Value {
    let snapshot = bridge
        .session_request(session, "get_messages", Map::new())
        .await
        .unwrap();
    json!({"kind": "snapshot", "phase": phase, "value": snapshot})
}

fn append_events(exchange: &mut Vec<Value>, items: &mut Vec<BridgeItem>, session: &str) {
    for item in items.drain(..) {
        if let Some((_, kind)) = event(&item, session) {
            exchange.push(serde_json::to_value(&item).unwrap());
            if kind == "agent_settled" {
                break;
            }
        } else if matches!(&item, BridgeItem::Advance { session: owner, .. } if owner == session) {
            exchange.push(serde_json::to_value(&item).unwrap());
        }
    }
}

struct PathPlaceholder<'a> {
    original: String,
    stable: &'a str,
    windows: bool,
}

fn package_placeholder(package_dir: &str) -> (&str, &str) {
    (package_dir, "/fixture/repo/packages/coding-agent")
}

fn path_placeholders<'a>(paths: &[(&str, &'a str)]) -> Vec<PathPlaceholder<'a>> {
    let mut variants = Vec::new();
    for (original, stable) in paths {
        if original.is_empty() {
            continue;
        }
        let forwards = original.replace('\\', "/");
        let windows = forwards.starts_with("//") || forwards.as_bytes().get(1..3) == Some(b":/");
        let forwards = if windows {
            forwards.to_ascii_lowercase()
        } else {
            forwards
        };
        let equivalent = if let Some(unc) = forwards.strip_prefix("//?/unc/") {
            Some(format!("//{unc}"))
        } else if let Some(path) = forwards.strip_prefix("//?/") {
            Some(path.to_owned())
        } else if forwards.as_bytes().get(1..3) == Some(b":/") {
            Some(format!("//?/{forwards}"))
        } else {
            forwards
                .strip_prefix("//")
                .filter(|path| !path.starts_with("./"))
                .map(|unc| format!("//?/unc/{unc}"))
        };
        for original in [Some(forwards), equivalent].into_iter().flatten() {
            variants.push(PathPlaceholder {
                original,
                stable,
                windows,
            });
        }
    }
    variants
}

fn replace_paths(text: &str, paths: &[PathPlaceholder<'_>]) -> Option<String> {
    if !text.contains(['/', '\\']) {
        return None;
    }
    let matching = text.replace('\\', "/");
    let windows = matching.to_ascii_lowercase();
    let mut offset = 0;
    let mut result = String::new();
    while let Some((start, path)) = paths
        .iter()
        .filter_map(|path| {
            let source = if path.windows { &windows } else { &matching };
            source[offset..]
                .find(&path.original)
                .map(|start| (offset + start, path))
        })
        .min_by_key(|(start, path)| (*start, std::cmp::Reverse(path.original.len())))
    {
        result.push_str(&text[offset..start]);
        result.push_str(path.stable);
        offset = start + path.original.len();
    }
    if offset == 0 {
        return None;
    }
    result.push_str(&text[offset..]);
    Some(result)
}

fn normalize(value: &mut Value, ids: &[(&str, &str)], paths: &[PathPlaceholder<'_>]) {
    match value {
        Value::Object(fields) => {
            let stderr = fields.get("type").and_then(Value::as_str) == Some("host.stderr");
            for (name, value) in fields {
                if matches!(
                    name.as_str(),
                    "timestamp"
                        | "expiresAt"
                        | "requestedAt"
                        | "created"
                        | "modified"
                        | "durationMs"
                ) && value.is_number()
                {
                    *value = json!(1);
                } else if name == "baseUrl" && value.is_string() {
                    *value = json!("http://127.0.0.1/fixture");
                } else if name == "environment" && value.is_string() {
                    *value = json!("<environment>\nDate: 2000-01-01 (UTC+00:00)\n</environment>");
                } else if name == "apiKey" && value.is_string() {
                    *value = json!("test-key");
                } else if name == "text" && stderr && value.is_string() {
                    *value = json!("<diagnostic>");
                } else {
                    normalize(value, ids, paths);
                }
            }
        }
        Value::Array(items) => {
            for value in items {
                normalize(value, ids, paths);
            }
        }
        Value::String(text) => {
            if let Some((_, stable)) = ids.iter().find(|(original, _)| text == original) {
                *text = (*stable).to_owned();
            } else if let Some(normalized) = replace_paths(text, paths) {
                *text = normalized;
            }
        }
        _ => {}
    }
}

fn structure(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    let shape =
                        if matches!(key.as_str(), "kind" | "phase" | "type") && value.is_string() {
                            value.clone()
                        } else {
                            structure(value)
                        };
                    (key.clone(), shape)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(structure).collect()),
        Value::Bool(_) => json!("boolean"),
        Value::Number(_) => json!("number"),
        Value::String(_) => json!("string"),
        Value::Null => json!("null"),
    }
}

fn check_recording(exchange: &[Value]) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures");
    let path = directory.join("serve-v2.jsonl");
    if Environment::of_process()
        .get("PIXY_RECORD_FIXTURES")
        .is_some_and(|value| value == "1")
    {
        let lines = exchange
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::create_dir_all(directory).expect("create the fixture directory");
        fs::write(path, format!("{lines}\n")).expect("write the live serve v2 fixture");
        return;
    }

    let recorded = fs::read_to_string(path).expect(
        "serve-v2.jsonl is missing; record it with PIXY_RECORD_FIXTURES=1 and PIXY_DESKTOP_PIXY",
    );
    let recorded: Vec<Value> = recorded
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let shapes = |lines: &[Value]| {
        lines
            .iter()
            .map(|line| structure(line).to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (recorded, live) = (shapes(&recorded), shapes(exchange));
    let missing = recorded.difference(&live).collect::<Vec<_>>();
    let unexpected = live.difference(&recorded).collect::<Vec<_>>();
    assert!(
        missing.is_empty() && unexpected.is_empty(),
        "serve v2 exchange shapes differ\nmissing: {missing:#?}\nunexpected: {unexpected:#?}"
    );
}

#[test]
fn recording_normalizes_embedded_paths_on_each_platform_and_exact_ids_only() {
    let ids = [("host-id", "s1")];
    let paths = path_placeholders(&[
        (r"\\?\C:\work\project", "/fixture/repo"),
        (r"C:\work\project\session.jsonl", "/fixture/session.jsonl"),
        (r"\\?\UNC\server\share", "/fixture/work"),
        (r"\\.\pipe\pixy-test", "/fixture/agent/serve.sock"),
        ("/home/test/project", "/fixture/unix"),
    ]);
    let mut line = json!({
        "session": "host-id",
        "text": [
            r"Load C:\work\project\session.jsonl now",
            r"Read c:/WORK\project and \\?\C:\work\project",
            r"List \\server\share and //SERVER/share and //?/UNC/server/share",
            r"Connect to \\.\pipe\pixy-test then //./pipe/pixy-test",
            "Read /home/test/project and keep host-id here",
        ],
    });
    normalize(&mut line, &ids, &paths);
    assert_eq!(
        line,
        json!({
            "session": "s1",
            "text": [
                "Load /fixture/session.jsonl now",
                "Read /fixture/repo and /fixture/repo",
                "List /fixture/work and /fixture/work and /fixture/work",
                "Connect to /fixture/agent/serve.sock then /fixture/agent/serve.sock",
                "Read /fixture/unix and keep host-id here",
            ],
        })
    );
}

#[test]
fn recording_normalizes_prompt_paths_from_the_configured_package_directory() {
    let package_dir = "/installed/elsewhere/coding-agent";
    let paths = path_placeholders(&[
        ("/test/repository", "/fixture/repo"),
        package_placeholder(package_dir),
    ]);
    let mut prompt = json!({"systemPrompt": format!(
        "Read {package_dir}/README.md and see {package_dir}/docs or {package_dir}/examples."
    )});
    normalize(&mut prompt, &[], &paths);
    assert_eq!(
        prompt,
        json!({"systemPrompt": "Read /fixture/repo/packages/coding-agent/README.md and see /fixture/repo/packages/coding-agent/docs or /fixture/repo/packages/coding-agent/examples."})
    );
}

#[test]
fn recording_structure_detects_renames_type_changes_and_event_changes() {
    let recorded = json!({"kind": "event", "session": "s1",
        "body": {"type": "extension_ui_request", "id": "q1"}});
    let mut live = json!({"kind": "event", "session": "s2",
        "body": {"type": "extension_ui_request", "id": "q2"}});
    assert_eq!(structure(&recorded), structure(&live));
    live["body"]["id"] = json!(1);
    assert_ne!(structure(&recorded), structure(&live));
    live["body"] = json!({"type": "extension_ui_request", "requestId": "q2"});
    assert_ne!(structure(&recorded), structure(&live));
    live["body"] = json!({"type": "extension_ui_resolved", "id": "q2"});
    assert_ne!(structure(&recorded), structure(&live));
}
