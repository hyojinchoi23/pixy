use serde_json::{Value, json};

use crate::types::Usage;
use crate::utils::openrouter_cost::{apply_openrouter_reported_cost, is_openrouter_target};

fn usage() -> Usage {
    serde_json::from_value(json!({
        "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
        "cost": {"input": 0.25, "output": 0.75, "cacheRead": 0, "cacheWrite": 0, "total": 1},
    }))
    .expect("usage")
}

fn apply(usage: &mut Usage, reported: Value) {
    apply_openrouter_reported_cost(usage, &reported);
}

#[test]
fn recognizes_both_the_built_in_provider_and_custom_providers_using_open_router_s_endpoint() {
    assert!(is_openrouter_target("openrouter", "https://example.com"));
    assert!(is_openrouter_target(
        "openrouter-work",
        "https://openrouter.ai/api/v1"
    ));
    assert!(!is_openrouter_target("custom", "https://example.com/v1"));
}

#[test]
fn uses_open_router_s_reported_cost_for_non_byok_requests() {
    let mut value = usage();
    apply(
        &mut value,
        json!({
            "cost": 0, "is_byok": false,
            "cost_details": {
                "upstream_inference_cost": 0,
                "upstream_inference_prompt_cost": 0,
                "upstream_inference_completions_cost": 0,
            },
        }),
    );
    assert_eq!(value.cost.total, 0.0);
    assert_eq!(value.cost.total_from_provider, Some(true));
}

#[test]
fn adds_the_upstream_inference_cost_for_byok_requests() {
    let mut value = usage();
    apply(
        &mut value,
        json!({
            "cost": 0.1, "is_byok": true,
            "cost_details": {
                "upstream_inference_cost": 0.9,
                "upstream_inference_prompt_cost": 0.6,
                "upstream_inference_completions_cost": 0.3,
            },
        }),
    );
    assert_eq!(value.cost.total, 1.0);
    assert_eq!(value.cost.total_from_provider, Some(true));
}

#[test]
fn uses_upstream_cost_components_when_open_router_omits_their_total() {
    let mut value = usage();
    apply(
        &mut value,
        json!({
            "cost": 0.1, "is_byok": true,
            "cost_details": {
                "upstream_inference_cost": null,
                "upstream_inference_prompt_cost": 0.6,
                "upstream_inference_completions_cost": 0.3,
            },
        }),
    );
    assert!((value.cost.total - 1.0).abs() < 1e-9);
    assert_eq!(value.cost.total_from_provider, Some(true));
}

#[test]
fn keeps_the_catalog_total_when_open_router_s_accounting_is_incomplete() {
    let mut value = usage();
    value.cost.total_from_provider = Some(false);
    apply(
        &mut value,
        json!({"cost": null, "is_byok": false, "cost_details": null}),
    );
    apply(
        &mut value,
        json!({"cost": 0.1, "is_byok": true, "cost_details": null}),
    );
    assert_eq!(value.cost.total, 1.0);
    assert_eq!(value.cost.total_from_provider, Some(false));
}
