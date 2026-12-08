use std::path::Path;

use pixy_ai::types::Usage;
use pixy_core::core::{
    compaction::{
        CompactionSettings, CutPointResult, DEFAULT_COMPACTION_SETTINGS, calculate_context_tokens,
        estimate_context_tokens, find_cut_point, get_last_assistant_usage, prepare_compaction,
        should_compact,
    },
    messages::AgentMessage,
    session_manager::{
        ContextLeaf, SessionEntry, SessionModel, build_session_context, migrate_session_entries,
        parse_session_entries,
    },
};
use serde_json::{Value, json};

use crate::summary_support::{
    Chain, assistant_json, assistant_message, assistant_message_with_usage, id, mock_usage,
    user_message,
};

fn usage(input: i64, output: i64, cache_read: i64, cache_write: i64) -> Value {
    mock_usage(input, output, cache_read, cache_write)
}

fn typed_usage(input: i64, output: i64, cache_read: i64, cache_write: i64) -> Usage {
    serde_json::from_value(usage(input, output, cache_read, cache_write)).unwrap()
}

fn load_large_session_entries() -> Vec<SessionEntry> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/coding-agent/test/fixtures/large-session.jsonl");
    let content = std::fs::read_to_string(path).unwrap();
    let mut entries = parse_session_entries(&content);
    migrate_session_entries(&mut entries).unwrap();
    entries
        .into_iter()
        .filter(|entry| entry["type"] != "session")
        .collect()
}

fn extract_text(messages: &[AgentMessage]) -> String {
    fn blocks_text(content: &Value) -> String {
        match content {
            Value::String(text) => text.clone(),
            other => other
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "text")
                .map(|block| block["text"].as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
    messages
        .iter()
        .map(
            |message| match message["role"].as_str().unwrap_or_default() {
                "user" | "assistant" | "custom" | "toolResult" => blocks_text(&message["content"]),
                "branchSummary" | "compactionSummary" => {
                    message["summary"].as_str().unwrap_or_default().to_owned()
                }
                "bashExecution" => format!(
                    "{}\n{}",
                    message["command"].as_str().unwrap_or_default(),
                    message["output"].as_str().unwrap_or_default()
                ),
                _ => String::new(),
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn message_role(entry: &SessionEntry) -> &str {
    entry["message"]["role"].as_str().unwrap()
}

fn json_messages(messages: &[AgentMessage]) -> Vec<Value> {
    messages.iter().map(|message| (**message).clone()).collect()
}

#[test]
fn should_calculate_total_context_tokens_from_usage() {
    assert_eq!(
        calculate_context_tokens(&typed_usage(1000, 500, 200, 100)),
        1800
    );
}

#[test]
fn should_handle_zero_values() {
    assert_eq!(calculate_context_tokens(&typed_usage(0, 0, 0, 0)), 0);
}

#[test]
fn should_find_the_last_non_aborted_assistant_message_usage() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("Hello")),
        chain.message(assistant_message_with_usage("Hi", usage(100, 50, 0, 0))),
        chain.message(user_message("How are you?")),
        chain.message(assistant_message_with_usage("Good", usage(200, 100, 0, 0))),
    ];
    assert_eq!(get_last_assistant_usage(&entries).unwrap().input, 200);
}

#[test]
fn should_skip_aborted_messages() {
    let mut chain = Chain::default();
    let mut aborted = assistant_json("Aborted", usage(300, 150, 0, 0));
    aborted["stopReason"] = json!("aborted");
    let entries = vec![
        chain.message(user_message("Hello")),
        chain.message(assistant_message_with_usage("Hi", usage(100, 50, 0, 0))),
        chain.message(user_message("How are you?")),
        chain.message_value(aborted),
    ];
    assert_eq!(get_last_assistant_usage(&entries).unwrap().input, 100);
}

#[test]
fn should_skip_all_zero_assistant_usage() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("Hello")),
        chain.message(assistant_message_with_usage("Hi", usage(100, 50, 0, 0))),
        chain.message(user_message("continue")),
        chain.message(assistant_message_with_usage("Partial", usage(0, 0, 0, 0))),
    ];
    assert_eq!(get_last_assistant_usage(&entries).unwrap().input, 100);
}

#[test]
fn should_return_none_if_no_assistant_messages() {
    let mut chain = Chain::default();
    let entries = vec![chain.message(user_message("Hello"))];
    assert!(get_last_assistant_usage(&entries).is_none());
}

#[test]
fn uses_the_last_non_zero_assistant_usage_as_the_context_anchor() {
    let messages = vec![
        user_message("Hello"),
        assistant_message_with_usage("Hi", usage(100, 50, 0, 0)),
        user_message("continue"),
        assistant_message_with_usage("Partial thinking", usage(0, 0, 0, 0)),
    ];
    let estimate = estimate_context_tokens(&messages);
    assert_eq!(estimate.usage_tokens, 150);
    assert_eq!(estimate.last_usage_index, Some(1));
    assert!(estimate.trailing_tokens > 0);
    assert_eq!(estimate.tokens, 150 + estimate.trailing_tokens);
}

#[test]
fn does_not_count_bash_output_that_is_excluded_from_the_llm_context() {
    let bash = |exclude_from_context: bool| {
        AgentMessage::new(json!({
            "role": "bashExecution", "command": "git diff", "output": "x".repeat(800),
            "exitCode": 0, "cancelled": false, "truncated": false, "timestamp": 1,
            "excludeFromContext": exclude_from_context,
        }))
    };
    let anchor = || {
        vec![
            user_message("Hello"),
            assistant_message_with_usage("Hi", usage(100, 50, 0, 0)),
        ]
    };
    let mut excluded = anchor();
    excluded.push(bash(true));
    let mut included = anchor();
    included.push(bash(false));
    assert_eq!(estimate_context_tokens(&excluded).trailing_tokens, 0);
    assert_eq!(estimate_context_tokens(&included).trailing_tokens, 202);
}

#[test]
fn should_return_true_when_context_exceeds_threshold() {
    let settings = CompactionSettings {
        enabled: true,
        reserve_tokens: 10000,
        keep_recent_tokens: 20000,
    };
    assert!(should_compact(95000, 100000, &settings));
    assert!(!should_compact(89000, 100000, &settings));
}

#[test]
fn should_return_false_when_disabled() {
    let settings = CompactionSettings {
        enabled: false,
        reserve_tokens: 10000,
        keep_recent_tokens: 20000,
    };
    assert!(!should_compact(95000, 100000, &settings));
}

#[test]
fn should_find_cut_point_based_on_actual_token_differences() {
    let mut chain = Chain::default();
    let mut entries = Vec::new();
    for i in 0..10 {
        entries.push(chain.message(user_message(&format!("User {i}"))));
        entries.push(chain.message(assistant_message_with_usage(
            &format!("Assistant {i}"),
            usage(0, 100, (i + 1) * 1000, 0),
        )));
    }
    let result = find_cut_point(&entries, 0, entries.len(), 2500);
    let entry = &entries[result.first_kept_entry_index];
    assert_eq!(entry["type"], "message");
    assert!(matches!(message_role(entry), "user" | "assistant"));
}

#[test]
fn should_return_start_index_if_no_valid_cut_points_in_range() {
    let mut chain = Chain::default();
    let entries = vec![chain.message(assistant_message("a"))];
    let result = find_cut_point(&entries, 0, entries.len(), 1000);
    assert_eq!(result.first_kept_entry_index, 0);
}

#[test]
fn should_keep_everything_if_all_messages_fit_within_budget() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("1")),
        chain.message(assistant_message_with_usage("a", usage(0, 50, 500, 0))),
        chain.message(user_message("2")),
        chain.message(assistant_message_with_usage("b", usage(0, 50, 1000, 0))),
    ];
    let result = find_cut_point(&entries, 0, entries.len(), 50000);
    assert_eq!(result.first_kept_entry_index, 0);
}

#[test]
fn should_indicate_split_turn_when_cutting_at_assistant_message() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("Turn 1")),
        chain.message(assistant_message_with_usage("A1", usage(0, 100, 1000, 0))),
        chain.message(user_message("Turn 2")),
        chain.message(assistant_message_with_usage("A2-1", usage(0, 100, 5000, 0))),
        chain.message(assistant_message_with_usage("A2-2", usage(0, 100, 8000, 0))),
        chain.message(assistant_message_with_usage(
            "A2-3",
            usage(0, 100, 10000, 0),
        )),
    ];
    let result = find_cut_point(&entries, 0, entries.len(), 3000);
    if message_role(&entries[result.first_kept_entry_index]) == "assistant" {
        assert!(result.is_split_turn);
        assert_eq!(result.turn_start_index, Some(2));
    }
}

#[test]
fn should_budget_context_visible_custom_message_entries() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("hi")),
        chain.message(assistant_message("hello")),
        chain.custom_message(&"x".repeat(4000)),
        chain.message(assistant_message("ok")),
    ];

    let tiny_budget = find_cut_point(&entries, 0, entries.len(), 1);
    assert_eq!(tiny_budget.first_kept_entry_index, 3);
    assert!(tiny_budget.is_split_turn);
    assert_eq!(tiny_budget.turn_start_index, Some(2));

    let custom_fits_budget = find_cut_point(&entries, 0, entries.len(), 2);
    assert_eq!(custom_fits_budget.first_kept_entry_index, 2);
    assert!(!custom_fits_budget.is_split_turn);
    assert_eq!(custom_fits_budget.turn_start_index, None);
}

#[test]
fn should_fall_back_to_the_latest_valid_cut_point_before_oversized_trailing_tool_results() {
    let mut chain = Chain::default();
    let old_user = chain.message(user_message("old history"));
    let old_assistant = chain.message(assistant_message("old answer"));
    let current_user = chain.message(user_message("read the large file"));
    let mut tool_call_message = assistant_json("", usage(100, 50, 0, 0));
    tool_call_message["content"] = json!([{"type": "toolCall", "id": "call-1", "name": "read", "arguments": {"path": "big.txt"}}]);
    tool_call_message["stopReason"] = json!("toolUse");
    let tool_call = chain.message_value(tool_call_message);
    let tool_result = chain.message_value(json!({
        "role": "toolResult", "toolCallId": "call-1", "toolName": "read",
        "content": [{"type": "text", "text": "x".repeat(8000)}], "isError": false, "timestamp": 1,
    }));
    let entries = vec![
        old_user.clone(),
        old_assistant.clone(),
        current_user.clone(),
        tool_call.clone(),
        tool_result,
    ];

    let result = find_cut_point(&entries, 0, entries.len(), 1000);
    assert_eq!(
        result,
        CutPointResult {
            first_kept_entry_index: 3,
            turn_start_index: Some(2),
            is_split_turn: true,
        }
    );

    let preparation = prepare_compaction(
        &entries,
        CompactionSettings {
            keep_recent_tokens: 1000,
            ..DEFAULT_COMPACTION_SETTINGS
        },
    )
    .unwrap();
    assert_eq!(preparation.first_kept_entry_id, id(&tool_call));
    assert_eq!(
        json_messages(&preparation.messages_to_summarize),
        vec![
            old_user["message"].clone(),
            old_assistant["message"].clone()
        ]
    );
    assert_eq!(
        json_messages(&preparation.turn_prefix_messages),
        vec![current_user["message"].clone()]
    );
}

fn context(entries: &[SessionEntry]) -> pixy_core::core::session_manager::SessionContext {
    build_session_context(entries, ContextLeaf::Latest)
}

#[test]
fn should_load_all_messages_when_no_compaction() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("1")),
        chain.message(assistant_message("a")),
        chain.message(user_message("2")),
        chain.message(assistant_message("b")),
    ];
    let loaded = context(&entries);
    assert_eq!(loaded.messages.len(), 4);
    assert_eq!(loaded.thinking_level, "off");
    assert_eq!(
        loaded.model,
        Some(SessionModel {
            provider: "anthropic".into(),
            model_id: "claude-sonnet-4-5".into()
        })
    );
}

#[test]
fn should_handle_single_compaction() {
    let mut chain = Chain::default();
    let u1 = chain.message(user_message("1"));
    let a1 = chain.message(assistant_message("a"));
    let u2 = chain.message(user_message("2"));
    let a2 = chain.message(assistant_message("b"));
    let compaction = chain.compaction("Summary of 1,a,2,b", id(&u2));
    let u3 = chain.message(user_message("3"));
    let a3 = chain.message(assistant_message("c"));
    let loaded = context(&[u1, a1, u2, a2, compaction, u3, a3]);
    assert_eq!(loaded.messages.len(), 5);
    assert_eq!(loaded.messages[0]["role"], "compactionSummary");
    assert!(
        loaded.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Summary of 1,a,2,b")
    );
}

#[test]
fn should_handle_multiple_compactions_only_latest_matters() {
    let mut chain = Chain::default();
    let u1 = chain.message(user_message("1"));
    let a1 = chain.message(assistant_message("a"));
    let compact1 = chain.compaction("First summary", id(&u1));
    let u2 = chain.message(user_message("2"));
    let b = chain.message(assistant_message("b"));
    let u3 = chain.message(user_message("3"));
    let c = chain.message(assistant_message("c"));
    let compact2 = chain.compaction("Second summary", id(&u3));
    let u4 = chain.message(user_message("4"));
    let d = chain.message(assistant_message("d"));
    let loaded = context(&[u1, a1, compact1, u2, b, u3, c, compact2, u4, d]);
    assert_eq!(loaded.messages.len(), 5);
    assert!(
        loaded.messages[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Second summary")
    );
}

#[test]
fn should_keep_all_messages_when_first_kept_entry_id_is_first_entry() {
    let mut chain = Chain::default();
    let u1 = chain.message(user_message("1"));
    let a1 = chain.message(assistant_message("a"));
    let compact1 = chain.compaction("First summary", id(&u1));
    let u2 = chain.message(user_message("2"));
    let b = chain.message(assistant_message("b"));
    assert_eq!(context(&[u1, a1, compact1, u2, b]).messages.len(), 5);
}

#[test]
fn should_track_model_and_thinking_level_changes() {
    let mut chain = Chain::default();
    let entries = vec![
        chain.message(user_message("1")),
        chain.model_change("openai", "gpt-4"),
        chain.message(assistant_message("a")),
        chain.thinking_level("high"),
    ];
    let loaded = context(&entries);
    assert_eq!(
        loaded.model,
        Some(SessionModel {
            provider: "anthropic".into(),
            model_id: "claude-sonnet-4-5".into()
        })
    );
    assert_eq!(loaded.thinking_level, "high");
}

#[test]
fn does_not_treat_system_messages_as_conversation_history() {
    let mut chain = Chain::default();
    let system = chain.message_value(json!({
        "role": "system", "content": "", "sections": {"preamble": "current prompt"}, "timestamp": 1,
    }));
    let user = chain.message(user_message("one long turn"));
    let assistant = chain.message(assistant_message("assistant suffix"));
    let preparation = prepare_compaction(
        &[system, user.clone(), assistant.clone()],
        CompactionSettings {
            keep_recent_tokens: 1,
            ..DEFAULT_COMPACTION_SETTINGS
        },
    )
    .unwrap();
    assert_eq!(preparation.first_kept_entry_id, id(&assistant));
    assert!(preparation.is_split_turn);
    assert!(preparation.messages_to_summarize.is_empty());
    assert_eq!(
        json_messages(&preparation.turn_prefix_messages),
        vec![user["message"].clone()]
    );
}

#[test]
fn should_skip_repeated_compactions_when_kept_messages_still_fit() {
    let mut chain = Chain::default();
    let u1 = chain.message(user_message("user msg 1 (summarized by compaction1)"));
    let a1 = chain.message(assistant_message("assistant msg 1"));
    let u2 = chain.message(user_message("user msg 2 - kept by compaction1"));
    let a2 = chain.message(assistant_message("assistant msg 2"));
    let u3 = chain.message(user_message("user msg 3 - kept by compaction1"));
    let a3 = chain.message(assistant_message_with_usage(
        "assistant msg 3",
        usage(5000, 1000, 0, 0),
    ));
    let compaction1 = chain.compaction("First summary", id(&u2));
    let u4 = chain.message(user_message("user msg 4 (new after compaction1)"));
    let a4 = chain.message(assistant_message_with_usage(
        "assistant msg 4",
        usage(8000, 2000, 0, 0),
    ));
    let path = [u1, a1, u2, a2, u3, a3, compaction1, u4, a4];
    assert!(prepare_compaction(&path, DEFAULT_COMPACTION_SETTINGS).is_none());
}

#[test]
fn should_re_summarize_previously_kept_messages_when_the_recent_window_moves_past_them() {
    let mut chain = Chain::default();
    let u1 = chain.message(user_message(
        &"user msg 1 (summarized by compaction1)".repeat(4),
    ));
    let a1 = chain.message(assistant_message(&"assistant msg 1".repeat(4)));
    let u2 = chain.message(user_message(
        &"user msg 2 - kept by compaction1 ".repeat(12),
    ));
    let a2 = chain.message(assistant_message(&"assistant msg 2 ".repeat(12)));
    let u3 = chain.message(user_message(
        &"user msg 3 - kept by compaction1 ".repeat(12),
    ));
    let a3 = chain.message(assistant_message_with_usage(
        &"assistant msg 3 ".repeat(12),
        usage(5000, 1000, 0, 0),
    ));
    let compaction1 = chain.compaction("First summary", id(&u2));
    let u4 = chain.message(user_message(
        &"user msg 4 (new after compaction1) ".repeat(12),
    ));
    let a4 = chain.message(assistant_message_with_usage(
        &"assistant msg 4 ".repeat(12),
        usage(8000, 2000, 0, 0),
    ));
    let settings = CompactionSettings {
        keep_recent_tokens: 100,
        ..DEFAULT_COMPACTION_SETTINGS
    };
    let preparation =
        prepare_compaction(&[u1, a1, u2, a2, u3, a3, compaction1, u4, a4], settings).unwrap();
    let summarized_text = extract_text(&preparation.messages_to_summarize);
    assert!(summarized_text.contains("user msg 2 - kept by compaction1"));
    assert!(summarized_text.contains("user msg 3 - kept by compaction1"));
    assert!(!summarized_text.contains("First summary"));
    assert_eq!(
        preparation.previous_summary.as_deref(),
        Some("First summary")
    );
}

#[test]
fn should_parse_the_large_session() {
    let entries = load_large_session_entries();
    assert!(entries.len() > 100);
    let message_count = entries
        .iter()
        .filter(|entry| entry["type"] == "message")
        .count();
    assert!(message_count > 100);
}

#[test]
fn should_find_cut_point_in_large_session() {
    let entries = load_large_session_entries();
    let result = find_cut_point(
        &entries,
        0,
        entries.len(),
        DEFAULT_COMPACTION_SETTINGS.keep_recent_tokens,
    );
    let entry = &entries[result.first_kept_entry_index];
    assert_eq!(entry["type"], "message");
    assert!(matches!(message_role(entry), "user" | "assistant"));
}

#[test]
fn should_load_session_correctly() {
    let entries = load_large_session_entries();
    let loaded = context(&entries);
    assert!(loaded.messages.len() > 100);
    assert!(loaded.model.is_some());
}
