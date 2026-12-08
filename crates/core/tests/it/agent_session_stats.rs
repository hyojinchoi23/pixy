use std::fs;

use pixy_ai::types::Usage;
use pixy_core::core::{
    agent_session::AgentSessionEvent,
    extensions::extension_factory,
    messages::AgentMessage,
    session_manager::{SessionManager, SharedSession, SummaryMetadata, share_session},
    usage_totals::{UsageCostBreakdownEntry, get_usage_cost_breakdown},
};
use serde_json::{Value, json};

use crate::{
    plugin_support::Plugins,
    session_support::{Harness, HarnessOptions, create_harness, factory},
};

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

async fn usage_extension_harness(
    plugins: &Plugins,
    session_manager: Option<SharedSession>,
) -> Harness {
    let path = plugins.write(
        "usage.ts",
        r#"export default function (pixy) {
  pixy.registerCommand("record-usage", {
    handler: (args) => { pixy.appendUsage(JSON.parse(args)); },
  });
}"#,
    );
    let load = extension_factory(path, plugins.environment());
    create_harness(HarnessOptions {
        extension_factories: vec![factory(move |api| load(api))],
        session_manager,
        ..Default::default()
    })
    .await
}

fn extension_usage_record() -> Value {
    json!({
        "kind": "subagent", "provider": "child-provider", "model": "child-model", "note": "explorer",
        "usage": {
            "input": 10, "output": 20, "cacheRead": 30, "cacheWrite": 40, "totalTokens": 100,
            "cacheWrite1h": 4, "reasoning": 3, "imageOutput": 2,
            "cost": {
                "input": 0.1, "output": 0.2, "cacheRead": 0.3, "cacheWrite": 0.4,
                "total": 1.25, "totalFromProvider": true
            }
        }
    })
}

#[tokio::test]
async fn quickjs_usage_is_persisted_and_counted_without_changing_the_conversation() {
    let plugins = Plugins::new();
    let env = plugins.environment();
    let manager = SessionManager::create(&env, None, Default::default()).unwrap();
    let harness = usage_extension_harness(&plugins, Some(share_session(manager))).await;
    let other = usage_extension_harness(&plugins, None).await;
    append(&harness, user("hello", 1));
    append(&harness, assistant(&harness, "response", 5, 2));
    sync(&harness);
    let messages = json!(harness.session.messages());
    let before = harness.session.get_session_stats();
    harness.events.lock().clear();

    let runner = harness.session.extension_runner();
    let command = runner.get_command("record-usage").unwrap();
    let record = extension_usage_record();
    (command.command.options.handler)((record.to_string(), runner.create_command_context()))
        .await
        .unwrap();

    let path = before.session_file.unwrap();
    let records: Vec<Value> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|entry: &Value| entry["type"] == "usage")
        .collect();
    let [persisted] = records.as_slice() else {
        panic!("expected exactly one persisted usage record, got {records:?}");
    };
    for (field, expected) in record.as_object().unwrap() {
        assert_eq!(&persisted[field], expected, "{field}");
    }
    match harness.events.lock().as_slice() {
        [AgentSessionEvent::EntryAppended { entry }] => assert_eq!(entry.as_ref(), persisted),
        events => panic!("expected one entry event, got {}", events.len()),
    }
    assert_eq!(json!(harness.session.messages()), messages);

    let reopened = SessionManager::open(&env, &path, None, None).unwrap();
    let resumed = create_harness(HarnessOptions {
        session_manager: Some(share_session(reopened)),
        ..Default::default()
    })
    .await;
    sync(&resumed);

    for current in [&harness, &resumed] {
        let stats = current.session.get_session_stats();
        assert_eq!(stats.tokens.input, before.tokens.input + 10);
        assert_eq!(stats.tokens.output, before.tokens.output + 20);
        assert_eq!(stats.tokens.cache_read, before.tokens.cache_read + 30);
        assert_eq!(stats.tokens.cache_write, before.tokens.cache_write + 40);
        assert_eq!(stats.tokens.total, before.tokens.total + 100);
        assert_eq!(stats.cost, before.cost + 1.25);
        assert_eq!(stats.total_messages, before.total_messages);
        assert_eq!(stats.context_usage, before.context_usage);
        assert_eq!(json!(current.session.messages()), messages);
        let entries = current.session_manager.lock().get_entries();
        assert!(entries.iter().any(|entry| entry.as_ref() == persisted));
        assert!(
            get_usage_cost_breakdown(&entries).contains(&UsageCostBreakdownEntry {
                key: "child-provider/child-model".into(),
                cost: 1.25,
                tokens: 100.0,
            })
        );
    }
    assert!(other.session_manager.lock().get_entries().is_empty());
    assert_eq!(other.session.get_session_stats().tokens.total, 0);
    assert!(other.events.lock().is_empty());
}

#[tokio::test]
async fn quickjs_usage_rejects_invalid_records_and_invalidated_extensions() {
    let plugins = Plugins::new();
    let harness = usage_extension_harness(&plugins, None).await;
    let runner = harness.session.extension_runner();
    let command = runner.get_command("record-usage").unwrap();
    let call = |record: Value| {
        (command.command.options.handler)((record.to_string(), runner.create_command_context()))
    };
    let record = extension_usage_record();
    for (field, invalid) in [
        ("kind", json!(12)),
        ("provider", json!(false)),
        ("model", Value::Null),
        ("note", json!([])),
        ("usage", json!({ "input": 10 })),
    ] {
        let mut bad = record.clone();
        bad[field] = invalid;
        assert!(call(bad).await.is_err(), "{field}");
    }
    let mut bad = record.clone();
    bad["usage"]["cost"] = json!([0.1, 0.2, 0.3, 0.4, 1.0, true]);
    assert!(call(bad).await.is_err(), "cost array");
    assert!(harness.session_manager.lock().get_entries().is_empty());
    assert!(harness.events.lock().is_empty());

    let mut without_note = record.clone();
    without_note.as_object_mut().unwrap().remove("note");
    call(without_note).await.unwrap();
    runner.invalidate(None);
    assert!(call(record).await.is_err());

    let entries = harness.session_manager.lock().get_entries();
    let [entry] = entries.as_slice() else {
        panic!("expected only the valid usage record");
    };
    assert_eq!(entry["type"], "usage");
    assert!(entry.get("note").is_none());
}
