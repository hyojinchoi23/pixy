use serde::Deserialize;

use crate::types::{ModelCost, ModelCostRates, ModelCostTier};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OpenRouterPricing {
    pub prompt: Option<String>,
    pub completion: Option<String>,
    pub input_cache_read: Option<String>,
    pub input_cache_write: Option<String>,
    pub image_output: Option<String>,
    pub overrides: Option<Vec<OpenRouterPricingOverride>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OpenRouterPricingOverride {
    pub min_prompt_tokens: Option<i64>,
    pub utc_start: Option<f64>,
    pub utc_end: Option<f64>,
    pub utc_days: Option<Vec<String>>,
    pub prompt: Option<String>,
    pub completion: Option<String>,
    pub input_cache_read: Option<String>,
    pub input_cache_write: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OpenRouterTopProvider {
    pub context_length: Option<i64>,
    pub max_completion_tokens: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OpenRouterModel {
    pub id: String,
    pub context_length: Option<i64>,
    pub top_provider: Option<OpenRouterTopProvider>,
    pub pricing: Option<OpenRouterPricing>,
}

fn parse_float(value: &str) -> Option<f64> {
    let trimmed = value.trim_start();
    (1..=trimmed.len())
        .rev()
        .filter(|&end| trimmed.is_char_boundary(end))
        .find_map(|end| trimmed[..end].parse::<f64>().ok())
        .filter(|parsed| parsed.is_finite())
}

fn per_million(value: Option<&String>, fallback: f64) -> f64 {
    match value.and_then(|value| parse_float(value)) {
        Some(per_token) if per_token >= 0.0 => format!("{:.6}", per_token * 1_000_000.0)
            .parse()
            .unwrap_or(fallback),
        _ => fallback,
    }
}

pub fn open_router_cost(pricing: Option<&OpenRouterPricing>) -> ModelCost {
    let field = |select: fn(&OpenRouterPricing) -> Option<&String>, fallback: f64| {
        per_million(pricing.and_then(select), fallback)
    };
    let base = ModelCostRates {
        input: field(|pricing| pricing.prompt.as_ref(), 0.0),
        output: field(|pricing| pricing.completion.as_ref(), 0.0),
        cache_read: field(|pricing| pricing.input_cache_read.as_ref(), 0.0),
        cache_write: field(|pricing| pricing.input_cache_write.as_ref(), 0.0),
    };
    let tiers = pricing
        .and_then(|pricing| pricing.overrides.as_ref())
        .map(|overrides| {
            overrides
                .iter()
                .filter_map(|over| {
                    if over.utc_start.is_some() || over.utc_end.is_some() || over.utc_days.is_some()
                    {
                        return None;
                    }
                    Some(ModelCostTier {
                        input_tokens_above: over.min_prompt_tokens?,
                        rates: ModelCostRates {
                            input: per_million(over.prompt.as_ref(), base.input),
                            output: per_million(over.completion.as_ref(), base.output),
                            cache_read: per_million(
                                over.input_cache_read.as_ref(),
                                base.cache_read,
                            ),
                            cache_write: per_million(
                                over.input_cache_write.as_ref(),
                                base.cache_write,
                            ),
                        },
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    ModelCost {
        rates: base,
        image_output: None,
        tiers,
    }
}

pub fn open_router_image_cost(pricing: Option<&OpenRouterPricing>) -> ModelCost {
    let mut cost = open_router_cost(pricing);
    if let Some(image_output) = pricing.and_then(|pricing| pricing.image_output.as_ref()) {
        cost.image_output = Some(per_million(Some(image_output), cost.rates.output));
    }
    cost
}
