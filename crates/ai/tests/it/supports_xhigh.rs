use serde_json::json;

use crate::completions_support::{assert_subset, builtin, level_map, levels, model_value};

fn assert_levels(provider: &str, id: &str, expected: &[&str]) {
    assert_eq!(levels(&builtin(provider, id)), expected, "{provider}/{id}");
}

fn has(provider: &str, id: &str, level: &str) -> bool {
    levels(&builtin(provider, id))
        .iter()
        .any(|name| name == level)
}

#[test]
fn includes_max_but_not_xhigh_for_anthropic_opus_4_6_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-opus-4-6", "max"));
    assert!(!has("anthropic", "claude-opus-4-6", "xhigh"));
}

#[test]
fn includes_xhigh_and_max_for_anthropic_opus_4_8_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-opus-4-8", "xhigh"));
    assert!(has("anthropic", "claude-opus-4-8", "max"));
}

#[test]
fn includes_xhigh_and_max_for_anthropic_opus_5_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-opus-5", "xhigh"));
    assert!(has("anthropic", "claude-opus-5", "max"));
}

#[test]
fn includes_claude_opus_5_5_with_its_always_on_effort_levels_and_official_pricing() {
    let model = builtin("anthropic", "claude-opus-5-5");
    assert_subset(
        &model_value(&model),
        &json!({
            "cost": {"input": 4, "output": 20, "cacheRead": 0.2, "cacheWrite": 5},
            "contextWindow": 1_000_000,
            "maxTokens": 128_000,
            "compat": {
                "forceAdaptiveThinking": true,
                "supportsMidConvoEffort": true,
                "supportsMidConvoSystemMessages": true,
                "supportsMidConvoToolChanges": true,
            },
        }),
        "model",
    );
    assert_levels(
        "anthropic",
        "claude-opus-5-5",
        &["low", "medium", "high", "xhigh", "max"],
    );
}

#[test]
fn includes_claude_sonnet_5_5_with_managed_effort_levels_and_official_pricing() {
    let model = builtin("anthropic", "claude-sonnet-5-5");
    assert_subset(
        &model_value(&model),
        &json!({
            "cost": {"input": 2, "output": 10, "cacheRead": 0.1, "cacheWrite": 2.5},
            "contextWindow": 1_000_000,
            "maxTokens": 128_000,
            "compat": {
                "forceAdaptiveThinking": true,
                "supportsMidConvoEffort": true,
                "supportsMidConvoSystemMessages": true,
                "supportsMidConvoToolChanges": true,
                "supportsTemperature": false,
            },
        }),
        "model",
    );
    assert_levels(
        "anthropic",
        "claude-sonnet-5-5",
        &["low", "medium", "high", "xhigh", "max"],
    );
}

#[test]
fn includes_max_but_not_xhigh_for_anthropic_sonnet_4_6_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-sonnet-4-6", "max"));
    assert!(!has("anthropic", "claude-sonnet-4-6", "xhigh"));
}

#[test]
fn includes_xhigh_and_max_for_anthropic_sonnet_5_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-sonnet-5", "xhigh"));
    assert!(has("anthropic", "claude-sonnet-5", "max"));
}

#[test]
fn includes_xhigh_and_max_but_not_off_for_anthropic_claude_fable_5_on_anthropic_messages_api() {
    assert!(has("anthropic", "claude-fable-5", "xhigh"));
    assert!(has("anthropic", "claude-fable-5", "max"));
    assert!(!has("anthropic", "claude-fable-5", "off"));
}

#[test]
fn does_not_include_xhigh_or_max_for_claude_haiku_4_5() {
    assert!(!has("anthropic", "claude-haiku-4-5", "xhigh"));
    assert!(!has("anthropic", "claude-haiku-4-5", "max"));
}

#[test]
fn includes_xhigh_for_openai_codex_models() {
    for id in [
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-6-astra",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
    ] {
        assert!(has("openai-codex", id, "xhigh"), "{id}");
    }
}

#[test]
fn includes_xhigh_and_max_for_openai_models() {
    for id in [
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "gpt-5.6-luna",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-6.1-terra",
    ] {
        assert_levels(
            "openai",
            id,
            &["off", "low", "medium", "high", "xhigh", "max"],
        );
    }
}

#[test]
fn does_not_support_off_for_gpt_6_1_sol_and_gpt_6_2() {
    for id in ["gpt-6.1-sol", "gpt-6.2-astra", "gpt-6.2-sol"] {
        for (provider, expected) in [
            ("openai", vec!["low", "medium", "high", "xhigh", "max"]),
            ("azure", vec!["low", "medium", "high", "xhigh", "max"]),
            (
                "openai-codex",
                vec!["minimal", "low", "medium", "high", "xhigh", "max"],
            ),
        ] {
            let model = builtin(provider, id);
            assert_eq!(levels(&model), expected, "{provider}/{id}");
            assert_eq!(level_map(&model)["off"], json!(null), "{provider}/{id}");
        }
    }
}

#[test]
fn supports_off_but_not_minimal_for_gpt_6_1_terra() {
    for provider in ["openai", "azure", "openai-codex"] {
        let map = level_map(&builtin(provider, "gpt-6.1-terra"));
        assert_eq!(map["off"], "none", "{provider}");
        let minimal = if provider == "openai-codex" {
            json!("low")
        } else {
            json!(null)
        };
        assert_eq!(map["minimal"], minimal, "{provider}");
    }
}

#[test]
fn includes_official_metadata_for_openai_and_codex_models() {
    let cases = [
        ("gpt-6-sol", [2.0, 10.0, 0.2, 2.5], 272000),
        ("gpt-6-luna", [0.1, 0.5, 0.01, 0.125], 272000),
        ("gpt-6.1-sol", [2.0, 10.0, 0.1, 2.5], 500000),
        ("gpt-6.1-terra", [1.0, 5.0, 0.05, 1.25], 500000),
        ("gpt-6.2-astra", [8.0, 40.0, 0.4, 10.0], 272000),
        ("gpt-6.2-sol", [2.0, 10.0, 0.1, 2.5], 500000),
    ];
    for (id, [input, output, cache_read, cache_write], codex_window) in cases {
        for provider in ["openai", "openai-codex"] {
            let window = if provider == "openai-codex" {
                codex_window
            } else {
                272000
            };
            assert_subset(
                &model_value(&builtin(provider, id)),
                &json!({
                    "input": ["text", "image"],
                    "cost": {
                        "input": input, "output": output, "cacheRead": cache_read, "cacheWrite": cache_write,
                        "tiers": [{
                            "inputTokensAbove": 272000,
                            "input": input * 2.0,
                            "output": output * 1.5,
                            "cacheRead": cache_read * 2.0,
                            "cacheWrite": cache_write * 2.0,
                        }],
                    },
                    "contextWindow": window,
                    "maxTokens": 128000,
                    "compat": {
                        "supportsAdditionalTools": true,
                        "supportsMidConvoSystemMessages": true,
                        "supportsOpenAIGrammarTools": true,
                        "supportsToolSearch": true,
                    },
                }),
                &format!("{provider}/{id}"),
            );
        }
    }
}

#[test]
fn uses_the_azure_foundry_1_05m_context_window() {
    for id in [
        "gpt-6-astra",
        "gpt-6-luna",
        "gpt-6-sol",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
    ] {
        assert_eq!(builtin("azure", id).context_window, 1_050_000, "{id}");
    }
}

#[test]
fn includes_only_medium_high_xhigh_for_open_ai_gpt_5_5_pro() {
    assert_levels("openai", "gpt-5.5-pro", &["medium", "high", "xhigh"]);
}

#[test]
fn includes_only_medium_high_xhigh_for_open_router_gpt_5_5_pro() {
    assert_levels(
        "openrouter",
        "openai/gpt-5.5-pro",
        &["medium", "high", "xhigh"],
    );
}

#[test]
fn includes_low_high_max_plus_off_for_deep_seek_v4_1_flash_on_the_deep_seek_provider() {
    assert_levels("deepseek", "deepseek-flash", &["off", "low", "high", "max"]);
}

#[test]
fn preserves_low_high_max_metadata_for_deep_seek_v4_1_flash_on_open_router() {
    assert_levels(
        "openrouter",
        "deepseek/deepseek-v4.1-flash",
        &["off", "low", "high", "max"],
    );
}

#[test]
fn preserves_low_high_max_metadata_for_deep_seek_v4_1_flash_on_opencode_go() {
    assert_levels(
        "opencode-go",
        "deepseek-v4.1-flash",
        &["low", "high", "max"],
    );
}

#[test]
fn excludes_thinking_off_for_moonshot_kimi_k2_7_code_models() {
    for provider in ["moonshotai", "moonshotai-cn"] {
        assert_levels(
            provider,
            "kimi-k2.7-code",
            &["minimal", "low", "medium", "high"],
        );
    }
}

#[test]
fn uses_the_verified_effort_options_for_kimi_k3() {
    for provider in ["moonshotai", "moonshotai-cn"] {
        assert_levels(provider, "kimi-k3", &["low", "high", "max"]);
    }
}

#[test]
fn includes_only_low_high_max_for_kimi_coding_k3() {
    assert_levels("kimi-coding", "k3", &["low", "high", "max"]);
}

#[test]
fn excludes_off_for_always_thinking_kimi_coding_highspeed() {
    assert!(!has("kimi-coding", "kimi-for-coding-highspeed", "off"));
}

#[test]
fn includes_only_high_for_open_code_grok_build() {
    assert_levels("opencode", "grok-build-0.1", &["high"]);
}

#[test]
fn includes_only_high_xhigh_plus_off_for_deep_seek_v4_flash_on_open_router() {
    assert_levels(
        "openrouter",
        "deepseek/deepseek-v4-flash",
        &["off", "high", "xhigh"],
    );
}

#[test]
fn includes_max_but_not_xhigh_for_open_router_opus_4_6_openai_completions_api() {
    assert!(has("openrouter", "anthropic/claude-opus-4.6", "max"));
    assert!(!has("openrouter", "anthropic/claude-opus-4.6", "xhigh"));
}

#[test]
fn includes_xhigh_and_max_for_bedrock_claude_opus_5() {
    assert!(has(
        "amazon-bedrock",
        "global.anthropic.claude-opus-5",
        "xhigh"
    ));
    assert!(has(
        "amazon-bedrock",
        "global.anthropic.claude-opus-5",
        "max"
    ));
}

#[test]
fn includes_xhigh_but_not_off_or_max_for_xai_grok_4_6() {
    assert_levels("xai", "grok-4.6", &["low", "medium", "high", "xhigh"]);
}

#[test]
fn includes_xhigh_and_max_but_not_off_for_bedrock_claude_fable_5() {
    assert!(has(
        "amazon-bedrock",
        "global.anthropic.claude-fable-5",
        "xhigh"
    ));
    assert!(has(
        "amazon-bedrock",
        "global.anthropic.claude-fable-5",
        "max"
    ));
    assert!(!has(
        "amazon-bedrock",
        "global.anthropic.claude-fable-5",
        "off"
    ));
}
