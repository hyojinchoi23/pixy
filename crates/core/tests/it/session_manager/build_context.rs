use super::*;
use pixy_core::core::session_manager::{
    ContextLeaf, SessionContext, SessionModel, build_context_entries, build_session_context,
};

fn msg(id: &str, parent: Option<&str>, role: &str, text: &str) -> SessionEntry {
    let message = if role == "user" {
        user(text, 1)
    } else {
        assistant(text, "claude-test", 1)
    };
    entry(
        "message",
        id,
        parent,
        json!({"message": message.into_value()}),
    )
}

fn compaction(id: &str, parent: &str, summary: &str, first_kept: &str) -> SessionEntry {
    entry(
        "compaction",
        id,
        Some(parent),
        json!({
            "summary": summary, "firstKeptEntryId": first_kept, "tokensBefore": 1000,
        }),
    )
}

fn branch_summary(id: &str, parent: &str, summary: &str, from: &str) -> SessionEntry {
    entry(
        "branch_summary",
        id,
        Some(parent),
        json!({"summary": summary, "fromId": from}),
    )
}

fn custom(id: &str, parent: &str, kind: &str, data: Option<Value>) -> SessionEntry {
    let mut fields = json!({"customType": kind});
    if let Some(data) = data {
        fields["data"] = data;
    }
    entry("custom", id, Some(parent), fields)
}

fn context(entries: &[SessionEntry]) -> SessionContext {
    build_session_context(entries, ContextLeaf::Latest)
}

fn thinking(id: &str, parent: &str, level: &str) -> SessionEntry {
    entry(
        "thinking_level_change",
        id,
        Some(parent),
        json!({"thinkingLevel": level}),
    )
}

#[test]
fn empty_entries_returns_empty_context() {
    let ctx = context(&[]);
    assert!(ctx.messages.is_empty());
    assert_eq!(ctx.thinking_level, "off");
    assert_eq!(ctx.model, None);
}

#[test]
fn single_user_message() {
    let ctx = context(&[msg("1", None, "user", "hello")]);
    assert_eq!(ctx.messages.len(), 1);
    assert_eq!(ctx.messages[0]["role"], "user");
}

#[test]
fn simple_conversation() {
    let ctx = context(&[
        msg("1", None, "user", "hello"),
        msg("2", Some("1"), "assistant", "hi there"),
        msg("3", Some("2"), "user", "how are you"),
        msg("4", Some("3"), "assistant", "great"),
    ]);
    assert_eq!(ctx.messages.len(), 4);
    assert_eq!(
        roles(&ctx.messages),
        ["user", "assistant", "user", "assistant"]
    );
}

#[test]
fn tracks_thinking_level_changes() {
    let ctx = context(&[
        msg("1", None, "user", "hello"),
        thinking("2", "1", "high"),
        msg("3", Some("2"), "assistant", "thinking hard"),
    ]);
    assert_eq!(ctx.thinking_level, "high");
    assert_eq!(ctx.messages.len(), 2);
}

#[test]
fn tracks_model_from_assistant_message() {
    let ctx = context(&[
        msg("1", None, "user", "hello"),
        msg("2", Some("1"), "assistant", "hi"),
    ]);
    assert_eq!(
        ctx.model,
        Some(SessionModel {
            provider: "anthropic".into(),
            model_id: "claude-test".into()
        })
    );
}

#[test]
fn tracks_model_from_model_change_entry() {
    let ctx = context(&[
        msg("1", None, "user", "hello"),
        entry(
            "model_change",
            "2",
            Some("1"),
            json!({"provider": "openai", "modelId": "gpt-4"}),
        ),
        msg("3", Some("2"), "assistant", "hi"),
    ]);
    assert_eq!(
        ctx.model,
        Some(SessionModel {
            provider: "anthropic".into(),
            model_id: "claude-test".into()
        })
    );
}

#[test]
fn tracks_an_unknown_assistant_model_after_a_model_change() {
    let mut assistant = assistant("failed", "unknown", 1).into_value();
    assistant["api"] = json!("unknown");
    assistant["provider"] = json!("unknown");
    let ctx = context(&[
        entry(
            "model_change",
            "1",
            None,
            json!({"provider": "openai", "modelId": "gpt-4"}),
        ),
        entry("message", "2", Some("1"), json!({"message": assistant})),
    ]);
    assert_eq!(
        ctx.model,
        Some(SessionModel {
            provider: "unknown".into(),
            model_id: "unknown".into(),
        })
    );
}

#[test]
fn includes_summary_before_kept_messages() {
    let ctx = context(&[
        msg("1", None, "user", "first"),
        msg("2", Some("1"), "assistant", "response1"),
        msg("3", Some("2"), "user", "second"),
        msg("4", Some("3"), "assistant", "response2"),
        compaction("5", "4", "Summary of first two turns", "3"),
        msg("6", Some("5"), "user", "third"),
        msg("7", Some("6"), "assistant", "response3"),
    ]);
    assert_eq!(ctx.messages.len(), 5);
    assert!(
        ctx.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Summary of first two turns")
    );
    assert_eq!(ctx.messages[1]["content"], "second");
    assert_eq!(ctx.messages[2]["content"][0]["text"], "response2");
    assert_eq!(ctx.messages[3]["content"], "third");
    assert_eq!(ctx.messages[4]["content"][0]["text"], "response3");
}

#[test]
fn handles_compaction_keeping_from_first_message() {
    let ctx = context(&[
        msg("1", None, "user", "first"),
        msg("2", Some("1"), "assistant", "response"),
        compaction("3", "2", "Empty summary", "1"),
        msg("4", Some("3"), "user", "second"),
    ]);
    assert_eq!(ctx.messages.len(), 4);
    assert!(
        ctx.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Empty summary")
    );
}

#[test]
fn multiple_compactions_uses_latest() {
    let ctx = context(&[
        msg("1", None, "user", "a"),
        msg("2", Some("1"), "assistant", "b"),
        compaction("3", "2", "First summary", "1"),
        msg("4", Some("3"), "user", "c"),
        msg("5", Some("4"), "assistant", "d"),
        compaction("6", "5", "Second summary", "4"),
        msg("7", Some("6"), "user", "e"),
    ]);
    assert_eq!(ctx.messages.len(), 4);
    assert!(
        ctx.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Second summary")
    );
}

#[test]
fn build_context_entries_returns_compaction_aware_entries_including_custom_entries() {
    let entries = [
        msg("1", None, "user", "first"),
        custom("2", "1", "old-state", Some(json!({"hidden": true}))),
        msg("3", Some("2"), "assistant", "response1"),
        custom("4", "3", "kept-card", Some(json!({"title": "Kept"}))),
        msg("5", Some("4"), "user", "second"),
        compaction("6", "5", "Summary", "4"),
        custom("7", "6", "after-card", Some(json!({"title": "After"}))),
        msg("8", Some("7"), "assistant", "response2"),
    ];
    assert_eq!(
        ids(&build_context_entries(&entries, ContextLeaf::Latest)),
        ["6", "4", "5", "7", "8"]
    );
    assert_eq!(
        roles(&context(&entries).messages),
        ["compactionSummary", "user", "assistant"]
    );
}

#[test]
fn keeps_settings_from_the_full_path_after_compaction() {
    let ctx = context(&[
        msg("1", None, "user", "first"),
        thinking("2", "1", "high"),
        msg("3", Some("2"), "assistant", "response1"),
        msg("4", Some("3"), "user", "second"),
        compaction("5", "4", "Summary", "4"),
    ]);
    assert_eq!(ctx.thinking_level, "high");
    assert_eq!(roles(&ctx.messages), ["compactionSummary", "user"]);
}

#[test]
fn handles_more_entries_after_compaction_than_fit_in_the_call_stack() {
    let mut entries = vec![
        msg("1", None, "user", "first"),
        compaction("2", "1", "Summary", "1"),
    ];
    let mut parent_id = "2".to_owned();
    for index in 0..200_000 {
        let id = format!("c{index}");
        entries.push(custom(&id, &parent_id, "bulk", None));
        parent_id = id;
    }
    entries.push(msg("last", Some(&parent_id), "user", "last"));
    assert_eq!(
        build_context_entries(&entries, ContextLeaf::Latest).len(),
        200_003
    );
    assert_eq!(
        roles(&context(&entries).messages),
        ["compactionSummary", "user", "user"]
    );
}

#[test]
fn follows_path_to_specified_leaf() {
    let entries = [
        msg("1", None, "user", "start"),
        msg("2", Some("1"), "assistant", "response"),
        msg("3", Some("2"), "user", "branch A"),
        msg("4", Some("2"), "user", "branch B"),
    ];
    let ctx_a = build_session_context(&entries, ContextLeaf::Entry("3"));
    assert_eq!(ctx_a.messages.len(), 3);
    assert_eq!(ctx_a.messages[2]["content"], "branch A");
    let ctx_b = build_session_context(&entries, ContextLeaf::Entry("4"));
    assert_eq!(ctx_b.messages.len(), 3);
    assert_eq!(ctx_b.messages[2]["content"], "branch B");
}

#[test]
fn includes_branch_summary_in_path() {
    let entries = [
        msg("1", None, "user", "start"),
        msg("2", Some("1"), "assistant", "response"),
        msg("3", Some("2"), "user", "abandoned path"),
        branch_summary("4", "2", "Summary of abandoned work", "3"),
        msg("5", Some("4"), "user", "new direction"),
    ];
    let ctx = build_session_context(&entries, ContextLeaf::Entry("5"));
    assert_eq!(ctx.messages.len(), 4);
    assert!(
        ctx.messages[2]["summary"]
            .as_str()
            .unwrap()
            .contains("Summary of abandoned work")
    );
    assert_eq!(ctx.messages[3]["content"], "new direction");
}

#[test]
fn complex_tree_with_multiple_branches_and_compaction() {
    let entries = [
        msg("1", None, "user", "start"),
        msg("2", Some("1"), "assistant", "r1"),
        msg("3", Some("2"), "user", "q2"),
        msg("4", Some("3"), "assistant", "r2"),
        compaction("5", "4", "Compacted history", "3"),
        msg("6", Some("5"), "user", "q3"),
        msg("7", Some("6"), "assistant", "r3"),
        msg("8", Some("3"), "user", "wrong path"),
        msg("9", Some("8"), "assistant", "wrong response"),
        branch_summary("10", "3", "Tried wrong approach", "9"),
        msg("11", Some("10"), "user", "better approach"),
    ];
    let main = build_session_context(&entries, ContextLeaf::Entry("7"));
    assert_eq!(main.messages.len(), 5);
    assert!(
        main.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Compacted history")
    );
    assert_eq!(main.messages[1]["content"], "q2");
    assert_eq!(main.messages[2]["content"][0]["text"], "r2");
    assert_eq!(main.messages[3]["content"], "q3");
    assert_eq!(main.messages[4]["content"][0]["text"], "r3");

    let branch = build_session_context(&entries, ContextLeaf::Entry("11"));
    assert_eq!(branch.messages.len(), 5);
    assert_eq!(branch.messages[0]["content"], "start");
    assert_eq!(branch.messages[1]["content"][0]["text"], "r1");
    assert_eq!(branch.messages[2]["content"], "q2");
    assert!(
        branch.messages[3]["summary"]
            .as_str()
            .unwrap()
            .contains("Tried wrong approach")
    );
    assert_eq!(branch.messages[4]["content"], "better approach");
}

#[test]
fn uses_last_entry_when_leaf_id_not_found() {
    let entries = [
        msg("1", None, "user", "hello"),
        msg("2", Some("1"), "assistant", "hi"),
    ];
    assert_eq!(
        build_session_context(&entries, ContextLeaf::Entry("nonexistent"))
            .messages
            .len(),
        2
    );
}

#[test]
fn handles_orphaned_entries_gracefully() {
    let entries = [
        msg("1", None, "user", "hello"),
        msg("2", Some("missing"), "assistant", "orphan"),
    ];
    assert_eq!(
        build_session_context(&entries, ContextLeaf::Entry("2"))
            .messages
            .len(),
        1
    );
}
