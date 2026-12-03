use pixy_core::core::cache_stats::{
    ModelPriceSource, collect_cache_misses, compute_cache_waste, detect_cache_miss,
};
use serde_json::{Value, json};

struct Models;

impl ModelPriceSource for Models {
    fn cache_read_cost(&self, _provider: &str, _model_id: &str) -> Option<f64> {
        Some(0.3)
    }
}

#[derive(Default)]
struct Turn {
    input: f64,
    cache_read: f64,
    cache_write: f64,
    cost: [(&'static str, f64); 2],
    model: Option<&'static str>,
    timestamp: f64,
}

fn assistant(turn: Turn) -> Value {
    let mut cost = json!({"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0});
    for (key, value) in turn.cost {
        if !key.is_empty() {
            cost[key] = json!(value);
        }
    }
    json!({
        "role": "assistant",
        "content": [],
        "api": "anthropic-messages",
        "provider": "test",
        "model": turn.model.unwrap_or("test-model"),
        "usage": {
            "input": turn.input,
            "output": 10,
            "cacheRead": turn.cache_read,
            "cacheWrite": turn.cache_write,
            "totalTokens": 0,
            "cost": cost,
        },
        "stopReason": "stop",
        "timestamp": turn.timestamp,
    })
}

fn entry(message: &Value) -> Value {
    json!({"type": "message", "id": "x", "parentId": null, "timestamp": "", "message": message})
}

fn usage_entry(kind: &str, timestamp_ms: i64) -> Value {
    json!({
        "type": "usage",
        "id": format!("usage-{kind}"),
        "parentId": null,
        "timestamp": chrono::DateTime::from_timestamp_millis(timestamp_ms)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
        "kind": kind,
        "provider": "test",
        "model": "test-model",
        "usage": {
            "input": 0, "output": 0, "cacheRead": 100_000, "cacheWrite": 0, "totalTokens": 100_000,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
        },
    })
}

fn turn1() -> Value {
    assistant(Turn {
        cache_write: 100_000.0,
        cost: [("cacheWrite", 0.375), ("", 0.0)],
        ..Default::default()
    })
}

fn turn2() -> Value {
    assistant(Turn {
        cache_read: 100_000.0,
        cache_write: 5_000.0,
        cost: [("cacheRead", 0.03), ("cacheWrite", 0.019)],
        timestamp: 60_000.0,
        ..Default::default()
    })
}

fn miss_turn(timestamp: f64) -> Value {
    assistant(Turn {
        cache_write: 110_000.0,
        cost: [("cacheWrite", 0.4125), ("", 0.0)],
        timestamp,
        ..Default::default()
    })
}

#[test]
fn accumulates_missed_tokens_and_cost_across_turns() {
    let turn3 = miss_turn(120_000.0);
    let totals = compute_cache_waste(&[entry(&turn1()), entry(&turn2()), entry(&turn3)], &Models);

    assert_eq!(totals.missed_tokens, 105_000.0);
    assert!((totals.missed_cost - 0.36225).abs() < 1e-5);
}

#[test]
fn counts_nothing_for_healthy_sessions() {
    let totals = compute_cache_waste(&[entry(&turn1()), entry(&turn2())], &Models);

    assert_eq!(totals.missed_tokens, 0.0);
    assert_eq!(totals.missed_cost, 0.0);
}

#[test]
fn skips_the_turn_after_a_compaction_reset() {
    let reset = json!({"type": "compaction", "id": "c", "parentId": null, "timestamp": ""});
    let after_reset = assistant(Turn {
        cache_write: 20_000.0,
        cost: [("cacheWrite", 0.075), ("", 0.0)],
        ..Default::default()
    });
    let totals = compute_cache_waste(&[entry(&turn1()), reset, entry(&after_reset)], &Models);

    assert_eq!(totals.missed_tokens, 0.0);
}

#[test]
fn counts_misses_caused_by_model_switches() {
    let other_model = assistant(Turn {
        cache_write: 100_000.0,
        cost: [("cacheWrite", 0.375), ("", 0.0)],
        model: Some("other-model"),
        ..Default::default()
    });
    let totals = compute_cache_waste(&[entry(&turn1()), entry(&other_model)], &Models);

    assert_eq!(totals.missed_tokens, 100_000.0);
    assert_eq!(totals.miss_count, 1);
}

#[test]
fn skips_providers_that_report_no_cache_activity() {
    let a = assistant(Turn {
        input: 100_000.0,
        ..Default::default()
    });
    let b = assistant(Turn {
        input: 110_000.0,
        ..Default::default()
    });
    let totals = compute_cache_waste(&[entry(&a), entry(&b)], &Models);

    assert_eq!(totals.missed_tokens, 0.0);
}

#[test]
fn maps_counted_misses_to_their_assistant_messages() {
    let entries = [
        entry(&turn1()),
        entry(&turn2()),
        entry(&miss_turn(120_000.0)),
    ];
    let misses = collect_cache_misses(&entries, &Models);

    assert_eq!(misses.len(), 1);
    assert_eq!(misses[0].0, 2);
    assert_eq!(misses[0].1.missed_tokens, 105_000.0);
}

#[test]
fn detects_a_miss_on_a_just_completed_message_with_idle_time() {
    let miss = detect_cache_miss(
        &[entry(&turn1()), entry(&turn2())],
        &miss_turn(600_000.0),
        &Models,
    )
    .unwrap();

    assert_eq!(miss.missed_tokens, 105_000.0);
    assert!((miss.missed_cost - 0.36225).abs() < 1e-5);
    assert_eq!(miss.idle_ms, 540_000.0);
    assert!(!miss.model_changed);
}

#[test]
fn flags_model_switches_on_detected_misses() {
    let other_model = assistant(Turn {
        cache_write: 110_000.0,
        cost: [("cacheWrite", 0.4125), ("", 0.0)],
        model: Some("other-model"),
        timestamp: 120_000.0,
        ..Default::default()
    });
    let miss =
        detect_cache_miss(&[entry(&turn1()), entry(&turn2())], &other_model, &Models).unwrap();

    assert_eq!(miss.missed_tokens, 105_000.0);
    assert!(miss.model_changed);
}

#[test]
fn uses_only_cache_warm_usage_entries_as_cache_refreshes() {
    let message = miss_turn(600_000.0);

    let after_cache_warm = detect_cache_miss(
        &[entry(&turn1()), usage_entry("cache_warm", 500_000)],
        &message,
        &Models,
    );
    let after_other_usage = detect_cache_miss(
        &[entry(&turn1()), usage_entry("custom_operation", 500_000)],
        &message,
        &Models,
    );

    assert_eq!(after_cache_warm.unwrap().idle_ms, 100_000.0);
    assert_eq!(after_other_usage.unwrap().idle_ms, 600_000.0);
}

#[test]
fn returns_nothing_for_healthy_turns() {
    let healthy = assistant(Turn {
        cache_read: 105_000.0,
        cache_write: 2_000.0,
        cost: [("cacheRead", 0.0315), ("cacheWrite", 0.0075)],
        timestamp: 120_000.0,
        ..Default::default()
    });

    assert!(detect_cache_miss(&[entry(&turn1()), entry(&turn2())], &healthy, &Models).is_none());
}

#[test]
fn returns_nothing_for_the_first_turn_of_a_session() {
    assert!(detect_cache_miss(&[], &turn1(), &Models).is_none());
}
