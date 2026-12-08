use std::path::Path;

use pixy_serve_client::{ConversationKey, Session, SessionState, StoredSession};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectInfo {
    pub agent_dir: String,
    pub endpoint: String,
    pub started: bool,
    pub protocol: u64,
}

#[derive(Debug, Serialize)]
pub struct ConnectReply {
    pub info: ConnectInfo,
    pub connection: super::BridgeItem,
}

pub fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn state(state: SessionState) -> &'static str {
    match state {
        SessionState::Running => "running",
        SessionState::Closed => "closed",
    }
}

pub fn valid_summary(entry: &Value) -> bool {
    entry["session"].is_string()
        && entry["cwd"].is_string()
        && entry["attached"].is_u64()
        && matches!(entry["state"].as_str(), Some("running" | "closed"))
        && ConversationKey::deserialize(&entry["key"]).is_ok()
        && entry["lastSeq"].is_u64()
        && (entry["isStreaming"].is_null() || entry["isStreaming"].is_boolean())
        && (entry["pendingUiRequestCount"].is_null() || entry["pendingUiRequestCount"].is_u64())
}

pub fn stored_session(stored: &StoredSession) -> Value {
    json!({
        "path": text(&stored.path),
        "id": stored.id,
        "cwd": text(&stored.cwd),
        "name": stored.name,
        "parentSessionPath": stored.parent_session_path.as_deref().map(text),
        "created": stored.created,
        "modified": stored.modified,
        "messageCount": stored.message_count,
        "firstMessage": stored.first_message,
    })
}

pub fn attach_info(session: &Session) -> Value {
    let info = session.attach_info();
    json!({
        "session": session.id(),
        "key": info.key,
        "sessionFile": info.session_file.as_deref().map(text),
        "title": info.title,
        "cwd": text(session.cwd()),
        "state": state(info.state),
        "firstSeq": info.first_seq,
        "lastSeq": info.last_seq,
        "isStreaming": info.is_streaming,
        "pendingUiRequestCount": info.pending_ui_request_count,
        "gap": info.gap,
    })
}

pub fn command_response(key: Value, data: Value) -> Value {
    Value::Object(Map::from_iter([("key".into(), key), ("data".into(), data)]))
}

pub fn snapshot_response(mut response: Value) -> Result<Value, super::BridgeError> {
    let outer_key = &response["key"];
    let data = &response["data"];
    if outer_key != &data["key"]
        || ConversationKey::deserialize(outer_key).is_err()
        || !data["snapshotSeq"].is_u64()
        || !data["messages"].is_array()
        || !data["pendingUiRequests"].is_array()
        || data.get("state").is_none()
        || data.get("queue").is_none()
    {
        return Err(super::BridgeError::new(
            super::ErrorKind::Protocol,
            "Invalid conversation snapshot.",
        ));
    }
    Ok(command_response(
        response["key"].take(),
        response["data"].take(),
    ))
}
