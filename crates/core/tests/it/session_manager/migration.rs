use super::*;
use pixy_core::core::session_manager::{
    SessionError, migrate_session_entries, parse_session_entries,
};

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
    migrate_session_entries(&mut entries).unwrap();
    assert_eq!(entries[0]["version"], 3);
    assert_eq!(entries[1]["id"].as_str().unwrap().len(), 8);
    assert!(entries[1]["parentId"].is_null());
    assert_eq!(entries[2]["id"].as_str().unwrap().len(), 8);
    assert_eq!(entries[2]["parentId"], entries[1]["id"]);
}

#[test]
fn opening_v1_files_persists_the_injected_entry_ids() {
    use pixy_core::core::session_environment::SessionIdKind;

    let dir = tempfile::tempdir().unwrap();
    let fixture = historical_entries()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for name in ["first.jsonl", "second.jsonl"] {
        let ids = parking_lot::Mutex::new(
            [
                "11111111-0000-4000-8000-000000000000",
                "22222222-0000-4000-8000-000000000000",
            ]
            .into_iter(),
        );
        let env = environment(dir.path(), dir.path()).with_session_id_provider(move |kind| {
            assert_eq!(kind, SessionIdKind::Entry);
            ids.lock().next().unwrap().parse().unwrap()
        });
        let path = dir.path().join(name);
        std::fs::write(&path, &fixture).unwrap();
        SessionManager::open(&env, &path, None, Some(dir.path())).unwrap();
        let entries = parse_session_entries(&std::fs::read_to_string(path).unwrap());
        assert_eq!(entries[1]["id"], "11111111");
        assert!(entries[1]["parentId"].is_null());
        assert_eq!(entries[2]["id"], "22222222");
        assert_eq!(entries[2]["parentId"], "11111111");
    }
}

#[test]
fn opening_v1_file_retries_a_colliding_full_entry_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("collision.jsonl");
    let fixture = three_v1_entries();
    std::fs::write(&path, &fixture).unwrap();
    let repeated = "11111111-0000-4000-8000-000000000000";
    let unique = "11111111-0000-4000-8000-000000000001";
    let ids = parking_lot::Mutex::new(std::iter::repeat_n(repeated, 203).chain([unique]));
    let env = environment(dir.path(), dir.path())
        .with_session_id_provider(move |_| ids.lock().next().unwrap().parse().unwrap());

    SessionManager::open(&env, &path, None, Some(dir.path())).unwrap();

    let entries = parse_session_entries(&std::fs::read_to_string(path).unwrap());
    assert_eq!(entries[0]["version"], 3);
    assert_eq!(entries[1]["id"], "11111111");
    assert_eq!(entries[2]["id"], repeated);
    assert_eq!(entries[2]["parentId"], entries[1]["id"]);
    assert_eq!(entries[3]["id"], unique);
    assert_eq!(entries[3]["parentId"], entries[2]["id"]);
}

#[test]
fn opening_v1_file_preserves_original_when_entry_ids_are_exhausted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exhausted.jsonl");
    let fixture = three_v1_entries();
    std::fs::write(&path, &fixture).unwrap();
    let repeated = "11111111-0000-4000-8000-000000000000".parse().unwrap();
    let env = environment(dir.path(), dir.path()).with_session_id_provider(move |_| repeated);

    let result = SessionManager::open(&env, &path, None, Some(dir.path()));

    assert_eq!(std::fs::read_to_string(path).unwrap(), fixture);
    assert!(matches!(result, Err(SessionError::EntryIdExhausted)));
}

fn three_v1_entries() -> String {
    let mut entries = historical_entries();
    entries.push(Arc::new(json!({
        "type": "message",
        "timestamp": "2025-01-01T00:00:03Z",
        "message": {"role": "user", "content": "next", "timestamp": 3}
    })));
    entries
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn should_be_idempotent_skip_already_migrated() {
    let mut entries = historical_entries();
    Arc::make_mut(&mut entries[0])["version"] = json!(2);
    Arc::make_mut(&mut entries[1])["id"] = json!("abc12345");
    Arc::make_mut(&mut entries[1])["parentId"] = Value::Null;
    Arc::make_mut(&mut entries[2])["id"] = json!("def67890");
    Arc::make_mut(&mut entries[2])["parentId"] = json!("abc12345");
    migrate_session_entries(&mut entries).unwrap();
    assert_eq!(entries[1]["id"], "abc12345");
    assert_eq!(entries[2]["id"], "def67890");
    assert_eq!(entries[2]["parentId"], "abc12345");
}
