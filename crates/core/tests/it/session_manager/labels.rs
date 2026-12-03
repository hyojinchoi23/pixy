use super::*;

#[test]
fn sets_and_gets_labels() {
    let mut session = memory();
    let id = push(&mut session, "hello", 1);
    assert_eq!(session.get_label(&id), None);
    let label = session
        .append_label_change(&id, Some("checkpoint"))
        .unwrap();
    assert_eq!(session.get_label(&id), Some("checkpoint"));
    let entries = session.get_entries();
    let entry = entries
        .iter()
        .find(|entry| entry["type"] == "label")
        .unwrap();
    assert_eq!(entry["id"], label);
    assert_eq!(entry["targetId"], id);
    assert_eq!(entry["label"], "checkpoint");
}

#[test]
fn clears_labels_with_undefined() {
    let mut session = memory();
    let id = push(&mut session, "hello", 1);
    session
        .append_label_change(&id, Some("checkpoint"))
        .unwrap();
    assert_eq!(session.get_label(&id), Some("checkpoint"));
    session.append_label_change(&id, None).unwrap();
    assert_eq!(session.get_label(&id), None);
}

#[test]
fn last_label_wins() {
    let mut session = memory();
    let id = push(&mut session, "hello", 1);
    session.append_label_change(&id, Some("first")).unwrap();
    session.append_label_change(&id, Some("second")).unwrap();
    let latest = session.append_label_change(&id, Some("third")).unwrap();
    assert_eq!(session.get_label(&id), Some("third"));
    let entries = session.get_entries();
    let entry = entries.iter().find(|entry| entry["id"] == latest).unwrap();
    let tree = session.get_tree();
    let node = tree.iter().find(|node| node.entry["id"] == id).unwrap();
    assert_eq!(node.label_timestamp.as_deref(), entry["timestamp"].as_str());
}

#[test]
fn labels_are_included_in_tree_nodes() {
    let mut session = memory();
    let first = push(&mut session, "hello", 1);
    let second = session.append_message(assistant("hi", "test", 2)).unwrap();
    let first_label = session.append_label_change(&first, Some("start")).unwrap();
    let second_label = session
        .append_label_change(&second, Some("response"))
        .unwrap();
    let entries = session.get_entries();
    let first_entry = entries
        .iter()
        .find(|entry| entry["id"] == first_label)
        .unwrap();
    let second_entry = entries
        .iter()
        .find(|entry| entry["id"] == second_label)
        .unwrap();
    let tree = session.get_tree();
    let first_node = tree.iter().find(|node| node.entry["id"] == first).unwrap();
    assert_eq!(first_node.label.as_deref(), Some("start"));
    assert_eq!(
        first_node.label_timestamp.as_deref(),
        first_entry["timestamp"].as_str()
    );
    let second_node = first_node
        .children
        .iter()
        .find(|node| node.entry["id"] == second)
        .unwrap();
    assert_eq!(second_node.label.as_deref(), Some("response"));
    assert_eq!(
        second_node.label_timestamp.as_deref(),
        second_entry["timestamp"].as_str()
    );
}

#[test]
fn labels_are_preserved_in_create_branched_session() {
    let mut session = memory();
    let first = push(&mut session, "hello", 1);
    let second = session.append_message(assistant("hi", "test", 2)).unwrap();
    let first_label = session
        .append_label_change(&first, Some("important"))
        .unwrap();
    let second_label = session
        .append_label_change(&second, Some("also-important"))
        .unwrap();
    let entries = session.get_entries();
    let first_entry = entries
        .iter()
        .find(|entry| entry["id"] == first_label)
        .unwrap();
    let second_entry = entries
        .iter()
        .find(|entry| entry["id"] == second_label)
        .unwrap();

    session.create_branched_session(&second).unwrap();
    assert_eq!(session.get_label(&first), Some("important"));
    assert_eq!(session.get_label(&second), Some("also-important"));
    assert_eq!(
        session
            .get_entries()
            .iter()
            .filter(|entry| entry["type"] == "label")
            .count(),
        2
    );
    let tree = session.get_tree();
    let first_node = tree.iter().find(|node| node.entry["id"] == first).unwrap();
    let second_node = first_node
        .children
        .iter()
        .find(|node| node.entry["id"] == second)
        .unwrap();
    assert_eq!(
        first_node.label_timestamp.as_deref(),
        first_entry["timestamp"].as_str()
    );
    assert_eq!(
        second_node.label_timestamp.as_deref(),
        second_entry["timestamp"].as_str()
    );
}

#[test]
fn rewires_children_of_removed_labels_when_forking() {
    let mut session = memory();
    let first = push(&mut session, "hello", 1);
    session
        .append_label_change(&first, Some("checkpoint"))
        .unwrap();
    let model = session
        .append_model_change("anthropic", "claude-test")
        .unwrap();
    let second = push(&mut session, "followup", 2);
    session.create_branched_session(&second).unwrap();
    assert_eq!(session.get_entry(&model).unwrap()["parentId"], first);
}

#[test]
fn labels_not_on_path_are_not_preserved_in_create_branched_session() {
    let mut session = memory();
    let first = push(&mut session, "hello", 1);
    let second = session.append_message(assistant("hi", "test", 2)).unwrap();
    let third = push(&mut session, "followup", 3);
    session.append_label_change(&first, Some("first")).unwrap();
    session
        .append_label_change(&second, Some("second"))
        .unwrap();
    session.append_label_change(&third, Some("third")).unwrap();
    session.create_branched_session(&second).unwrap();
    assert_eq!(session.get_label(&first), Some("first"));
    assert_eq!(session.get_label(&second), Some("second"));
    assert_eq!(session.get_label(&third), None);
}

#[test]
fn labels_are_not_included_in_build_session_context() {
    let mut session = memory();
    let id = push(&mut session, "hello", 1);
    session
        .append_label_change(&id, Some("checkpoint"))
        .unwrap();
    let ctx = session.build_session_context();
    assert_eq!(ctx.messages.len(), 1);
    assert_eq!(ctx.messages[0]["role"], "user");
}

#[test]
fn throws_when_labeling_non_existent_entry() {
    let error = memory()
        .append_label_change("non-existent", Some("label"))
        .unwrap_err();
    assert_eq!(error.to_string(), "Entry non-existent not found");
}
