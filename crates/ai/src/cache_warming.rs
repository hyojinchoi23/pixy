use tokio_util::sync::CancellationToken;

use crate::{
    models::calculate_cost,
    types::{CacheRetention, Model, SimpleStreamOptions, Usage, UsageCost},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheWarmingAction {
    Warm,
    Stop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheWarmingPhase {
    Streaming,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheWarmingDecision {
    pub phase: CacheWarmingPhase,
    pub warm_cost: f64,
    pub miss_cost: f64,
    pub continuation_probability: f64,
    pub expected_savings: f64,
    pub economics_available: bool,
    pub action: CacheWarmingAction,
}

pub const CACHE_WARMING_MAX_AGE_MS: u64 = 60 * 60_000;
pub const CACHE_WARMING_MAX_IDLE_AGE_MS: u64 = 30 * 60_000;
pub const CACHE_WARMING_MINIMUM_EXPECTED_SAVINGS: f64 = 0.05;
pub const CACHE_WARMING_IDLE_CONTINUATION_PROBABILITY: f64 = 0.15;

pub fn get_cache_warming_delay_ms(ttl_ms: f64) -> Option<f64> {
    if ttl_ms <= 10_000.0 {
        return None;
    }
    Some(1.0_f64.max((ttl_ms * 0.9).min(ttl_ms - 10_000.0).floor()))
}

pub fn get_prompt_cache_ttl_ms(
    model: &Model,
    options: Option<&SimpleStreamOptions>,
) -> Option<f64> {
    let retention = options
        .and_then(|options| options.stream.cache_retention)
        .unwrap_or_else(|| {
            let long = options
                .and_then(|options| options.stream.env.get("PI_CACHE_RETENTION"))
                .is_some_and(|value| value == "long");
            if long {
                CacheRetention::Long
            } else {
                CacheRetention::Short
            }
        });
    let cache = model.prompt_cache.as_ref()?;
    let seconds = match retention {
        CacheRetention::None => return None,
        CacheRetention::Short => cache.short,
        CacheRetention::Long => cache.long,
    };
    seconds.map(|seconds| seconds * 1000.0)
}

pub fn is_cache_warming_replayable(model: &Model, options: Option<&SimpleStreamOptions>) -> bool {
    if options.is_none_or(|options| options.reasoning.is_none())
        || model.api != "anthropic-messages"
    {
        return true;
    }
    model
        .compat
        .as_ref()
        .and_then(|compat| compat.force_adaptive_thinking)
        == Some(true)
}

pub fn get_cache_warming_request_options(
    options: &SimpleStreamOptions,
    signal: CancellationToken,
) -> SimpleStreamOptions {
    let mut refreshed = options.clone();
    refreshed.stream.max_tokens = Some(1);
    refreshed.stream.disable_continuation = true;
    refreshed.stream.max_retries = 0;
    refreshed.stream.signal = Some(signal);
    refreshed
}

pub fn evaluate_cache_warming(
    model: &Model,
    prompt_tokens: i64,
    phase: CacheWarmingPhase,
) -> CacheWarmingDecision {
    let cache_hit_cost = price(model, 0, 0, prompt_tokens, 0);
    let cache_miss_cost = if model.cost.rates.cache_write > 0.0 {
        price(model, 0, 0, 0, prompt_tokens)
    } else {
        price(model, prompt_tokens, 0, 0, 0)
    };
    let warm_cost = price(model, 0, 1, prompt_tokens, 0);
    let miss_cost = (cache_miss_cost - cache_hit_cost).max(0.0);
    let continuation_probability = match phase {
        CacheWarmingPhase::Idle => CACHE_WARMING_IDLE_CONTINUATION_PROBABILITY,
        CacheWarmingPhase::Streaming => 1.0,
    };
    let economics_available = prompt_tokens > 0 && (cache_hit_cost > 0.0 || cache_miss_cost > 0.0);
    let expected_savings = continuation_probability * miss_cost - warm_cost;
    CacheWarmingDecision {
        phase,
        warm_cost,
        miss_cost,
        continuation_probability,
        expected_savings,
        economics_available,
        action: if expected_savings >= CACHE_WARMING_MINIMUM_EXPECTED_SAVINGS {
            CacheWarmingAction::Warm
        } else {
            CacheWarmingAction::Stop
        },
    }
}

fn price(model: &Model, input: i64, output: i64, cache_read: i64, cache_write: i64) -> f64 {
    let usage = Usage {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h: None,
        reasoning: None,
        image_output: None,
        total_tokens: 0,
        cost: UsageCost::default(),
    };
    calculate_cost(model, &usage).total
}
