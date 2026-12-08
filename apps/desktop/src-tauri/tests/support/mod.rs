use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::Duration,
};

use pixy_desktop_lib::bridge::{Bridge, BridgeBatch, BridgeItem, ConnectionKind, Environment};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::time::timeout;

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

pub fn hello_back(stream: &mut TcpStream) {
    let body = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello back\"}}]}\n\n\
                data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n\
                data: [DONE]\n\n";
    stream_reply(stream, body, "", || {});
}

pub fn stream_reply(stream: &mut TcpStream, first: &str, rest: &str, between: impl FnOnce()) {
    if write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{first}",
        first.len() + rest.len()
    ).is_ok() {
        between();
        let _ = stream.write_all(rest.as_bytes());
    }
}

fn mock_llm(reply: impl Fn(&mut TcpStream) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let reply = std::sync::Arc::new(reply);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let reply = reply.clone();
            thread::spawn(move || {
                if read_request(&mut stream).is_some() {
                    reply(&mut stream);
                }
            });
        }
    });
    port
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

pub fn stop(pid: u32, force: bool) -> bool {
    let pid = pid.to_string();
    let status = if cfg!(windows) {
        Command::new("taskkill").args(["/PID", &pid, "/F"]).status()
    } else if force {
        Command::new("kill").args(["-9", &pid]).status()
    } else {
        Command::new("kill").arg(&pid).status()
    };
    status.is_ok_and(|status| status.success())
}

pub struct LaunchedServe(pub u32);

impl Drop for LaunchedServe {
    fn drop(&mut self) {
        if !stop(self.0, false) {
            eprintln!("pixy serve {} was not stopped", self.0);
        }
    }
}

pub struct Host {
    _root: TempDir,
    pub agent: PathBuf,
    pub work: String,
    environment: Environment,
}

pub fn host() -> Host {
    host_with_mock(hello_back, None)
}

pub fn host_with_mock(
    reply: impl Fn(&mut TcpStream) + Send + Sync + 'static,
    package_dir: Option<&Path>,
) -> Host {
    let pixy = Environment::of_process()
        .get("PIXY_DESKTOP_PIXY")
        .map(ToOwned::to_owned)
        .expect("set PIXY_DESKTOP_PIXY to a built pixy executable to run this test");
    let root = tempfile::tempdir().unwrap();
    let agent = root.path().join("agent");
    let work = root.path().join("work");
    write_models(&agent, mock_llm(reply));
    fs::create_dir_all(&work).unwrap();
    let mut vars = vec![
        ("PIXY_CODING_AGENT_DIR", agent.as_os_str().to_owned()),
        ("PIXY_DESKTOP_PIXY", pixy),
        ("HOME", root.path().as_os_str().to_owned()),
    ];
    if let Some(package_dir) = package_dir {
        vars.push(("PIXY_PACKAGE_DIR", package_dir.as_os_str().to_owned()));
    }
    let environment = Environment::new(vars);
    Host {
        _root: root,
        agent,
        work: work.to_string_lossy().into_owned(),
        environment,
    }
}

pub struct Batches {
    bridge: Arc<Bridge>,
    after: u64,
}

impl Batches {
    async fn next(&mut self) -> Arc<BridgeBatch> {
        let batch = self.bridge.next_batch(self.after).await.unwrap();
        self.after = batch.batch_id;
        batch
    }
}

pub fn open(host: &Host) -> (Arc<Bridge>, Batches) {
    let bridge = Arc::new(Bridge::new(host.environment.clone(), None));
    let batches = Batches {
        bridge: bridge.clone(),
        after: 0,
    };
    (bridge, batches)
}

pub async fn launch(bridge: &Bridge) -> LaunchedServe {
    let info = bridge.connect().await.unwrap().info;
    let serve = LaunchedServe(
        bridge
            .launched_pid()
            .await
            .expect("pixy serve was launched"),
    );
    assert!(info.started);
    assert_eq!(info.protocol, 2);
    serve
}

pub fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub fn fields(expected: &Value, pairs: &[(&str, &str)]) -> Map<String, Value> {
    let mut fields: Map<_, _> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Value::from(*value)))
        .collect();
    fields.insert("expected".into(), expected.clone());
    fields
}

pub fn event<'a>(item: &'a BridgeItem, session: &str) -> Option<(u64, &'a str)> {
    match item {
        BridgeItem::Event {
            session: owner,
            seq,
            body,
            ..
        } if owner == session => Some((*seq, body["type"].as_str().unwrap_or_default())),
        _ => None,
    }
}

pub fn closed(item: &BridgeItem) -> bool {
    matches!(
        item,
        BridgeItem::Connection {
            state: ConnectionKind::Closed,
            ..
        }
    )
}

pub async fn collect_until(
    batches: &mut Batches,
    items: &mut Vec<BridgeItem>,
    what: &str,
    mut done: impl FnMut(&BridgeItem) -> bool,
) {
    let wait = async {
        loop {
            let batch = batches.next().await;
            let found = batch.items.iter().any(&mut done);
            items.extend(batch.items.iter().cloned());
            if found {
                break;
            }
        }
    };
    timeout(Duration::from_secs(60), wait)
        .await
        .unwrap_or_else(|_| panic!("{what} did not arrive; received {items:?}"));
}

pub async fn collect_event(batches: &mut Batches, session: &str, kind: &str) -> Vec<BridgeItem> {
    let mut items = Vec::new();
    collect_until(batches, &mut items, kind, |item| {
        event(item, session).is_some_and(|(_, found)| found == kind)
    })
    .await;
    items
}

pub async fn session_file(bridge: &Bridge, session: &str, key: &Value) -> String {
    let state = bridge
        .session_request(session, "get_state", fields(key, &[]))
        .await
        .unwrap();
    assert_eq!(&state["key"], key);
    state["data"]["sessionFile"]
        .as_str()
        .unwrap_or_else(|| panic!("get_state carries no sessionFile: {state}"))
        .to_owned()
}

pub async fn running(bridge: &Bridge) -> Vec<String> {
    bridge
        .list_sessions()
        .await
        .unwrap()
        .iter()
        .filter(|summary| summary["state"] == "running")
        .map(|summary| summary["session"].as_str().unwrap().to_owned())
        .collect()
}
