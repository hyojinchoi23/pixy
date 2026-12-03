#[path = "session_manager/build_context.rs"]
mod build_context;
#[path = "session_manager/custom_session_id.rs"]
mod custom_session_id;
#[path = "session_manager/file_operations.rs"]
mod file_operations;
#[path = "session_manager/labels.rs"]
mod labels;
#[path = "session_manager/load_entries.rs"]
mod load_entries;
#[path = "session_manager/migration.rs"]
mod migration;
#[path = "session_manager/save_entry.rs"]
mod save_entry;
#[path = "session_manager/tree_traversal.rs"]
mod tree_traversal;

use pixy_core::core::{
    messages::AgentMessage,
    session_environment::SessionEnvironment,
    session_manager::{NewSessionOptions, SessionEntry, SessionManager, SessionStorage},
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

fn environment(cwd: &Path, home: &Path) -> SessionEnvironment {
    SessionEnvironment::new(cwd, home, |_| None)
}

fn project() -> SessionEnvironment {
    let cwd = if cfg!(windows) {
        Path::new(r"C:\project")
    } else {
        Path::new("/project")
    };
    environment(cwd, cwd)
}

fn memory() -> SessionManager {
    SessionManager::in_memory(&project(), NewSessionOptions::default(), vec![]).unwrap()
}

fn persisted(environment: &SessionEnvironment, directory: Option<&Path>) -> SessionManager {
    SessionManager::create(environment, directory, NewSessionOptions::default()).unwrap()
}

fn user(text: &str, timestamp: i64) -> AgentMessage {
    AgentMessage::new(json!({"role": "user", "content": text, "timestamp": timestamp}))
}

fn assistant(text: &str, model: &str, timestamp: i64) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "assistant", "content": [{"type": "text", "text": text}],
        "api": "anthropic-messages", "provider": "anthropic", "model": model,
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
        "stopReason": "stop", "timestamp": timestamp,
    }))
}

fn entry(kind: &str, id: &str, parent: Option<&str>, data: Value) -> SessionEntry {
    let mut entry = json!({
        "type": kind, "id": id, "parentId": parent, "timestamp": "2025-01-01T00:00:00Z",
    });
    entry
        .as_object_mut()
        .unwrap()
        .extend(data.as_object().unwrap().clone());
    Arc::new(entry)
}

fn ids(entries: &[SessionEntry]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect()
}

fn roles(messages: &[AgentMessage]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect()
}

fn uuid_v7(id: &str) {
    assert_eq!(id.len(), 36);
    assert!(
        id.bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f' | b'-'))
    );
    let parsed = uuid::Uuid::parse_str(id).unwrap();
    assert_eq!(parsed.hyphenated().to_string(), id);
    assert_eq!(parsed.get_version_num(), 7);
    assert_eq!(parsed.get_variant(), uuid::Variant::RFC4122);
}

fn options(id: &str) -> NewSessionOptions {
    NewSessionOptions {
        id: Some(id.into()),
        ..Default::default()
    }
}

fn push(session: &mut SessionManager, text: &str, timestamp: i64) -> String {
    session.append_message(user(text, timestamp)).unwrap()
}
