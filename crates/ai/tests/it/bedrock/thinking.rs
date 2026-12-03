use pixy_ai::{
    models::get_supported_thinking_levels,
    types::{Model, ThinkingLevel},
};
use serde_json::{Value, json};

use super::{builtin, capture_payload, hello, with};

const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

fn adaptive_with_binding() -> Value {
    json!({"type": "adaptive", "display": "summarized", "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
}

fn level(name: &str) -> ThinkingLevel {
    serde_json::from_value(json!(name)).expect("level")
}

async fn fields(model: &Model, reasoning: Option<&str>, region: Option<&str>) -> Value {
    let payload = capture_payload(model, hello(), |options| {
        options.stream.cache_retention = None;
        options.reasoning = reasoning.map(level);
        options.region = region.map(str::to_owned);
    })
    .await;
    payload["additionalModelRequestFields"].clone()
}

fn opus_4_8() -> Model {
    with(
        &builtin("global.anthropic.claude-opus-4-6-v1"),
        "global.anthropic.claude-opus-4-8-v1",
        "Claude Opus 4.8 (Global)",
    )
}

#[tokio::test]
async fn uses_adaptive_thinking_for_new_claude_models_when_reasoning_is_enabled() {
    let models = [
        opus_4_8(),
        builtin("global.anthropic.claude-fable-5"),
        builtin("global.anthropic.claude-sonnet-5"),
        builtin("global.anthropic.claude-opus-5"),
        builtin("global.anthropic.claude-opus-5-5"),
    ];
    for model in models {
        let fields = fields(&model, Some("high"), None).await;
        assert_eq!(fields["thinking"], adaptive_with_binding(), "{}", model.id);
        assert_eq!(
            fields["output_config"],
            json!({"effort": "high"}),
            "{}",
            model.id
        );
        assert_eq!(
            fields["anthropic_beta"],
            json!([BINDING_BETA]),
            "{}",
            model.id
        );
    }
}

#[tokio::test]
async fn maps_xhigh_reasoning_to_effort_xhigh_for_native_models() {
    let models = [
        opus_4_8(),
        builtin("global.anthropic.claude-opus-5"),
        builtin("global.anthropic.claude-fable-5"),
    ];
    for model in models {
        let fields = fields(&model, Some("xhigh"), None).await;
        assert_eq!(fields["thinking"], adaptive_with_binding(), "{}", model.id);
        assert_eq!(
            fields["output_config"],
            json!({"effort": "xhigh"}),
            "{}",
            model.id
        );
    }
}

#[tokio::test]
async fn omits_block_binding_for_claude_4_6_models() {
    for id in [
        "global.anthropic.claude-opus-4-6-v1",
        "global.anthropic.claude-sonnet-4-6",
    ] {
        let fields = fields(&builtin(id), Some("high"), None).await;
        assert_eq!(
            fields["thinking"],
            json!({"type": "adaptive", "display": "summarized"}),
            "{id}"
        );
        assert!(fields.get("anthropic_beta").is_none(), "{id}");
    }
}

#[tokio::test]
async fn omits_display_for_gov_cloud_model_ids_on_non_adaptive_claude_thinking() {
    let base = builtin("us.anthropic.claude-sonnet-4-5-20250929-v1:0");
    let model = with(
        &base,
        "us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "Claude Sonnet 4.5 (GovCloud)",
    );
    let fields = fields(&model, Some("high"), None).await;
    assert_eq!(
        fields["thinking"],
        json!({"type": "enabled", "budget_tokens": 16384})
    );
    assert_eq!(
        fields["anthropic_beta"],
        json!(["interleaved-thinking-2025-05-14"])
    );
}

#[tokio::test]
async fn omits_display_for_gov_cloud_regions_on_adaptive_claude_thinking() {
    let fields = fields(&opus_4_8(), Some("high"), Some("us-gov-west-1")).await;
    assert_eq!(fields["thinking"], json!({"type": "adaptive"}));
    assert_eq!(fields["output_config"], json!({"effort": "high"}));
    assert!(fields.get("anthropic_beta").is_none());
}

#[tokio::test]
async fn sends_the_openai_reasoning_effort_table_for_gpt_models() {
    let table = [
        ("minimal", "low"),
        ("low", "low"),
        ("medium", "medium"),
        ("high", "high"),
        ("xhigh", "xhigh"),
        ("max", "max"),
    ];
    for (reasoning, effort) in table {
        for id in [
            "global.openai.gpt-6-sol",
            "us.openai.gpt-6-luna",
            "global.openai.gpt-5.6-sol",
        ] {
            let fields = fields(&builtin(id), Some(reasoning), None).await;
            assert_eq!(
                fields,
                json!({"reasoning": {"effort": effort}}),
                "{id} {reasoning}"
            );
        }
    }
}

#[tokio::test]
async fn sends_reasoning_effort_when_only_the_model_name_identifies_a_gpt_model() {
    let model = with(
        &builtin("global.openai.gpt-6-sol"),
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/my-profile",
        "GPT-6 Sol",
    );
    assert_eq!(
        fields(&model, Some("medium"), None).await,
        json!({"reasoning": {"effort": "medium"}})
    );
}

#[tokio::test]
async fn sends_flat_reasoning_effort_for_gpt_oss_clamped_to_high() {
    let model = builtin("openai.gpt-oss-120b-1:0");
    for (reasoning, effort) in [("minimal", "low"), ("medium", "medium"), ("xhigh", "high")] {
        assert_eq!(
            fields(&model, Some(reasoning), None).await,
            json!({"reasoning_effort": effort}),
            "{reasoning}"
        );
    }
}

#[tokio::test]
async fn sends_no_reasoning_fields_when_reasoning_is_off() {
    let fields = fields(&builtin("global.openai.gpt-6-sol"), None, None).await;
    assert!(fields.is_null());
}

#[tokio::test]
async fn offers_the_models_dev_effort_levels() {
    let all = ["off", "low", "medium", "high", "xhigh", "max"];
    let without_off = ["low", "medium", "high", "xhigh", "max"];
    for (id, expected) in [
        ("global.moonshotai.kimi-k3.1", all.as_slice()),
        ("us.moonshotai.kimi-k3.1", all.as_slice()),
        ("global.zai.glm-5.3", without_off.as_slice()),
    ] {
        let levels: Vec<Value> = get_supported_thinking_levels(&builtin(id))
            .into_iter()
            .map(|level| json!(level))
            .collect();
        let expected: Vec<Value> = expected.iter().map(|level| json!(level)).collect();
        assert_eq!(levels, expected, "{id}");
    }
}

#[tokio::test]
async fn sends_each_reasoning_level_as_flat_reasoning_effort() {
    for reasoning in ["low", "medium", "high", "xhigh", "max"] {
        for id in ["global.moonshotai.kimi-k3.1", "global.zai.glm-5.3"] {
            assert_eq!(
                fields(&builtin(id), Some(reasoning), None).await,
                json!({"reasoning_effort": reasoning}),
                "{id}"
            );
        }
    }
}

#[tokio::test]
async fn sends_reasoning_effort_none_when_reasoning_is_off_and_the_model_maps_off() {
    assert_eq!(
        fields(&builtin("us.moonshotai.kimi-k3.1"), None, None).await,
        json!({"reasoning_effort": "none"})
    );
}

#[tokio::test]
async fn sends_no_reasoning_effort_when_reasoning_is_off_and_the_model_hides_off() {
    assert!(
        fields(&builtin("us.zai.glm-5.3"), None, None)
            .await
            .is_null()
    );
}

#[tokio::test]
async fn sends_no_reasoning_effort_when_the_model_lists_no_effort_values() {
    let mut model = builtin("global.moonshotai.kimi-k3.1");
    model.thinking_level_map.clear();
    assert!(fields(&model, Some("medium"), None).await.is_null());
}

#[tokio::test]
async fn uses_adaptive_thinking_when_the_model_name_contains_the_model_name_but_the_arn_does_not() {
    let model = with(
        &builtin("global.anthropic.claude-opus-4-6-v1"),
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/my-profile",
        "Claude Opus 4.6",
    );
    let fields = fields(&model, Some("high"), None).await;
    assert_eq!(
        fields["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(fields["output_config"], json!({"effort": "high"}));
}

#[tokio::test]
async fn falls_back_to_fixed_budget_thinking_for_non_adaptive_claude_via_the_model_name() {
    let model = with(
        &builtin("us.anthropic.claude-sonnet-4-5-20250929-v1:0"),
        "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/my-profile",
        "Claude Sonnet 4.5",
    );
    let fields = fields(&model, Some("high"), None).await;
    assert_eq!(fields["thinking"]["type"], "enabled");
    assert!(fields["thinking"]["budget_tokens"].is_number());
    assert_eq!(
        fields["anthropic_beta"],
        json!(["interleaved-thinking-2025-05-14"])
    );
}
