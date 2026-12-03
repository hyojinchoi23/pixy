use pixy_core::core::{
    session_environment::SessionEnvironment,
    session_export::{export_session_to_jsonl, serialize_session_branch},
    session_manager::{
        CURRENT_SESSION_VERSION, DefaultSessionStorage, NewSessionOptions, SessionSource,
        SessionStorageFactory,
    },
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::summary_support::{assistant_message, user_message};

#[test]
fn serializes_the_branch_with_a_fresh_header_parent_links_and_trailing_entries() {
    let dir = TempDir::new().unwrap();
    let environment = SessionEnvironment::new(dir.path(), dir.path(), |_| None);
    let mut session = DefaultSessionStorage
        .open_session(
            &environment,
            SessionSource::Memory {
                options: NewSessionOptions {
                    id: Some("export-id".into()),
                    ..Default::default()
                },
                entries: Vec::new(),
            },
        )
        .unwrap();
    session.append_message(user_message("hello")).unwrap();
    session.append_message(assistant_message("hi")).unwrap();

    let trailing = |parent: Option<&str>, timestamp: &str| {
        vec![json!({"type": "custom", "parentId": parent, "timestamp": timestamp})]
    };
    let text = serialize_session_branch(session.as_ref(), Some(&trailing));
    assert!(text.ends_with('\n'));
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["type"], "session");
    assert_eq!(lines[0]["version"], CURRENT_SESSION_VERSION);
    assert_eq!(lines[0]["id"], "export-id");
    assert_eq!(lines[1]["parentId"], Value::Null);
    assert_eq!(lines[2]["parentId"], lines[1]["id"]);
    assert_eq!(lines[3]["parentId"], lines[2]["id"]);
    assert_eq!(lines[3]["timestamp"], lines[0]["timestamp"]);

    let written = export_session_to_jsonl(
        session.as_ref(),
        Some(std::path::Path::new("out/session.jsonl")),
        &environment,
        None,
    )
    .unwrap();
    assert_eq!(written, dir.path().join("out").join("session.jsonl"));
    assert_eq!(std::fs::read_to_string(written).unwrap().lines().count(), 3);
}
