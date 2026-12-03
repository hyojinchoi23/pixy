use indexmap::IndexMap;

use crate::{
    models::clamp_thinking_level,
    types::{JsonObject, Model, ThinkingLevel, TranscriptContext},
    utils::estimate::estimate_context_tokens,
};

pub(super) fn clamp_max_tokens_to_context(
    model: &Model,
    context: &TranscriptContext,
    max_tokens: i64,
) -> i64 {
    if model.context_window <= 0 {
        return max_tokens.max(1);
    }
    let input = estimate_context_tokens(context);
    let margin = 4096.max((input as f64 * 0.15).ceil() as i64);
    let base_room = model.context_window.saturating_sub(input);
    let mut room = base_room.saturating_sub(margin);
    if room < 32768 {
        room = 32768.min(base_room.saturating_sub(4096));
    }
    max_tokens.min(room.max(1))
}

pub(super) fn resolve_sampling_params(
    model: &Model,
    level: ThinkingLevel,
    request: &JsonObject,
) -> JsonObject {
    let mut sampling = model.sampling_params.clone();
    if let Some(level_params) = model
        .sampling_params_by_thinking_level
        .get(&clamp_thinking_level(model, level))
    {
        sampling.extend(level_params.clone());
    }
    sampling.extend(request.clone());
    sampling
}

pub(super) fn thinking_budget(
    level: ThinkingLevel,
    budgets: &IndexMap<ThinkingLevel, i64>,
    ceiling: i64,
) -> Option<i64> {
    let budget =
        thinking_budget_for_level(level, budgets)?.min(ceiling.saturating_sub(1024).max(0));
    (budget > 0).then_some(budget)
}

pub(super) fn thinking_budget_for_level(
    level: ThinkingLevel,
    budgets: &IndexMap<ThinkingLevel, i64>,
) -> Option<i64> {
    let (key, default) = match level {
        ThinkingLevel::Minimal => (level, 1024),
        ThinkingLevel::Low => (level, 2048),
        ThinkingLevel::Medium => (level, 8192),
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => {
            (ThinkingLevel::High, 16384)
        }
        ThinkingLevel::Off => return None,
    };
    Some(budgets.get(&key).copied().unwrap_or(default))
}

pub(super) fn effort_name(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "off",
        ThinkingLevel::Minimal => "minimal",
        ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}
