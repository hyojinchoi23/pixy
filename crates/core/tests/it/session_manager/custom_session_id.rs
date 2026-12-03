use super::*;
use std::fs;

#[test]
fn uses_the_provided_id_instead_of_generating_one() {
    let mut session = memory();
    session.new_session(options("my-custom-id")).unwrap();
    assert_eq!(session.get_session_id(), "my-custom-id");
}

#[test]
fn uses_the_provided_id_when_creating_an_in_memory_session() {
    let session =
        SessionManager::in_memory(&project(), options("memory-session-id"), vec![]).unwrap();
    assert_eq!(session.get_session_id(), "memory-session-id");
    assert_eq!(session.get_header().unwrap()["id"], "memory-session-id");
    assert_eq!(session.get_session_file(), None);
}

#[test]
fn allows_alphanumeric_session_ids_with_interior_punctuation() {
    let mut session = memory();
    session.new_session(options("abc-123_def.456")).unwrap();
    assert_eq!(session.get_session_id(), "abc-123_def.456");
}

#[test]
fn rejects_invalid_custom_session_ids() {
    for id in [
        "", "-abc", "abc-", "_abc", "abc_", ".abc", "abc.", "abc/def", "abc\\def", "abc def",
    ] {
        let error = memory().new_session(options(id)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Session id must be non-empty, contain only alphanumeric characters")
        );
    }
}

#[test]
fn generates_a_uuidv7_id_when_no_id_is_provided() {
    let mut session = memory();
    session.new_session(NewSessionOptions::default()).unwrap();
    uuid_v7(session.get_session_id());
}

#[test]
fn generates_a_uuidv7_id_when_options_is_provided_without_id() {
    let mut session = memory();
    session
        .new_session(NewSessionOptions {
            parent_session: Some("parent.jsonl".into()),
            id: None,
        })
        .unwrap();
    uuid_v7(session.get_session_id());
}

#[test]
fn includes_the_custom_id_in_the_session_header() {
    let mut session = memory();
    session.new_session(options("header-test-id")).unwrap();
    assert_eq!(session.get_header().unwrap()["id"], "header-test-id");
}

#[test]
fn generates_a_uuidv7_id_when_constructed_without_an_explicit_id() {
    let session = memory();
    uuid_v7(session.get_session_id());
    assert_eq!(
        session.get_header().unwrap()["id"],
        session.get_session_id()
    );
}

fn assert_filename(file: &Path, id: &str) {
    let suffix = format!("Z_{id}.jsonl");
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(file.to_str().unwrap().contains(id));
    let date = name.strip_suffix(&suffix).unwrap();
    assert_eq!(date.len(), 23);
    for (index, byte) in date.bytes().enumerate() {
        match index {
            4 | 7 | 13 | 16 | 19 => assert_eq!(byte, b'-'),
            10 => assert_eq!(byte, b'T'),
            _ => assert!(byte.is_ascii_digit()),
        }
    }
}

#[test]
fn uses_the_provided_id_when_creating_a_persisted_session() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let session =
        SessionManager::create(&env, Some(dir.path()), options("created-session-id")).unwrap();
    assert_eq!(session.get_session_id(), "created-session-id");
    assert_eq!(session.get_header().unwrap()["id"], "created-session-id");
    let file = session.get_session_file().unwrap();
    assert_filename(file, "created-session-id");
    assert!(!file.exists());
}

#[test]
fn generates_a_uuidv7_id_when_creating_a_branched_session() {
    let mut session = memory();
    let first = session
        .append_message(AgentMessage::new(json!({
            "role":"user","content":[{"type":"text","text":"hello"}],"timestamp":1,
        })))
        .unwrap();
    session.create_branched_session(&first).unwrap();
    uuid_v7(session.get_session_id());
    assert_eq!(
        session.get_header().unwrap()["id"],
        session.get_session_id()
    );
}

fn header(cwd: &Path, id: &str) -> String {
    json!({"type":"session","version":3,"id":id,"timestamp":"2025-01-01T00:00:00.000Z","cwd":cwd})
        .to_string()
}

#[test]
fn generates_a_uuidv7_id_when_forking_from_another_session_file() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let source = dir.path().join("source.jsonl");
    let message = json!({
        "role":"assistant","content":[{"type":"text","text":"hello"}],"api":"openai-responses",
        "provider":"openai","model":"gpt-5.4","usage":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,
        "totalTokens":0,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},
        "stopReason":"stop","timestamp":1,
    });
    let row = entry("message", "entry-1", None, json!({"message":message}));
    fs::write(
        &source,
        format!("{}\n{row}\n", header(dir.path(), "legacy-session-id")),
    )
    .unwrap();
    let fork = SessionManager::fork_from(
        &env,
        &source,
        Some(dir.path()),
        NewSessionOptions::default(),
    )
    .unwrap();
    let header = fork.get_header().unwrap();
    uuid_v7(header["id"].as_str().unwrap());
    assert_eq!(header["parentSession"], json!(source));
}

#[test]
fn uses_the_provided_id_when_forking_from_another_session_file() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let source = dir.path().join("source.jsonl");
    fs::write(
        &source,
        format!("{}\n", header(dir.path(), "source-session-id")),
    )
    .unwrap();
    let fork = SessionManager::fork_from(
        &env,
        &source,
        Some(dir.path()),
        options("forked-session-id"),
    )
    .unwrap();
    let header = fork.get_header().unwrap();
    assert_eq!(header["id"], "forked-session-id");
    assert_eq!(header["parentSession"], json!(source));
    assert_filename(fork.get_session_file().unwrap(), "forked-session-id");
}

#[test]
fn copies_all_entries_unchanged_into_the_forked_session() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let source = dir.path().join("source.jsonl");
    let mut parent = None;
    let mut lines = vec![header(dir.path(), "source-id")];
    for index in 0..50 {
        let id = format!("e{index}");
        let message = user(&format!("message {index}"), 0);
        lines.push(
            entry(
                "message",
                &id,
                parent.as_deref(),
                json!({"message":message.into_value()}),
            )
            .to_string(),
        );
        parent = Some(id);
    }
    fs::write(&source, format!("{}\n", lines.join("\n"))).unwrap();
    let fork = SessionManager::fork_from(
        &env,
        &source,
        Some(&dir.path().join("sessions")),
        NewSessionOptions::default(),
    )
    .unwrap();
    let contents = fs::read_to_string(fork.get_session_file().unwrap()).unwrap();
    let written: Vec<_> = contents.trim_end().split('\n').collect();
    assert_eq!(written.len(), 51);
    let header: Value = serde_json::from_str(written[0]).unwrap();
    assert_eq!(header["parentSession"], json!(source));
    assert_eq!(written[1..], lines[1..]);
    assert_eq!(fork.get_entries().len(), 50);
}
