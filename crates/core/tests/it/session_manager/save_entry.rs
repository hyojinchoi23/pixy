use super::*;

#[test]
fn saves_custom_entries_and_includes_them_in_tree_traversal() {
    let mut session = memory();
    let first = push(&mut session, "hello", 1);
    let custom = session
        .append_custom_entry("my_data", Some(json!({"foo":"bar"})))
        .unwrap();
    let second = session.append_message(assistant("hi", "test", 2)).unwrap();
    let entries = session.get_entries();
    assert_eq!(entries.len(), 3);
    let entry = entries
        .iter()
        .find(|entry| entry["type"] == "custom")
        .unwrap();
    assert_eq!(entry["customType"], "my_data");
    assert_eq!(entry["data"], json!({"foo": "bar"}));
    assert_eq!(entry["id"], custom);
    assert_eq!(entry["parentId"], first);
    assert_eq!(ids(&session.get_branch(None)), [first, custom, second]);
    assert_eq!(session.build_session_context().messages.len(), 2);
}
