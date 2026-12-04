use pixy_ai::{
    cache_warming::{
        CacheWarmingAction, CacheWarmingPhase, evaluate_cache_warming, get_cache_warming_delay_ms,
        get_cache_warming_request_options, get_prompt_cache_ttl_ms, is_cache_warming_replayable,
    },
    types::{CacheRetention, SimpleStreamOptions, ThinkingLevel},
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::provider_support::model;

fn caching_model(props: Value) -> pixy_ai::types::Model {
    let mut base = json!({
        "id": "m", "api": "anthropic-messages", "provider": "anthropic",
        "cost": {"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75},
        "promptCache": {"short": 300, "long": 3600},
    });
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    model(base)
}

#[test]
fn refreshes_at_ninety_percent_of_the_ttl_with_ten_seconds_of_margin() {
    assert_eq!(get_cache_warming_delay_ms(10_000.0), None);
    assert_eq!(get_cache_warming_delay_ms(300_000.0), Some(270_000.0));
    assert_eq!(get_cache_warming_delay_ms(20_000.0), Some(10_000.0));
}

#[test]
fn reads_the_ttl_from_the_prompt_cache_tier_of_the_requested_retention() {
    let model = caching_model(json!({}));
    let mut options = SimpleStreamOptions::default();
    assert_eq!(
        get_prompt_cache_ttl_ms(&model, Some(&options)),
        Some(300_000.0)
    );
    options.stream.cache_retention = Some(CacheRetention::Long);
    assert_eq!(
        get_prompt_cache_ttl_ms(&model, Some(&options)),
        Some(3_600_000.0)
    );
    options.stream.cache_retention = Some(CacheRetention::None);
    assert_eq!(get_prompt_cache_ttl_ms(&model, Some(&options)), None);
    options.stream.cache_retention = None;
    options
        .stream
        .env
        .insert(pixy_identity::ENV_CACHE_RETENTION.into(), "long".into());
    assert_eq!(
        get_prompt_cache_ttl_ms(&model, Some(&options)),
        Some(3_600_000.0)
    );
    assert_eq!(
        get_prompt_cache_ttl_ms(
            &caching_model(json!({"promptCache": {"short": 60}})),
            Some(&options)
        ),
        None
    );
}

#[test]
fn replays_budget_based_anthropic_thinking_only_when_adaptive_thinking_is_forced() {
    let mut options = SimpleStreamOptions::default();
    assert!(is_cache_warming_replayable(
        &caching_model(json!({})),
        Some(&options)
    ));
    options.reasoning = Some(ThinkingLevel::High);
    assert!(!is_cache_warming_replayable(
        &caching_model(json!({})),
        Some(&options)
    ));
    assert!(is_cache_warming_replayable(
        &caching_model(json!({"compat": {"forceAdaptiveThinking": true}})),
        Some(&options)
    ));
    assert!(is_cache_warming_replayable(
        &caching_model(json!({"api": "openai-responses"})),
        Some(&options)
    ));
}

#[test]
fn caps_refresh_requests_at_one_output_token_without_retries_or_continuation() {
    let mut options = SimpleStreamOptions::default();
    options.stream.max_tokens = Some(4000);
    options.stream.max_retries = 3;
    let signal = CancellationToken::new();

    let refreshed = get_cache_warming_request_options(&options, signal.clone());

    assert_eq!(refreshed.stream.max_tokens, Some(1));
    assert!(refreshed.stream.disable_continuation);
    assert_eq!(refreshed.stream.max_retries, 0);
    assert!(refreshed.stream.signal.is_some());
    assert_eq!(options.stream.max_tokens, Some(4000));
}

#[test]
fn warms_only_when_the_expected_savings_reach_the_minimum() {
    let model = caching_model(json!({}));

    let streaming = evaluate_cache_warming(&model, 200_000, CacheWarmingPhase::Streaming);
    assert_eq!(streaming.action, CacheWarmingAction::Warm);
    assert!(streaming.economics_available);
    assert_eq!(streaming.continuation_probability, 1.0);
    let hit = 0.3 * 0.2;
    let miss = 3.75 * 0.2 - hit;
    assert!((streaming.miss_cost - miss).abs() < 1e-9);
    assert!((streaming.warm_cost - (hit + 15.0 / 1_000_000.0)).abs() < 1e-9);
    assert!((streaming.expected_savings - (miss - streaming.warm_cost)).abs() < 1e-9);

    let idle = evaluate_cache_warming(&model, 200_000, CacheWarmingPhase::Idle);
    assert_eq!(idle.continuation_probability, 0.15);
    assert_eq!(idle.action, CacheWarmingAction::Stop);

    let unknown = evaluate_cache_warming(
        &caching_model(json!({
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
        })),
        200_000,
        CacheWarmingPhase::Streaming,
    );
    assert!(!unknown.economics_available);
    assert_eq!(unknown.action, CacheWarmingAction::Stop);
    assert!(!evaluate_cache_warming(&model, 0, CacheWarmingPhase::Streaming).economics_available);
}
