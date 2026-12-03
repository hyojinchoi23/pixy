use std::{path::Path, sync::Arc};

use pixy_core::core::{
    compaction::{
        CompactionSettings, DEFAULT_COMPACTION_SETTINGS, estimate_projected_context_tokens,
        prepare_compaction,
    },
    messages::AgentMessage,
    session_environment::SessionEnvironment,
    session_manager::{NewSessionOptions, SessionManager, SessionStorage, SummaryMetadata},
};
use serde_json::{Value, json};

use crate::summary_support::{assistant_json, mock_usage};

fn memory() -> SessionManager {
    let cwd = Path::new("/project");
    let environment = SessionEnvironment::new(cwd, cwd, |_| None);
    SessionManager::in_memory(&environment, NewSessionOptions::default(), vec![]).unwrap()
}

fn assistant(text: &str) -> AgentMessage {
    AgentMessage::new(assistant_json(
        text,
        json!({
            "input": 10, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 11,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        }),
    ))
}

fn assistant_with_usage(text: &str, input: i64, output: i64, total: i64) -> AgentMessage {
    let mut message = assistant_json(text, mock_usage(0, 0, 0, 0));
    message["usage"]["input"] = json!(input);
    message["usage"]["output"] = json!(output);
    message["usage"]["totalTokens"] = json!(total);
    AgentMessage::new(message)
}

fn user(text: &str) -> AgentMessage {
    AgentMessage::new(json!({"role": "user", "content": text, "timestamp": 1}))
}

fn text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        content => content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .map(|part| part["text"].as_str().unwrap_or_default())
            .collect(),
    }
}

fn roles(session: &dyn SessionStorage) -> Vec<String> {
    session
        .build_session_projection()
        .messages
        .iter()
        .map(|message| message["role"].as_str().unwrap().to_owned())
        .collect()
}

fn summaries_or_text(session: &dyn SessionStorage) -> Vec<String> {
    session
        .build_session_projection()
        .messages
        .iter()
        .map(|message| match message["summary"].as_str() {
            Some(summary) => summary.to_owned(),
            None => text(message),
        })
        .collect()
}

fn settings(keep_recent_tokens: i64) -> CompactionSettings {
    CompactionSettings {
        keep_recent_tokens,
        ..DEFAULT_COMPACTION_SETTINGS
    }
}

fn compaction(
    session: &mut SessionManager,
    summary: &str,
    first_kept: Option<&str>,
    before: u64,
) -> String {
    session
        .append_compaction(summary, first_kept, before, SummaryMetadata::default())
        .unwrap()
}

#[test]
fn omits_a_target_only_from_model_projection() {
    let mut session = memory();
    session.append_message(user("request")).unwrap();
    let assistant_id = session.append_message(assistant("partial")).unwrap();
    let result = json!({
        "role": "toolResult", "toolCallId": "call-1", "toolName": "read",
        "content": [{"type": "text", "text": "raw output"}], "details": {"path": "large.txt"},
        "isError": true, "timestamp": 1,
    });
    let result_id = session
        .append_message(AgentMessage::new(result.clone()))
        .unwrap();
    session
        .append_context_edit(&assistant_id, Value::Null)
        .unwrap();
    session
        .append_context_edit(&result_id, Value::Null)
        .unwrap();

    let messages = session
        .get_branch(None)
        .iter()
        .filter(|entry| entry["type"] == "message")
        .count();
    assert_eq!(messages, 3);
    assert_eq!(roles(&session), vec!["user"]);
    assert_eq!(session.get_entry(&result_id).unwrap()["message"], result);
}

#[test]
fn replaces_only_content_and_lets_the_latest_edit_win() {
    let mut session = memory();
    let target_id = session.append_message(assistant("original")).unwrap();
    session
        .append_context_edit(
            &target_id,
            json!({"content": [{"type": "text", "text": "first"}]}),
        )
        .unwrap();
    session
        .append_context_edit(&target_id, Value::Null)
        .unwrap();
    session
        .append_context_edit(
            &target_id,
            json!({"content": [{"type": "text", "text": "restored"}]}),
        )
        .unwrap();

    let projected = session.build_session_projection().messages[0].clone();
    assert_eq!(projected["role"], "assistant");
    assert_eq!(text(&projected), "restored");
    assert_eq!(projected["usage"]["totalTokens"], 11);
    assert_eq!(
        text(&session.get_entry(&target_id).unwrap()["message"]),
        "original"
    );
}

#[test]
fn normalizes_string_replacements_for_array_only_assistant_and_tool_result_roles() {
    let mut session = memory();
    let assistant_id = session.append_message(assistant("original")).unwrap();
    let result_id = session
        .append_message(AgentMessage::new(json!({
            "role": "toolResult", "toolCallId": "call-1", "toolName": "read",
            "content": [{"type": "text", "text": "original result"}], "isError": false, "timestamp": 1,
        })))
        .unwrap();
    let assistant_edit_id = session
        .append_context_edit(&assistant_id, json!({"content": "assistant replacement"}))
        .unwrap();
    let result_edit_id = session
        .append_context_edit(&result_id, json!({"content": "result replacement"}))
        .unwrap();

    assert_eq!(
        session.get_entry(&assistant_edit_id).unwrap()["replacement"],
        json!({"content": [{"type": "text", "text": "assistant replacement"}]})
    );
    assert_eq!(
        session.get_entry(&result_edit_id).unwrap()["replacement"],
        json!({"content": [{"type": "text", "text": "result replacement"}]})
    );
    let projected = session.build_session_projection().messages;
    assert_eq!(projected[0]["role"], "assistant");
    assert_eq!(
        projected[0]["content"],
        json!([{"type": "text", "text": "assistant replacement"}])
    );
    assert_eq!(projected[1]["role"], "toolResult");
    assert_eq!(
        projected[1]["content"],
        json!([{"type": "text", "text": "result replacement"}])
    );
}

#[test]
fn normalizes_imported_string_replacements_while_projecting_array_only_roles() {
    let cwd = Path::new("/project");
    let environment = SessionEnvironment::new(cwd, cwd, |_| None);
    let entries = vec![
        Arc::new(json!({
            "type": "message", "id": "a1", "parentId": null, "timestamp": "2025-01-01T00:00:00.000Z",
            "message": assistant("original").into_value(),
        })),
        Arc::new(json!({
            "type": "context_edit", "id": "e1", "parentId": "a1", "timestamp": "2025-01-01T00:00:01.000Z",
            "targetId": "a1", "replacement": {"content": "imported replacement"},
        })),
    ];
    let session =
        SessionManager::in_memory(&environment, NewSessionOptions::default(), entries).unwrap();
    assert_eq!(
        session.build_session_projection().messages[0]["content"],
        json!([{"type": "text", "text": "imported replacement"}])
    );
}

#[test]
fn keeps_edits_branch_relative() {
    let mut session = memory();
    let target_id = session.append_message(user("original")).unwrap();
    session
        .append_context_edit(&target_id, json!({"content": "edited"}))
        .unwrap();
    assert_eq!(
        text(&session.build_session_projection().messages[0]),
        "edited"
    );

    session.branch(&target_id).unwrap();
    assert_eq!(
        text(&session.build_session_projection().messages[0]),
        "original"
    );
}

#[test]
fn uses_a_self_referencing_compaction_to_retain_no_preceding_entries() {
    let mut session = memory();
    session.append_message(user("discarded")).unwrap();
    let compaction_id = compaction(&mut session, "exact handoff", None, 100);
    session.append_message(user("after")).unwrap();

    let entry = session.get_entry(&compaction_id).unwrap();
    assert_eq!(entry["type"], "compaction");
    assert_eq!(entry["firstKeptEntryId"], json!(compaction_id));
    assert_eq!(roles(&session), vec!["compactionSummary", "user"]);
    assert_eq!(summaries_or_text(&session), vec!["exact handoff", "after"]);
}

#[test]
fn applies_post_compaction_edits_to_retained_pre_compaction_entries() {
    let mut session = memory();
    session.append_message(user("summarized")).unwrap();
    let retained_id = session.append_message(user("original retained")).unwrap();
    compaction(&mut session, "summary", Some(&retained_id), 100);
    session
        .append_context_edit(&retained_id, json!({"content": "edited retained"}))
        .unwrap();
    assert_eq!(
        summaries_or_text(&session),
        vec!["summary", "edited retained"]
    );
}

#[test]
fn uses_only_the_newest_summary_when_a_repeated_compaction_retains_entries_before_the_older_compaction()
 {
    let mut session = memory();
    session.append_message(user("summarized first")).unwrap();
    let retained_id = session.append_message(user("retained")).unwrap();
    compaction(&mut session, "first summary", Some(&retained_id), 100);
    session
        .append_message(assistant("after first compaction"))
        .unwrap();
    compaction(&mut session, "second summary", Some(&retained_id), 80);
    session
        .append_message(user(&"new tail ".repeat(100)))
        .unwrap();

    let summaries: Vec<String> = session
        .build_session_projection()
        .messages
        .iter()
        .filter_map(|message| message["summary"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(summaries, vec!["second summary"]);
    let preparation = prepare_compaction(&session.get_branch(None), settings(1)).unwrap();
    assert_eq!(
        preparation.previous_summary.as_deref(),
        Some("second summary")
    );
}

#[test]
fn supports_repeated_retain_none_compactions() {
    let mut session = memory();
    session.append_message(user("discarded")).unwrap();
    compaction(&mut session, "first handoff", None, 100);
    session.append_message(user("also discarded")).unwrap();
    let second_id = compaction(&mut session, "second handoff", None, 50);

    assert_eq!(
        session.get_entry(&second_id).unwrap()["firstKeptEntryId"],
        json!(second_id)
    );
    let summaries: Vec<String> = session
        .build_session_projection()
        .messages
        .iter()
        .map(|message| message["summary"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(summaries, vec!["second handoff"]);
}

#[test]
fn does_not_trust_pre_edit_assistant_usage_for_projected_context_estimates() {
    let mut session = memory();
    let large_user_id = session
        .append_message(user(&"discarded input ".repeat(2_000)))
        .unwrap();
    let assistant_id = session
        .append_message(assistant_with_usage("small answer", 10_000, 1, 10_001))
        .unwrap();
    session
        .append_context_edit(&large_user_id, Value::Null)
        .unwrap();

    let edited = estimate_projected_context_tokens(
        &session.build_session_projection(),
        &session.get_branch(None),
    );
    assert_eq!(edited.usage_tokens, 0);
    assert!(edited.tokens < 100);

    session
        .append_context_edit(&assistant_id, Value::Null)
        .unwrap();
    assert_eq!(
        estimate_projected_context_tokens(
            &session.build_session_projection(),
            &session.get_branch(None)
        )
        .tokens,
        0
    );
}

#[test]
fn uses_assistant_usage_captured_after_the_latest_context_edit() {
    let mut session = memory();
    let user_id = session.append_message(user("original")).unwrap();
    session
        .append_context_edit(&user_id, json!({"content": "edited"}))
        .unwrap();
    session
        .append_message(assistant_with_usage("answer", 4_000, 100, 4_100))
        .unwrap();
    session.append_message(user("next")).unwrap();

    let estimate = estimate_projected_context_tokens(
        &session.build_session_projection(),
        &session.get_branch(None),
    );
    assert_eq!(estimate.usage_tokens, 4_100);
    assert_eq!(estimate.trailing_tokens, 1);
    assert_eq!(estimate.tokens, 4_101);
}

#[test]
fn does_not_reuse_post_edit_assistant_usage_after_a_later_compaction() {
    let mut session = memory();
    let user_id = session.append_message(user("small input")).unwrap();
    session
        .append_context_edit(&user_id, json!({"content": "edited input"}))
        .unwrap();
    session
        .append_message(assistant_with_usage("answer", 50_000, 1, 50_001))
        .unwrap();
    compaction(&mut session, "small summary", Some(&user_id), 50_001);

    let estimate = estimate_projected_context_tokens(
        &session.build_session_projection(),
        &session.get_branch(None),
    );
    assert_eq!(estimate.usage_tokens, 0);
    assert!(estimate.tokens < 100);
}

#[test]
fn includes_effective_system_and_tool_context_in_edited_estimates() {
    let mut session = memory();
    session
        .append_message(AgentMessage::new(json!({
            "role": "system",
            "content": "system prompt ".repeat(3_000),
            "toolsAdded": [{
                "name": "example",
                "description": "tool declaration ".repeat(100),
                "parameters": {"type": "object", "properties": {}},
            }],
            "timestamp": 1,
        })))
        .unwrap();
    let user_id = session.append_message(user("ask")).unwrap();
    session.append_message(assistant("done")).unwrap();
    session
        .append_context_edit(&user_id, json!({"content": "ask"}))
        .unwrap();

    assert!(
        estimate_projected_context_tokens(
            &session.build_session_projection(),
            &session.get_branch(None)
        )
        .tokens
            > 10_000
    );
}

#[test]
fn does_not_advance_past_a_boundary_replacement_of_the_candidate_input() {
    let mut session = memory();
    session.append_message(user("old request")).unwrap();
    session.append_message(assistant("old answer")).unwrap();
    let replaced_user_id = session.append_message(user("original input")).unwrap();
    let assistant_id = session
        .append_message(assistant("answered original input"))
        .unwrap();
    session
        .append_context_edit(
            &replaced_user_id,
            json!({"content": "NEW-INSTRUCTION ".repeat(100)}),
        )
        .unwrap();
    session
        .append_context_edit(&assistant_id, Value::Null)
        .unwrap();
    session
        .append_custom_entry("bookkeeping", Some(json!({"source": "test"})))
        .unwrap();

    let preparation = prepare_compaction(&session.get_branch(None), settings(1)).unwrap();
    assert_eq!(preparation.first_kept_entry_id, replaced_user_id);
    let summarized: Vec<Value> = preparation
        .messages_to_summarize
        .iter()
        .chain(&preparation.turn_prefix_messages)
        .map(|message| (**message).clone())
        .collect();
    assert!(
        !serde_json::to_string(&summarized)
            .unwrap()
            .contains("NEW-INSTRUCTION")
    );
}

#[test]
fn does_not_let_metadata_move_the_cut_past_unsent_boundary_input() {
    let mut session = memory();
    session.append_message(user("old request")).unwrap();
    session.append_message(assistant("old answer")).unwrap();
    let instruction_id = session
        .append_custom_message_entry(
            "next-work",
            json!("UNSENT-INSTRUCTION ".repeat(100)),
            false,
            None,
        )
        .unwrap();
    session
        .append_custom_entry("bookkeeping", Some(json!({"source": "test"})))
        .unwrap();

    let preparation = prepare_compaction(&session.get_branch(None), settings(1)).unwrap();
    assert_eq!(preparation.first_kept_entry_id, instruction_id);
    let summarized: Vec<Value> = preparation
        .messages_to_summarize
        .iter()
        .chain(&preparation.turn_prefix_messages)
        .map(|message| (**message).clone())
        .collect();
    assert!(
        !serde_json::to_string(&summarized)
            .unwrap()
            .contains("UNSENT-INSTRUCTION")
    );
}

#[test]
fn does_not_treat_an_omitted_custom_message_as_a_recovery_attempt() {
    let mut session = memory();
    session
        .append_message(user(&"unanswered input ".repeat(100)))
        .unwrap();
    let custom_id = session
        .append_custom_message_entry("temporary", json!("temporary context"), false, None)
        .unwrap();
    session
        .append_context_edit(&custom_id, Value::Null)
        .unwrap();

    assert!(prepare_compaction(&session.get_branch(None), settings(1)).is_none());
}

#[test]
fn advances_past_input_for_an_omitted_assistant_recovery_suffix_with_metadata() {
    let mut session = memory();
    let user_id = session
        .append_message(user(&"recovery input ".repeat(100)))
        .unwrap();
    let attempt_id = session.append_message(assistant("failed attempt")).unwrap();
    session
        .append_context_edit(&attempt_id, Value::Null)
        .unwrap();
    session
        .append_custom_entry("bookkeeping", Some(json!({"source": "test"})))
        .unwrap();

    let preparation = prepare_compaction(&session.get_branch(None), settings(1)).unwrap();
    assert_eq!(preparation.first_kept_entry_id, attempt_id);
    assert_eq!(preparation.turn_prefix_messages.len(), 1);
    assert_eq!(preparation.turn_prefix_messages[0]["role"], "user");
    assert!(
        preparation.turn_prefix_messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("recovery input")
    );
    assert!(!preparation.messages_to_summarize.iter().any(|message| {
        message["role"] == "user"
            && message["content"]
                .as_str()
                .is_some_and(|content| content.contains("recovery input"))
    }));
    assert_ne!(user_id, attempt_id);
}

#[test]
fn prepares_compaction_from_edited_model_content() {
    let mut session = memory();
    let omitted_id = session
        .append_message(user(&"OMIT-ME ".repeat(100)))
        .unwrap();
    session
        .append_message(assistant(&"old answer ".repeat(100)))
        .unwrap();
    session
        .append_context_edit(&omitted_id, Value::Null)
        .unwrap();
    session.append_message(user("keep")).unwrap();
    session.append_message(assistant("suffix")).unwrap();

    let preparation = prepare_compaction(&session.get_branch(None), settings(1)).unwrap();
    let summarized: Vec<Value> = preparation
        .messages_to_summarize
        .iter()
        .chain(&preparation.turn_prefix_messages)
        .map(|message| (**message).clone())
        .collect();
    assert!(
        !serde_json::to_string(&summarized)
            .unwrap()
            .contains("OMIT-ME")
    );
}
