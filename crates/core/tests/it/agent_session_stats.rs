use pixy_ai::types::Usage;
use pixy_core::core::{
    messages::AgentMessage,
    session_manager::SummaryMetadata,
    usage_totals::{UsageCostBreakdownEntry, get_usage_cost_breakdown},
};
use serde_json::{Value, json};

use crate::session_support::{Harness, HarnessOptions, create_harness};

fn usage_json(total_tokens: i64) -> Value {
    json!({
        "input": total_tokens, "output": 0, "cacheRead": 0, "cacheWrite": 0,
        "totalTokens": total_tokens,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
    })
}

fn summary_usage(total_cost: f64) -> Usage {
    serde_json::from_value(json!({
        "input": 10, "output": 20, "cacheRead": 30, "cacheWrite": 40, "totalTokens": 100,
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0.3, "cacheWrite": 0.4, "total": total_cost},
    }))
    .unwrap()
}

fn assistant(harness: &Harness, text: &str, total_tokens: i64, timestamp: i64) -> AgentMessage {
    let model = harness.model();
    AgentMessage::new(json!({
        "role": "assistant", "content": [{"type": "text", "text": text}],
        "api": model.api, "provider": model.provider, "model": model.id,
        "usage": usage_json(total_tokens), "stopReason": "stop", "timestamp": timestamp,
    }))
}

fn user(text: &str, timestamp: i64) -> AgentMessage {
    AgentMessage::new(json!({"role": "user", "content": text, "timestamp": timestamp}))
}

fn tool_result(usage: Value) -> AgentMessage {
    AgentMessage::new(json!({
        "role": "toolResult", "toolCallId": "tool-call-1", "toolName": "test_tool",
        "content": [{"type": "text", "text": "tool result"}], "usage": usage,
        "isError": false, "timestamp": 1,
    }))
}

async fn harness() -> Harness {
    create_harness(HarnessOptions::default()).await
}

fn append(harness: &Harness, message: AgentMessage) -> String {
    harness
        .session_manager
        .lock()
        .append_message(message)
        .unwrap()
}

fn sync(harness: &Harness) {
    harness.session.refresh_context();
}

fn compacted_history(harness: &Harness) {
    append(harness, user("first", 1));
    append(harness, assistant(harness, "response1", 180_000, 2));
    let kept = append(harness, user("second", 3));
    append(harness, assistant(harness, "response2", 195_000, 4));
    harness
        .session_manager
        .lock()
        .append_compaction("summary", Some(&kept), 195_000, SummaryMetadata::default())
        .unwrap();
    append(harness, user("third", 5));
}

#[tokio::test]
async fn exposes_the_current_context_usage_alongside_token_totals() {
    let harness = harness().await;
    append(&harness, user("hello", 1));
    append(&harness, assistant(&harness, "hi", 200, 2));
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(stats.context_usage, harness.session.get_context_usage());
    let usage = stats.context_usage.expect("context usage");
    let window = harness.model().context_window as u64;
    assert_eq!(usage.tokens, Some(200));
    assert_eq!(usage.context_window, window);
    assert_eq!(usage.percent, Some(200.0 / window as f64 * 100.0));
}

#[tokio::test]
async fn reports_unknown_current_context_usage_immediately_after_compaction() {
    let harness = harness().await;
    compacted_history(&harness);
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(stats.tokens.input, 375_000);
    let usage = stats.context_usage.expect("context usage");
    assert_eq!(usage.tokens, None);
    assert_eq!(usage.percent, None);
}

#[tokio::test]
async fn uses_post_compaction_usage_for_current_context_instead_of_stale_kept_usage() {
    let harness = harness().await;
    compacted_history(&harness);
    append(&harness, assistant(&harness, "response3", 25_000, 6));
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(stats.tokens.input, 400_000);
    let usage = stats.context_usage.expect("context usage");
    let window = harness.model().context_window as f64;
    assert_eq!(usage.tokens, Some(25_000));
    assert_eq!(usage.percent, Some(25_000.0 / window * 100.0));
}

#[tokio::test]
async fn includes_branch_summary_usage_in_session_totals() {
    let harness = harness().await;
    harness
        .session_manager
        .lock()
        .branch_with_summary(
            None,
            "summary",
            SummaryMetadata {
                from_hook: Some(false),
                usage: Some(summary_usage(1.0)),
                ..Default::default()
            },
        )
        .unwrap();
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(
        (
            stats.tokens.input,
            stats.tokens.output,
            stats.tokens.cache_read,
            stats.tokens.cache_write,
            stats.tokens.total
        ),
        (10, 20, 30, 40, 100)
    );
    assert_eq!(stats.cost, 1.0);
}

#[tokio::test]
async fn includes_compaction_usage_in_session_totals() {
    let harness = harness().await;
    let first_kept = append(&harness, user("hello", 1));
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(&first_kept),
            100,
            SummaryMetadata {
                from_hook: Some(false),
                usage: Some(summary_usage(1.0)),
                ..Default::default()
            },
        )
        .unwrap();
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(
        (
            stats.tokens.input,
            stats.tokens.output,
            stats.tokens.cache_read,
            stats.tokens.cache_write,
            stats.tokens.total
        ),
        (10, 20, 30, 40, 100)
    );
    assert_eq!(stats.cost, 1.0);
}

#[tokio::test]
async fn includes_cache_warming_usage_exactly_once_without_adding_messages() {
    let harness = harness().await;
    let usage: Usage = serde_json::from_value(json!({
        "input": 2, "output": 1, "cacheRead": 97, "cacheWrite": 0, "totalTokens": 100,
        "cost": {"input": 0.001, "output": 0.002, "cacheRead": 0.007, "cacheWrite": 0, "total": 0.01},
    }))
    .unwrap();
    let model_id = "anthropic-model";
    harness
        .session_manager
        .lock()
        .append_usage(
            "cache_warm",
            "anthropic",
            model_id,
            &usage,
            Some("extension override"),
        )
        .unwrap();

    let entries = harness.session_manager.lock().get_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["type"], "usage");
    assert_eq!(entries[0]["kind"], "cache_warm");
    assert_eq!(entries[0]["note"], "extension override");
    let stats = harness.session.get_session_stats();
    assert_eq!(
        (
            stats.tokens.input,
            stats.tokens.output,
            stats.tokens.cache_read,
            stats.tokens.cache_write,
            stats.tokens.total
        ),
        (2, 1, 97, 0, 100)
    );
    assert_eq!(stats.total_messages, 0);
    assert!(
        harness
            .session_manager
            .lock()
            .build_session_context()
            .messages
            .is_empty()
    );
    assert_eq!(
        get_usage_cost_breakdown(&entries),
        vec![UsageCostBreakdownEntry {
            key: format!("anthropic/{model_id}"),
            cost: 0.01,
            tokens: 100.0
        }]
    );
}

#[tokio::test]
async fn includes_tool_result_usage_in_session_totals() {
    let harness = harness().await;
    append(
        &harness,
        tool_result(serde_json::to_value(summary_usage(1.0)).unwrap()),
    );
    sync(&harness);

    let stats = harness.session.get_session_stats();

    assert_eq!(
        (
            stats.tokens.input,
            stats.tokens.output,
            stats.tokens.cache_read,
            stats.tokens.cache_write,
            stats.tokens.total
        ),
        (10, 20, 30, 40, 100)
    );
    assert_eq!(stats.cost, 1.0);
}

fn usage_with_cost(total_tokens: i64, total: f64) -> Usage {
    let mut value = usage_json(total_tokens);
    value["cost"]["total"] = json!(total);
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn groups_tool_and_summary_usage_separately_from_model_attributed_usage() {
    let harness = harness().await;
    let root = append(&harness, user("hello", 1));
    let mut response = assistant(&harness, "response", 100, 2);
    let mut value = response.clone().into_value();
    value["usage"] = serde_json::to_value(usage_with_cost(100, 0.5)).unwrap();
    response = AgentMessage::new(value);
    append(&harness, response);
    append(
        &harness,
        tool_result(serde_json::to_value(usage_with_cost(100, 1.0)).unwrap()),
    );
    harness
        .session_manager
        .lock()
        .append_compaction(
            "summary",
            Some(&root),
            100,
            SummaryMetadata {
                from_hook: Some(false),
                usage: Some(usage_with_cost(100, 2.0)),
                ..Default::default()
            },
        )
        .unwrap();
    harness
        .session_manager
        .lock()
        .branch_with_summary(
            None,
            "branch summary",
            SummaryMetadata {
                from_hook: Some(false),
                usage: Some(usage_with_cost(100, 3.0)),
                ..Default::default()
            },
        )
        .unwrap();

    let breakdown = get_usage_cost_breakdown(&harness.session_manager.lock().get_entries());

    let model = harness.model();
    assert_eq!(
        breakdown,
        vec![
            UsageCostBreakdownEntry {
                key: "Tools/summaries".into(),
                cost: 6.0,
                tokens: 300.0
            },
            UsageCostBreakdownEntry {
                key: format!("{}/{}", model.provider, model.id),
                cost: 0.5,
                tokens: 100.0
            },
        ]
    );
}

#[tokio::test]
async fn ignores_zero_usage_messages_when_checking_for_post_compaction_context_usage() {
    let harness = harness().await;
    compacted_history(&harness);
    append(&harness, assistant(&harness, "response3", 25_000, 6));
    append(&harness, user("continue", 7));
    append(&harness, assistant(&harness, "partial", 0, 8));
    sync(&harness);

    let stats = harness.session.get_session_stats();

    let usage = stats.context_usage.expect("context usage");
    let tokens = usage.tokens.expect("tokens");
    assert!(tokens > 25_000, "{tokens}");
}
