use super::*;
use pixy_core::core::session_manager::SummaryMetadata;

fn user_block(text: &str) -> AgentMessage {
    AgentMessage::new(json!({"role":"user","content":[{"type":"text","text":text}],"timestamp":1}))
}

fn from(entries: Vec<SessionEntry>, options: NewSessionOptions) -> SessionManager {
    SessionManager::in_memory(&project(), options, entries).unwrap()
}

fn stored(build: impl FnOnce(&mut SessionManager)) -> Vec<SessionEntry> {
    let mut source = memory();
    build(&mut source);
    source.get_entries()
}

fn hello() -> Vec<SessionEntry> {
    stored(|source| {
        source.append_message(user_block("hello")).unwrap();
    })
}

#[test]
fn adopts_entries_verbatim() {
    let entries = stored(|source| {
        source.append_message(user_block("hello")).unwrap();
        source
            .append_model_change("anthropic", "claude-opus-4-5")
            .unwrap();
        source.append_message(user_block("again")).unwrap();
    });
    let session = from(entries.clone(), NewSessionOptions::default());
    assert_eq!(session.get_entries(), entries);
}

#[test]
fn keeps_the_loaded_leaf_so_appends_continue_the_conversation() {
    let entries = stored(|source| {
        source.append_message(user_block("hello")).unwrap();
        source.append_message(user_block("again")).unwrap();
    });
    let mut session = from(entries.clone(), NewSessionOptions::default());
    let id = session.append_message(user_block("continued")).unwrap();
    assert_eq!(session.get_leaf_id(), Some(id.as_str()));
    assert_eq!(
        session.get_entry(&id).unwrap()["parentId"],
        entries.last().unwrap()["id"]
    );
}

#[test]
fn never_mints_an_id_that_collides_with_a_loaded_entry() {
    let entries = stored(|source| {
        for i in 0..50 {
            source
                .append_message(user_block(&format!("message {i}")))
                .unwrap();
        }
    });
    let mut session = from(entries.clone(), NewSessionOptions::default());
    let id = session.append_message(user_block("continued")).unwrap();
    assert!(!entries.iter().any(|entry| entry["id"] == id));
}

#[test]
fn rebuilds_the_branch_structure_rather_than_a_flat_chain() {
    let entries = stored(|source| {
        let first = source.append_message(user_block("hello")).unwrap();
        source.append_message(user_block("abandoned")).unwrap();
        source.branch(&first).unwrap();
        source.append_message(user_block("kept")).unwrap();
    });
    let roots = from(entries, NewSessionOptions::default()).get_tree();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].children.len(), 2);
}

#[test]
fn rebuilds_labels() {
    let first = hello();
    let id = first[0]["id"].as_str().unwrap();
    let mut source = from(first.clone(), NewSessionOptions::default());
    source.append_label_change(id, Some("checkpoint")).unwrap();
    let session = from(source.get_entries(), NewSessionOptions::default());
    assert_eq!(session.get_label(id), Some("checkpoint"));
}

#[test]
fn resolves_a_compaction_against_the_entry_it_was_written_against() {
    let mut source = memory();
    source.append_message(user_block("dropped")).unwrap();
    let kept = source.append_message(user_block("kept")).unwrap();
    source
        .append_compaction(
            "summary so far",
            Some(&kept),
            1000,
            SummaryMetadata::default(),
        )
        .unwrap();
    let session = from(source.get_entries(), NewSessionOptions::default());
    assert!(
        session
            .build_context_entries()
            .iter()
            .any(|entry| entry["id"] == kept)
    );
}

#[test]
fn creates_a_header_from_the_options_when_the_entries_carry_none() {
    let session = from(hello(), options("restored-session"));
    assert_eq!(session.get_session_id(), "restored-session");
    assert_eq!(session.get_header().unwrap()["id"], "restored-session");
    assert_eq!(session.get_header().unwrap()["cwd"], json!(project().cwd()));
}

#[test]
fn generates_a_session_id_when_the_options_carry_none() {
    let session = from(hello(), NewSessionOptions::default());
    uuid_v7(session.get_session_id());
    assert_eq!(
        session.get_header().unwrap()["id"],
        session.get_session_id()
    );
}

#[test]
fn stays_off_the_filesystem() {
    let mut session = from(hello(), NewSessionOptions::default());
    session.append_message(user_block("continued")).unwrap();
    assert_eq!(session.get_session_file(), None);
    assert!(!session.is_persisted());
}

#[test]
fn starts_an_empty_session_when_the_entries_are_empty() {
    let session = from(vec![], options("empty-session"));
    assert_eq!(session.get_session_id(), "empty-session");
    assert!(session.get_entries().is_empty());
    assert_eq!(session.get_leaf_id(), None);
}

#[test]
fn takes_the_session_identity_from_a_header_among_the_entries() {
    let mut entries = vec![Arc::new(json!({
        "type":"session","version":3,"id":"stored-session","timestamp":"2026-01-01T00:00:00Z","cwd":"/stored"
    }))];
    entries.extend(hello());
    let session = from(entries, options("ignored"));
    assert_eq!(session.get_session_id(), "stored-session");
    assert_eq!(session.get_header().unwrap()["cwd"], "/stored");
}

fn old_message() -> SessionEntry {
    Arc::new(json!({
        "type":"message","id":"abc12345","parentId":null,"timestamp":"2026-01-01T00:00:01Z",
        "message":{"role":"hookMessage","content":"from a hook","timestamp":1}
    }))
}

#[test]
fn migrates_entries_restored_with_an_older_header() {
    let entries = vec![
        Arc::new(json!({
            "type":"session","version":2,"id":"v2-session","timestamp":"2026-01-01T00:00:00Z","cwd":"/project"
        })),
        old_message(),
    ];
    let session = from(entries, NewSessionOptions::default());
    let restored = &session.get_entries()[0];
    assert_eq!(session.get_header().unwrap()["version"], 3);
    assert_eq!(restored["message"]["role"], "custom");
    assert_eq!(restored["id"], "abc12345");
}

#[test]
fn adopts_headerless_entries_as_current_version_without_migrating_them() {
    let session = from(vec![old_message()], NewSessionOptions::default());
    assert_eq!(session.get_entries()[0]["message"]["role"], "hookMessage");
}
