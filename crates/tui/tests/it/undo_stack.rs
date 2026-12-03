use pixy_tui::undo_stack::UndoStack;

#[test]
fn pop_returns_snapshots_in_reverse_order_and_none_when_empty() {
    let mut stack = UndoStack::new();
    stack.push(&vec!["a".to_string()]);
    stack.push(&vec!["b".to_string()]);
    assert_eq!(stack.len(), 2);
    assert_eq!(stack.pop(), Some(vec!["b".to_string()]));
    assert_eq!(stack.pop(), Some(vec!["a".to_string()]));
    assert_eq!(stack.pop(), None);
}

#[test]
fn push_stores_a_detached_clone() {
    let mut stack = UndoStack::new();
    let mut state = vec![1, 2];
    stack.push(&state);
    state.push(3);
    assert_eq!(stack.pop(), Some(vec![1, 2]));
}

#[test]
fn clear_removes_all_snapshots() {
    let mut stack = UndoStack::new();
    stack.push(&1);
    stack.push(&2);
    stack.clear();
    assert_eq!(stack.len(), 0);
    assert!(stack.is_empty());
    assert_eq!(stack.pop(), None);
}
