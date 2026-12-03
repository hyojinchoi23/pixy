use std::borrow::Borrow;

use indexmap::IndexMap;
use pixy_ai::types::Usage;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub cost: f64,
}

pub fn create_usage_totals() -> UsageTotals {
    UsageTotals::default()
}

pub fn add_usage_to_totals(totals: &mut UsageTotals, usage: &Value) {
    totals.input += usage["input"].as_f64().unwrap_or(0.0);
    totals.output += usage["output"].as_f64().unwrap_or(0.0);
    totals.cache_read += usage["cacheRead"].as_f64().unwrap_or(0.0);
    totals.cache_write += usage["cacheWrite"].as_f64().unwrap_or(0.0);
    totals.cost += usage["cost"]["total"].as_f64().unwrap_or(0.0);
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageCostBreakdownEntry {
    pub key: String,
    pub cost: f64,
    pub tokens: f64,
}

pub const TOOLS_AND_SUMMARIES_KEY: &str = "Tools/summaries";

/// Groups model-attributed usage by model and all other usage into a separate bucket.
pub fn get_usage_cost_breakdown<E: Borrow<Value>>(entries: &[E]) -> Vec<UsageCostBreakdownEntry> {
    let mut totals_by_key: IndexMap<String, UsageTotals> = IndexMap::new();
    for entry in entries.iter().map(Borrow::borrow) {
        let attributed = match entry["type"].as_str() {
            Some("message") => {
                let message = &entry["message"];
                match message["role"].as_str() {
                    Some("assistant") => {
                        let model = message["responseModel"]
                            .as_str()
                            .or_else(|| message["model"].as_str())
                            .unwrap_or_default();
                        Some((
                            format!(
                                "{}/{model}",
                                message["provider"].as_str().unwrap_or_default()
                            ),
                            &message["usage"],
                        ))
                    }
                    Some("toolResult") if message["usage"].is_object() => {
                        Some((TOOLS_AND_SUMMARIES_KEY.to_owned(), &message["usage"]))
                    }
                    _ => None,
                }
            }
            Some("usage") => Some((
                format!(
                    "{}/{}",
                    entry["provider"].as_str().unwrap_or_default(),
                    entry["model"].as_str().unwrap_or_default()
                ),
                &entry["usage"],
            )),
            Some("branch_summary" | "compaction") if entry["usage"].is_object() => {
                Some((TOOLS_AND_SUMMARIES_KEY.to_owned(), &entry["usage"]))
            }
            _ => None,
        };
        let Some((key, usage)) = attributed else {
            continue;
        };
        if !usage.is_object() {
            continue;
        }
        add_usage_to_totals(totals_by_key.entry(key).or_default(), usage);
    }
    let mut breakdown: Vec<UsageCostBreakdownEntry> = totals_by_key
        .into_iter()
        .map(|(key, totals)| UsageCostBreakdownEntry {
            key,
            cost: totals.cost,
            tokens: totals.input + totals.output + totals.cache_read + totals.cache_write,
        })
        .filter(|entry| entry.cost > 0.0 || entry.tokens > 0.0)
        .collect();
    breakdown.sort_by(|a, b| b.cost.total_cmp(&a.cost));
    breakdown
}

/// Sum of two usages, keeping the optional token splits when either side reports them.
pub fn combine_usage(first: &Usage, second: &Usage) -> Usage {
    let sum = |left: Option<i64>, right: Option<i64>| {
        (left.is_some() || right.is_some()).then(|| left.unwrap_or(0) + right.unwrap_or(0))
    };
    let mut cost = pixy_ai::types::UsageCost {
        input: first.cost.input + second.cost.input,
        output: first.cost.output + second.cost.output,
        cache_read: first.cost.cache_read + second.cost.cache_read,
        cache_write: first.cost.cache_write + second.cost.cache_write,
        total: first.cost.total + second.cost.total,
        total_from_provider: None,
    };
    cost.total_from_provider = Some(
        first.cost.total_from_provider == Some(true)
            && second.cost.total_from_provider == Some(true),
    );
    Usage {
        input: first.input + second.input,
        output: first.output + second.output,
        cache_read: first.cache_read + second.cache_read,
        cache_write: first.cache_write + second.cache_write,
        cache_write_1h: sum(first.cache_write_1h, second.cache_write_1h),
        reasoning: sum(first.reasoning, second.reasoning),
        image_output: sum(first.image_output, second.image_output),
        total_tokens: first.total_tokens + second.total_tokens,
        cost,
    }
}
