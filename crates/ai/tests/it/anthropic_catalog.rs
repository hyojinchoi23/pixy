use std::collections::BTreeSet;

use pixy_ai::{
    providers::all::{get_builtin_models, get_builtin_providers},
    types::Model,
};
use serde_json::{Value, json};

use crate::{
    completions_support::{
        Outcome, builtin, level_map, levels, model_value, ok_script, run_simple,
    },
    provider_support::{context, message},
};

fn compat(model: &Model) -> Value {
    model_value(model)
        .get("compat")
        .cloned()
        .unwrap_or(Value::Null)
}

fn anthropic_messages_models() -> Vec<(String, std::sync::Arc<Model>)> {
    get_builtin_providers()
        .into_iter()
        .flat_map(|provider| {
            get_builtin_models(provider)
                .into_iter()
                .filter(|model| model.api == "anthropic-messages")
                .map(move |model| (format!("{provider}/{}", model.id), model))
        })
        .collect()
}

fn probe_priority(model: &Model) -> f64 {
    let id = model.id.to_lowercase();
    let cost = model.cost.rates.input + model.cost.rates.output;
    let mut priority = cost;
    if id.contains("haiku") && (id.contains("4-5") || id.contains("4.5")) {
        priority -= 1000.0;
    } else if id.contains("sonnet") && (id.contains("4-") || id.contains("4.")) {
        priority -= 750.0;
    } else if id.contains("claude") && (id.contains("4-") || id.contains("4.")) {
        priority -= 500.0;
    }
    priority
}

fn one_case_per_provider(cases: Vec<(String, std::sync::Arc<Model>)>) -> Vec<String> {
    let mut by_provider: std::collections::BTreeMap<String, Vec<(String, std::sync::Arc<Model>)>> =
        Default::default();
    for case in cases {
        by_provider
            .entry(case.1.provider.clone())
            .or_default()
            .push(case);
    }
    by_provider
        .into_values()
        .map(|mut cases| {
            cases.sort_by(|a, b| {
                probe_priority(&a.1)
                    .total_cmp(&probe_priority(&b.1))
                    .then_with(|| a.1.id.cmp(&b.1.id))
            });
            cases.remove(0).0
        })
        .collect()
}

#[test]
fn covers_every_generated_anthropic_messages_model() {
    let cases = anthropic_messages_models();
    let names: BTreeSet<String> = cases.iter().map(|(name, _)| name.clone()).collect();
    assert!(!names.is_empty());
    assert_eq!(
        names.len(),
        cases.len(),
        "model names must be unique per provider"
    );
    let expected: BTreeSet<String> = get_builtin_providers()
        .into_iter()
        .flat_map(|provider| {
            get_builtin_models(provider)
                .into_iter()
                .filter(|model| model.api == "anthropic-messages")
                .map(move |model| format!("{provider}/{}", model.id))
        })
        .collect();
    assert_eq!(names, expected);

    let probes = one_case_per_provider(cases.clone());
    let providers: BTreeSet<String> = cases
        .iter()
        .map(|(_, model)| model.provider.clone())
        .collect();
    assert_eq!(probes.len(), providers.len());
    let eager: Vec<_> = cases
        .into_iter()
        .filter(|(_, model)| compat(model)["supportsEagerToolInputStreaming"] != json!(false))
        .collect();
    assert!(!one_case_per_provider(eager).is_empty());
}

fn thinking_history(
    signature: &str,
    thinking: &str,
    provider: &str,
    model: &str,
    answer: bool,
) -> pixy_ai::types::TranscriptContext {
    let mut content =
        vec![json!({"type": "thinking", "thinking": thinking, "thinkingSignature": signature})];
    if answer {
        content.push(json!({"type": "text", "text": "answer"}));
    }
    context(
        vec![
            message(json!({"role": "user", "content": "first"})),
            message(json!({
                "role": "assistant", "content": content, "provider": provider,
                "api": "anthropic-messages", "model": model, "stopReason": "stop",
                "usage": {
                    "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
                },
            })),
            message(json!({"role": "user", "content": "second"})),
        ],
        vec![],
    )
}

async fn capture(model: &Model, context: pixy_ai::types::TranscriptContext) -> Outcome {
    run_simple(model, context, json!({"apiKey": "fake-key"}), ok_script()).await
}

fn assistant_content(outcome: &Outcome) -> Value {
    outcome.payload["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant")["content"]
        .clone()
}

#[test]
fn allows_empty_thinking_signatures_for_every_vercel_ai_gateway_model() {
    let models = get_builtin_models("vercel-ai-gateway");
    assert!(!models.is_empty());
    assert!(
        models
            .iter()
            .all(|model| compat(model)["allowEmptySignature"] == json!(true))
    );
}

#[tokio::test]
async fn preserves_unsigned_thinking_for_fireworks_models() {
    for id in [
        "accounts/fireworks/models/deepseek-v4p1-flash",
        "accounts/fireworks/models/qwen3p8-max",
        "accounts/fireworks/models/qwen3p8-2p4t-a95b",
        "accounts/fireworks/models/ember-1",
    ] {
        let model = builtin("fireworks", id);
        assert_eq!(compat(&model)["allowEmptySignature"], json!(true), "{id}");
        let outcome = capture(
            &model,
            thinking_history("", "internal reasoning", "fireworks", id, true),
        )
        .await;
        assert_eq!(
            assistant_content(&outcome),
            json!([
                {"type": "thinking", "thinking": "internal reasoning", "signature": ""},
                {"type": "text", "text": "answer"},
            ]),
            "{id}"
        );
    }
}

fn off_level(model: &Model) -> Option<Value> {
    level_map(model).get("off").cloned()
}

#[test]
fn generates_exact_model_and_transport_gates() {
    let direct = builtin("anthropic", "claude-fable-5-1");
    let open_router = builtin("openrouter", "anthropic/claude-fable-5.1");
    let unsupported = builtin("anthropic", "claude-opus-4-8");
    assert_eq!(compat(&direct)["supportsMidConvoEffort"], json!(true));
    assert_eq!(off_level(&direct), Some(Value::Null));
    assert_eq!(open_router.api, "anthropic-messages");
    assert_eq!(open_router.base_url, "https://openrouter.ai/api");
    assert_eq!(compat(&open_router)["supportsMidConvoEffort"], json!(true));
    assert!(
        compat(&unsupported)
            .get("supportsMidConvoEffort")
            .is_none_or(Value::is_null)
    );
    assert!(
        compat(&builtin("openrouter", "anthropic/claude-opus-5"))
            .get("supportsMidConvoEffort")
            .is_none_or(Value::is_null)
    );
    assert!(
        compat(&builtin("anthropic", "claude-opus-5"))
            .get("allowedFallbackModels")
            .is_none_or(Value::is_null)
    );
}

#[test]
fn supports_off_only_on_managed_models_that_accept_disabled_thinking() {
    for id in ["claude-opus-5", "claude-haiku-5-5"] {
        let model = builtin("anthropic", id);
        assert_eq!(
            compat(&model)["supportsMidConvoEffort"],
            json!(true),
            "{id}"
        );
        assert_ne!(off_level(&model), Some(Value::Null), "{id}");
    }
    for id in [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-fable-5-1",
        "claude-fable-5-2",
    ] {
        assert_eq!(
            off_level(&builtin("anthropic", id)),
            Some(Value::Null),
            "{id}"
        );
    }
}

#[test]
fn gates_fable_5_2_like_fable_5_1_and_keeps_only_fallbacks_that_accept_per_message_effort() {
    let direct = builtin("anthropic", "claude-fable-5-2");
    assert_eq!(compat(&direct)["supportsMidConvoEffort"], json!(true));
    assert_eq!(
        compat(&direct)["supportsMidConvoSystemMessages"],
        json!(true)
    );
    let map = level_map(&direct);
    assert_eq!(map["xhigh"], "xhigh");
    assert_eq!(map["max"], "max");
    let fallbacks = compat(&direct)["allowedFallbackModels"].clone();
    let models: Vec<&str> = fallbacks
        .as_array()
        .expect("fallbacks")
        .iter()
        .map(|fallback| fallback["model"].as_str().expect("model"))
        .collect();
    assert_eq!(models, ["claude-opus-5"]);
    assert_eq!(
        compat(&builtin("openrouter", "anthropic/claude-fable-5.2"))["supportsMidConvoEffort"],
        json!(true)
    );
}

#[test]
fn does_not_offer_thinking_off_on_claude_sonnet_5_5_through_copilot() {
    let sonnet = builtin("github-copilot", "claude-sonnet-5.5");
    assert!(!levels(&sonnet).contains(&"off".to_owned()));
}

#[tokio::test]
async fn sends_managed_beta_features_for_managed_models() {
    let outcome = crate::completions_support::run_anthropic(
        &builtin("anthropic", "claude-fable-5-1"),
        context(
            vec![message(json!({"role": "user", "content": "Hello"}))],
            vec![],
        ),
        json!({}),
        ok_script(),
    )
    .await;
    let betas: Vec<&str> = outcome.payload["betas"]
        .as_array()
        .expect("betas")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(betas.contains(&"mid-conversation-output-config-2026-07-01"));
    assert!(betas.contains(&"thinking-binding-controls-2026-08-01"));
}
