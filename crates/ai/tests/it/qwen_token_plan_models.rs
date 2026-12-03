use pixy_ai::{
    auth::context::EnvContext,
    env_api_keys::{find_env_keys, get_env_api_key},
    types::ProviderEnv,
};
use serde_json::json;

use crate::completions_support::{builtin, builtin_ids, hello, level_map, ok_script, run_simple};

const PROVIDERS: [&str; 4] = [
    "qwen-token-plan",
    "qwen-token-plan-cn",
    "qwen-token-plan-individual",
    "qwen-token-plan-individual-cn",
];
const TEAM: [&str; 2] = ["qwen-token-plan", "qwen-token-plan-cn"];
const TEXT_MODELS: [&str; 14] = [
    "MiniMax-M2.5",
    "deepseek-v4-pro",
    "glm-5",
    "glm-5.1",
    "glm-5.2",
    "kimi-k2.5",
    "kimi-k2.6",
    "kimi-k2.7-code",
    "qwen3.6-flash",
    "qwen3.6-plus",
    "qwen3.7-max",
    "qwen3.7-plus",
    "qwen3.8-flash",
    "qwen3.8-max",
];
const INDIVIDUAL_TEXT_MODELS: [&str; 13] = [
    "deepseek-v4-flash-0731",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4.1-flash",
    "deepseek-v4.1-flash-1017",
    "glm-5.2",
    "glm-5.3",
    "qwen3.6-flash",
    "qwen3.7-max",
    "qwen3.7-plus",
    "qwen3.8-flash",
    "qwen3.8-max",
    "qwen4-max",
];
const IMAGE_MODELS: [&str; 4] = [
    "qwen-image-2.0",
    "qwen-image-2.0-pro",
    "wan2.7-image",
    "wan2.7-image-pro",
];
const THINKING_TEAM_MODELS: [&str; 13] = [
    "deepseek-v4-pro",
    "glm-5",
    "glm-5.1",
    "glm-5.2",
    "kimi-k2.5",
    "kimi-k2.6",
    "kimi-k2.7-code",
    "qwen3.6-flash",
    "qwen3.6-plus",
    "qwen3.7-max",
    "qwen3.7-plus",
    "qwen3.8-flash",
    "qwen3.8-max",
];
const EFFORT_TEAM_MODELS: [&str; 4] = ["deepseek-v4-pro", "glm-5", "glm-5.1", "glm-5.2"];
const EFFORT_INDIVIDUAL_MODELS: [&str; 5] = [
    "deepseek-v4-flash-0731",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "glm-5.2",
    "glm-5.3",
];
const LOW_EFFORT_MODEL_IDS: [&str; 3] =
    ["deepseek-v4-flash-0731", "deepseek-v4-pro-0813", "glm-5.3"];
const QWEN38_MODELS: [&str; 2] = ["qwen3.8-flash", "qwen3.8-max"];

fn cases(team: &[&'static str], individual: &[&'static str]) -> Vec<(&'static str, &'static str)> {
    let mut cases = Vec::new();
    for provider in TEAM {
        cases.extend(team.iter().map(|model| (provider, *model)));
    }
    for provider in [
        "qwen-token-plan-individual",
        "qwen-token-plan-individual-cn",
    ] {
        cases.extend(individual.iter().map(|model| (provider, *model)));
    }
    cases
}

fn sorted(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values
}

fn lookup(provider: &str, values: &[(&str, &str)]) -> (Option<Vec<&'static str>>, Option<String>) {
    let ctx = EnvContext::new(
        |name: &str| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
        },
        None,
    );
    let overrides = ProviderEnv::new();
    (
        find_env_keys(provider, &ctx, &overrides),
        get_env_api_key(provider, &ctx, &overrides),
    )
}

async fn payload(provider: &str, id: &str, reasoning: &str) -> serde_json::Value {
    let model = builtin(provider, id);
    run_simple(
        &model,
        hello(),
        json!({"reasoning": reasoning}),
        ok_script(),
    )
    .await
    .payload
}

#[test]
fn exposes_exactly_the_documented_individual_text_models() {
    assert_eq!(
        sorted(builtin_ids("qwen-token-plan-individual")),
        sorted(INDIVIDUAL_TEXT_MODELS.map(String::from).to_vec())
    );
}

#[test]
fn exposes_exactly_the_documented_individual_text_models_on_the_china_endpoint() {
    assert_eq!(
        sorted(builtin_ids("qwen-token-plan-individual-cn")),
        sorted(INDIVIDUAL_TEXT_MODELS.map(String::from).to_vec())
    );
}

#[test]
fn prefers_the_per_plan_key_and_falls_back_to_the_shared_one() {
    for (provider, plan, shared) in [
        (
            "qwen-token-plan",
            "QWEN_TOKEN_PLAN_TEAM_API_KEY",
            "QWEN_TOKEN_PLAN_API_KEY",
        ),
        (
            "qwen-token-plan-cn",
            "QWEN_TOKEN_PLAN_TEAM_CN_API_KEY",
            "QWEN_TOKEN_PLAN_CN_API_KEY",
        ),
        (
            "qwen-token-plan-individual",
            "QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY",
            "QWEN_TOKEN_PLAN_API_KEY",
        ),
        (
            "qwen-token-plan-individual-cn",
            "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
            "QWEN_TOKEN_PLAN_CN_API_KEY",
        ),
    ] {
        assert_eq!(
            lookup(provider, &[(plan, "plan"), (shared, "shared")])
                .1
                .as_deref(),
            Some("plan"),
            "{provider}"
        );
        assert_eq!(
            lookup(provider, &[(shared, "shared")]).1.as_deref(),
            Some("shared"),
            "{provider}"
        );
    }
}

#[test]
fn keeps_a_per_plan_key_away_from_the_other_plan() {
    assert_eq!(
        lookup(
            "qwen-token-plan",
            &[("QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY", "test")]
        )
        .0,
        None
    );
    assert_eq!(
        lookup(
            "qwen-token-plan-individual-cn",
            &[("QWEN_TOKEN_PLAN_TEAM_CN_API_KEY", "test")]
        )
        .0,
        None
    );
}

#[test]
fn exposes_all_text_models() {
    for provider in TEAM {
        let ids = builtin_ids(provider);
        for expected in TEXT_MODELS {
            assert!(
                ids.iter().any(|id| id == expected),
                "{provider} should include {expected}"
            );
        }
    }
}

#[test]
fn omits_image_models() {
    for provider in TEAM {
        let ids = builtin_ids(provider);
        for excluded in IMAGE_MODELS {
            assert!(
                !ids.iter().any(|id| id == excluded),
                "{provider} should not include {excluded}"
            );
        }
    }
}

#[tokio::test]
async fn sends_qwen_thinking_fields() {
    for (provider, id) in cases(&THINKING_TEAM_MODELS, &INDIVIDUAL_TEXT_MODELS) {
        let payload = payload(provider, id, "high").await;
        assert_eq!(payload["enable_thinking"], true, "{provider}/{id}");
        assert!(payload.get("thinking").is_none(), "{provider}/{id}");
    }
}

#[test]
fn exposes_qwen_reasoning_effort_levels() {
    for (provider, id) in cases(&EFFORT_TEAM_MODELS, &EFFORT_INDIVIDUAL_MODELS) {
        let map = level_map(&builtin(provider, id));
        let low = if LOW_EFFORT_MODEL_IDS.contains(&id) {
            json!("low")
        } else {
            json!(null)
        };
        for (key, expected) in [
            ("minimal", json!(null)),
            ("low", low),
            ("medium", json!(null)),
            ("high", json!("high")),
            ("xhigh", json!(null)),
            ("max", json!("max")),
        ] {
            assert_eq!(map[key], expected, "{provider}/{id} {key}");
        }
    }
}

#[test]
fn exposes_glm_5_3_reasoning_effort_levels_for_qwen_token_plan_individual() {
    let map = level_map(&builtin("qwen-token-plan-individual", "glm-5.3"));
    for (key, expected) in [
        ("minimal", json!(null)),
        ("low", json!("low")),
        ("medium", json!(null)),
        ("high", json!("high")),
        ("xhigh", json!(null)),
        ("max", json!("max")),
    ] {
        assert_eq!(map[key], expected, "{key}");
    }
}

#[test]
fn exposes_qwen3_8_reasoning_effort_levels() {
    for provider in PROVIDERS {
        for id in QWEN38_MODELS {
            let map = level_map(&builtin(provider, id));
            for (key, expected) in [
                ("minimal", json!(null)),
                ("low", json!("low")),
                ("medium", json!("medium")),
                ("high", json!(null)),
                ("xhigh", json!("xhigh")),
                ("max", json!(null)),
            ] {
                assert_eq!(map[key], expected, "{provider}/{id} {key}");
            }
        }
    }
}

#[test]
fn omits_retired_models() {
    for provider in PROVIDERS {
        let ids = builtin_ids(provider);
        for retired in ["qwen3.8-max-preview", "deepseek-v3.2", "deepseek-v4-flash"] {
            assert!(!ids.iter().any(|id| id == retired), "{provider} {retired}");
        }
    }
}

#[tokio::test]
async fn sends_qwen_reasoning_effort() {
    for (provider, id) in cases(&EFFORT_TEAM_MODELS, &EFFORT_INDIVIDUAL_MODELS) {
        let payload = payload(provider, id, "high").await;
        assert_eq!(payload["reasoning_effort"], "high", "{provider}/{id}");
    }
}

#[tokio::test]
async fn sends_qwen3_8_xhigh_reasoning_effort() {
    for provider in PROVIDERS {
        for id in QWEN38_MODELS {
            let payload = payload(provider, id, "xhigh").await;
            assert_eq!(payload["enable_thinking"], true, "{provider}/{id}");
            assert_eq!(payload["reasoning_effort"], "xhigh", "{provider}/{id}");
            assert!(payload.get("thinking").is_none(), "{provider}/{id}");
        }
    }
}
