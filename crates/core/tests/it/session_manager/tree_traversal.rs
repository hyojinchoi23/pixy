use super::*;
use pixy_core::core::session_manager::SummaryMetadata;

fn respond(session: &mut SessionManager, text: &str) -> String {
    session.append_message(assistant(text, "test", 2)).unwrap()
}

fn usage() -> Value {
    json!({"input":10,"output":20,"cacheRead":30,"cacheWrite":40,"totalTokens":100,
        "cost":{"input":0.1,"output":0.2,"cacheRead":0.3,"cacheWrite":0.4,"total":1}})
}

fn summary_metadata() -> SummaryMetadata {
    SummaryMetadata {
        details: None,
        from_hook: Some(false),
        usage: Some(serde_json::from_value(usage()).unwrap()),
    }
}

fn by_type<'a>(entries: &'a [SessionEntry], kind: &str) -> &'a SessionEntry {
    entries.iter().find(|entry| entry["type"] == kind).unwrap()
}

#[test]
fn append_message_creates_entry_with_correct_parent_id_chain() {
    let mut session = memory();
    let id1 = push(&mut session, "first", 1);
    let id2 = respond(&mut session, "second");
    let id3 = push(&mut session, "third", 3);
    let entries = session.get_entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["id"], id1);
    assert!(entries[0]["parentId"].is_null());
    assert_eq!(entries[0]["type"], "message");
    assert_eq!(entries[1]["id"], id2);
    assert_eq!(entries[1]["parentId"], id1);
    assert_eq!(entries[2]["id"], id3);
    assert_eq!(entries[2]["parentId"], id2);
}

#[test]
fn append_thinking_level_change_integrates_into_tree() {
    let mut session = memory();
    let msg = push(&mut session, "hello", 1);
    let thinking = session.append_thinking_level_change("high").unwrap();
    respond(&mut session, "response");
    let entries = session.get_entries();
    assert_eq!(entries.len(), 3);
    let entry = by_type(&entries, "thinking_level_change");
    assert_eq!(entry["id"], thinking);
    assert_eq!(entry["parentId"], msg);
    assert_eq!(entries[2]["parentId"], thinking);
}

#[test]
fn append_model_change_integrates_into_tree() {
    let mut session = memory();
    let msg = push(&mut session, "hello", 1);
    let model = session.append_model_change("openai", "gpt-4").unwrap();
    respond(&mut session, "response");
    let entries = session.get_entries();
    let entry = by_type(&entries, "model_change");
    assert_eq!(entry["id"], model);
    assert_eq!(entry["parentId"], msg);
    assert_eq!(entry["provider"], "openai");
    assert_eq!(entry["modelId"], "gpt-4");
    assert_eq!(entries[2]["parentId"], model);
}

#[test]
fn append_compaction_integrates_into_tree() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let compaction = session
        .append_compaction("summary", Some(&id1), 1000, summary_metadata())
        .unwrap();
    push(&mut session, "3", 3);
    let entries = session.get_entries();
    let entry = by_type(&entries, "compaction");
    assert_eq!(entry["id"], compaction);
    assert_eq!(entry["parentId"], id2);
    assert_eq!(entry["summary"], "summary");
    assert_eq!(entry["firstKeptEntryId"], id1);
    assert_eq!(entry["tokensBefore"], 1000);
    assert_eq_usage(&entry["usage"]);
    assert_eq!(entries[3]["parentId"], compaction);
}

fn assert_eq_usage(actual: &Value) {
    let expected = usage();
    for key in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
        assert_eq!(actual[key].as_f64(), expected[key].as_f64());
    }
    for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
        assert_eq!(actual["cost"][key].as_f64(), expected["cost"][key].as_f64());
    }
    assert_eq!(
        actual.as_object().unwrap().len(),
        expected.as_object().unwrap().len()
    );
    assert_eq!(
        actual["cost"].as_object().unwrap().len(),
        expected["cost"].as_object().unwrap().len()
    );
}

#[test]
fn append_custom_entry_integrates_into_tree() {
    let mut session = memory();
    let msg = push(&mut session, "hello", 1);
    let custom = session
        .append_custom_entry("my_data", Some(json!({"key":"value"})))
        .unwrap();
    respond(&mut session, "response");
    let entries = session.get_entries();
    let entry = by_type(&entries, "custom");
    assert_eq!(entry["id"], custom);
    assert_eq!(entry["parentId"], msg);
    assert_eq!(entry["customType"], "my_data");
    assert_eq!(entry["data"], json!({"key":"value"}));
    assert_eq!(entries[2]["parentId"], custom);
}

#[test]
fn leaf_pointer_advances_after_each_append() {
    let mut session = memory();
    assert_eq!(session.get_leaf_id(), None);
    let id1 = push(&mut session, "1", 1);
    assert_eq!(session.get_leaf_id(), Some(id1.as_str()));
    let id2 = respond(&mut session, "2");
    assert_eq!(session.get_leaf_id(), Some(id2.as_str()));
    let id3 = session.append_thinking_level_change("high").unwrap();
    assert_eq!(session.get_leaf_id(), Some(id3.as_str()));
}

#[test]
fn get_path_returns_empty_array_for_empty_session() {
    assert!(memory().get_branch(None).is_empty());
}

#[test]
fn returns_single_entry_path() {
    let mut session = memory();
    let id = push(&mut session, "hello", 1);
    let path = session.get_branch(None);
    assert_eq!(path.len(), 1);
    assert_eq!(path[0]["id"], id);
}

#[test]
fn returns_full_path_from_root_to_leaf() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let id3 = session.append_thinking_level_change("high").unwrap();
    let id4 = push(&mut session, "3", 3);
    let path = session.get_branch(None);
    assert_eq!(path.len(), 4);
    assert_eq!(ids(&path), [id1, id2, id3, id4]);
}

#[test]
fn returns_path_from_specified_entry_to_root() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    push(&mut session, "3", 3);
    respond(&mut session, "4");
    let path = session.get_branch(Some(&id2));
    assert_eq!(path.len(), 2);
    assert_eq!(ids(&path), [id1, id2]);
}

#[test]
fn get_tree_returns_empty_array_for_empty_session() {
    assert!(memory().get_tree().is_empty());
}

#[test]
fn returns_single_root_for_linear_session() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    let tree = session.get_tree();
    assert_eq!(tree.len(), 1);
    let root = &tree[0];
    assert_eq!(root.entry["id"], id1);
    assert_eq!(root.children.len(), 1);
    let child = &root.children[0];
    assert_eq!(child.entry["id"], id2);
    assert_eq!(child.children.len(), 1);
    assert_eq!(child.children[0].entry["id"], id3);
    assert!(child.children[0].children.is_empty());
}

#[test]
fn returns_tree_with_branches_after_branch() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    session.branch(&id2).unwrap();
    let id4 = push(&mut session, "4-branch", 4);
    let tree = session.get_tree();
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].entry["id"], id1);
    assert_eq!(tree[0].children.len(), 1);
    let node = &tree[0].children[0];
    assert_eq!(node.entry["id"], id2);
    assert_eq!(node.children.len(), 2);
    let mut children: Vec<_> = node
        .children
        .iter()
        .map(|node| node.entry["id"].as_str().unwrap())
        .collect();
    children.sort_unstable();
    let mut expected = [id3, id4];
    expected.sort_unstable();
    assert_eq!(children, expected);
}

#[test]
fn handles_multiple_branches_at_same_point() {
    let mut session = memory();
    push(&mut session, "root", 1);
    let id = respond(&mut session, "response");
    let mut expected: Vec<_> = ["branch-A", "branch-B", "branch-C"]
        .into_iter()
        .map(|name| {
            session.branch(&id).unwrap();
            push(&mut session, name, 3)
        })
        .collect();
    let tree = session.get_tree();
    let node = &tree[0].children[0];
    assert_eq!(node.entry["id"], id);
    assert_eq!(node.children.len(), 3);
    let mut children: Vec<_> = node
        .children
        .iter()
        .map(|node| node.entry["id"].as_str().unwrap())
        .collect();
    children.sort_unstable();
    expected.sort_unstable();
    assert_eq!(children, expected);
}

#[test]
fn handles_deep_branching() {
    let mut session = memory();
    push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    respond(&mut session, "4");
    session.branch(&id2).unwrap();
    let id5 = push(&mut session, "5", 5);
    respond(&mut session, "6");
    session.branch(&id5).unwrap();
    push(&mut session, "7", 7);
    let tree = session.get_tree();
    let node2 = &tree[0].children[0];
    assert_eq!(node2.children.len(), 2);
    let node5 = node2
        .children
        .iter()
        .find(|node| node.entry["id"] == id5)
        .unwrap();
    assert_eq!(node5.children.len(), 2);
    let node3 = node2
        .children
        .iter()
        .find(|node| node.entry["id"] == id3)
        .unwrap();
    assert_eq!(node3.children.len(), 1);
}

#[test]
fn moves_leaf_pointer_to_specified_entry() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    assert_eq!(session.get_leaf_id(), Some(id3.as_str()));
    session.branch(&id1).unwrap();
    assert_eq!(session.get_leaf_id(), Some(id1.as_str()));
}

#[test]
fn branch_throws_for_non_existent_entry() {
    let mut session = memory();
    push(&mut session, "hello", 1);
    assert_eq!(
        session.branch("nonexistent").unwrap_err().to_string(),
        "Entry nonexistent not found"
    );
}

#[test]
fn new_appends_become_children_of_branch_point() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    respond(&mut session, "2");
    session.branch(&id1).unwrap();
    let id3 = push(&mut session, "branched", 3);
    let entries = session.get_entries();
    let entry = entries.iter().find(|entry| entry["id"] == id3).unwrap();
    assert_eq!(entry["parentId"], id1);
}

#[test]
fn inserts_branch_summary_with_the_source_and_destination_and_advances_leaf() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    let summary = session
        .branch_with_summary(Some(&id1), "Summary of abandoned work", summary_metadata())
        .unwrap();
    assert_eq!(session.get_leaf_id(), Some(summary.as_str()));
    let entries = session.get_entries();
    let entry = by_type(&entries, "branch_summary");
    assert_eq!(entry["parentId"], id1);
    assert_eq!(entry["fromId"], id3);
    assert_eq!(entry["summary"], "Summary of abandoned work");
    assert_eq_usage(&entry["usage"]);
}

#[test]
fn branch_with_summary_throws_for_non_existent_entry() {
    let mut session = memory();
    push(&mut session, "hello", 1);
    let error = session
        .branch_with_summary(Some("nonexistent"), "summary", SummaryMetadata::default())
        .unwrap_err();
    assert_eq!(error.to_string(), "Entry nonexistent not found");
}

#[test]
fn get_leaf_entry_returns_undefined_for_empty_session() {
    assert!(memory().get_leaf_entry().is_none());
}

#[test]
fn returns_current_leaf_entry() {
    let mut session = memory();
    push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    assert_eq!(session.get_leaf_entry().unwrap()["id"], id2);
}

#[test]
fn returns_undefined_for_non_existent_id() {
    assert!(memory().get_entry("nonexistent").is_none());
}

#[test]
fn returns_entry_by_id() {
    let mut session = memory();
    let id1 = push(&mut session, "first", 1);
    let id2 = respond(&mut session, "second");
    let first = session.get_entry(&id1).unwrap();
    assert_eq!(first["type"], "message");
    assert_eq!(first["message"]["content"], "first");
    let second = session.get_entry(&id2).unwrap();
    assert_eq!(second["message"]["content"][0]["text"], "second");
}

#[test]
fn returns_messages_from_current_branch_only() {
    let mut session = memory();
    push(&mut session, "msg1", 1);
    let id2 = respond(&mut session, "msg2");
    push(&mut session, "msg3", 3);
    session.branch(&id2).unwrap();
    respond(&mut session, "msg4-branch");
    let ctx = session.build_session_context();
    assert_eq!(ctx.messages.len(), 3);
    assert_eq!(ctx.messages[0]["content"], "msg1");
    assert_eq!(ctx.messages[1]["content"][0]["text"], "msg2");
    assert_eq!(ctx.messages[2]["content"][0]["text"], "msg4-branch");
}

#[test]
fn create_branched_session_throws_for_non_existent_entry() {
    let mut session = memory();
    push(&mut session, "hello", 1);
    assert_eq!(
        session
            .create_branched_session("nonexistent")
            .unwrap_err()
            .to_string(),
        "Entry nonexistent not found"
    );
}

#[test]
fn creates_new_session_with_path_to_specified_leaf_in_memory() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    let id3 = push(&mut session, "3", 3);
    respond(&mut session, "4");
    session.branch(&id3).unwrap();
    push(&mut session, "5", 5);
    assert_eq!(session.create_branched_session(&id2).unwrap(), None);
    let entries = session.get_entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["id"], id1);
    assert_eq!(entries[1]["id"], id2);
}

#[test]
fn extracts_correct_path_from_branched_tree() {
    let mut session = memory();
    let id1 = push(&mut session, "1", 1);
    let id2 = respond(&mut session, "2");
    push(&mut session, "3", 3);
    session.branch(&id2).unwrap();
    let id4 = push(&mut session, "4", 4);
    let id5 = respond(&mut session, "5");
    session.create_branched_session(&id5).unwrap();
    let entries = session.get_entries();
    assert_eq!(entries.len(), 4);
    assert_eq!(ids(&entries), [id1, id2, id4, id5]);
}

#[test]
fn does_not_duplicate_entries_when_forking_from_before_the_first_user_message() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let mut session = persisted(&env, Some(dir.path()));
    let model = session
        .append_model_change("anthropic", "claude-sonnet-4-5")
        .unwrap();
    push(&mut session, "first question", 1);
    respond(&mut session, "first answer");
    let file = session.create_branched_session(&model).unwrap().unwrap();
    assert!(!file.exists());
    push(&mut session, "new question", 3);
    assert!(file.exists());
    session
        .append_custom_entry("preset-state", Some(json!({"name":"plan"})))
        .unwrap();
    respond(&mut session, "new answer");
    assert_eq!(
        super::file_operations::file_roles(&file),
        ["session", "model_change", "user", "custom", "assistant"]
    );
}

#[test]
fn preserves_tool_and_summary_usage_across_a_file_backed_reload() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let mut session = persisted(&env, Some(dir.path()));
    let root = push(&mut session, "question", 1);
    respond(&mut session, "answer");
    session.append_message(AgentMessage::new(json!({
        "role":"toolResult","toolCallId":"call-1","toolName":"nested-model",
        "content":[{"type":"text","text":"result"}],"isError":false,"usage":usage(),"timestamp":3,
    }))).unwrap();
    session
        .append_compaction("summary", Some(&root), 100, summary_metadata())
        .unwrap();
    session
        .branch_with_summary(Some(&root), "branch summary", summary_metadata())
        .unwrap();
    let reopened = SessionManager::open(
        &env,
        session.get_session_file().unwrap(),
        Some(dir.path()),
        None,
    )
    .unwrap();
    let entries = reopened.get_entries();
    assert_eq_usage(&by_type(&entries, "compaction")["usage"]);
    assert_eq_usage(&by_type(&entries, "branch_summary")["usage"]);
    let tool = entries
        .iter()
        .find(|entry| entry["type"] == "message" && entry["message"]["role"] == "toolResult")
        .unwrap();
    assert_eq_usage(&tool["message"]["usage"]);
}

#[test]
fn writes_file_immediately_when_forking_at_a_user_message() {
    let dir = tempfile::tempdir().unwrap();
    let env = environment(dir.path(), dir.path());
    let mut session = persisted(&env, Some(dir.path()));
    let id = push(&mut session, "first question", 1);
    respond(&mut session, "first answer");
    let file = session.create_branched_session(&id).unwrap().unwrap();
    assert!(file.exists());
    respond(&mut session, "new answer");
    assert_eq!(
        super::file_operations::file_roles(&file),
        ["session", "user", "assistant"]
    );
}
