use super::*;
use pixy_core::core::session_manager::{migrate_session_entries, parse_session_entries};

fn historical_entries() -> Vec<SessionEntry> {
    parse_session_entries(concat!(
        "{\"type\":\"session\",\"id\":\"sess-1\",\"timestamp\":\"2025-01-01T00:00:00Z\",\"cwd\":\"/tmp\"}\n",
        "{\"type\":\"message\",\"timestamp\":\"2025-01-01T00:00:01Z\",\"message\":{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":1}}\n",
        "{\"type\":\"message\",\"timestamp\":\"2025-01-01T00:00:02Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}],\"api\":\"test\",\"provider\":\"test\",\"model\":\"test\",\"usage\":{\"input\":1,\"output\":1,\"cacheRead\":0,\"cacheWrite\":0},\"stopReason\":\"stop\",\"timestamp\":2}}\n",
    ))
}

#[test]
fn should_add_id_parent_id_to_v1_entries() {
    let mut entries = historical_entries();
    migrate_session_entries(&mut entries);
    assert_eq!(entries[0]["version"], 3);
    assert_eq!(entries[1]["id"].as_str().unwrap().len(), 8);
    assert!(entries[1]["parentId"].is_null());
    assert_eq!(entries[2]["id"].as_str().unwrap().len(), 8);
    assert_eq!(entries[2]["parentId"], entries[1]["id"]);
}

#[test]
fn should_be_idempotent_skip_already_migrated() {
    let mut entries = historical_entries();
    Arc::make_mut(&mut entries[0])["version"] = json!(2);
    Arc::make_mut(&mut entries[1])["id"] = json!("abc12345");
    Arc::make_mut(&mut entries[1])["parentId"] = Value::Null;
    Arc::make_mut(&mut entries[2])["id"] = json!("def67890");
    Arc::make_mut(&mut entries[2])["parentId"] = json!("abc12345");
    migrate_session_entries(&mut entries);
    assert_eq!(entries[1]["id"], "abc12345");
    assert_eq!(entries[2]["id"], "def67890");
    assert_eq!(entries[2]["parentId"], "abc12345");
}
