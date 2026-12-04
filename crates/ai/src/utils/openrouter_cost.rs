use serde_json::Value;

use crate::{
    providers::compat_schema::RequestTarget,
    types::{Model, Usage},
};

pub(crate) fn is_openrouter_model(model: &Model) -> bool {
    is_openrouter_target(&model.provider, &model.base_url)
}

pub(crate) fn is_openrouter_target(provider: &str, base_url: &str) -> bool {
    RequestTarget::new(provider, base_url).is_openrouter()
}

fn valid_cost(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

pub(crate) fn apply_openrouter_reported_cost(usage: &mut Usage, reported: &Value) {
    let Some(cost) = valid_cost(&reported["cost"]) else {
        return;
    };
    let total = match reported["is_byok"].as_bool() {
        Some(false) => Some(cost),
        Some(true) => {
            let details = &reported["cost_details"];
            let upstream = match details.get("upstream_inference_cost") {
                Some(Value::Null) => valid_cost(&details["upstream_inference_prompt_cost"])
                    .zip(valid_cost(&details["upstream_inference_completions_cost"]))
                    .map(|(prompt, completion)| prompt + completion),
                Some(value) => valid_cost(value),
                None => None,
            };
            upstream.map(|upstream| cost + upstream)
        }
        None => None,
    };
    if let Some(total) = total {
        usage.cost.total = total;
        usage.cost.total_from_provider = Some(true);
    }
}
