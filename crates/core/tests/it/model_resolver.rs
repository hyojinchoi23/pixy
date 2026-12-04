use crate::support;

use std::sync::Arc;

use pixy_ai::{
    providers::registration::builtin_default_models,
    types::ThinkingLevel::{self, High, Low, Max, Medium, Minimal, Off, Xhigh},
};
use pixy_core::core::{
    model_config::ConfiguredModel,
    model_resolver::{
        InitialModelOptions, ModelReferenceRequest, ModelReferenceResult, ModelScopeDiagnosticCode,
        ResolveCliModelOptions, ThinkingSuffix, default_model_id, find_initial_model,
        resolve_cli_model, resolve_model_reference, resolve_model_scope_with_diagnostics,
    },
    model_runtime::ModelRuntime,
};
use serde_json::Value;
use support::{environment, model, model_value, runtime};
use tempfile::tempdir;

fn reference_case(index: usize) {
    let input: Value =
        serde_json::from_str(include_str!("../fixtures/model_resolver_references.json")).unwrap();
    let mut models: Vec<_> = input["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            Arc::new(model(model_value(
                entry[0].as_str().unwrap(),
                entry[1].as_str().unwrap(),
            )))
        })
        .collect();
    let case = &input["cases"][index];
    let expected = &case["expected"];
    for _ in 0..2 {
        let result = resolve_model_reference(
            ModelReferenceRequest {
                text: case["text"].as_str().unwrap(),
                provider: case["provider"].as_str(),
                thinking_suffix: match case["thinkingSuffix"].as_str() {
                    Some("none") => ThinkingSuffix::None,
                    Some("lenient") => ThinkingSuffix::Lenient,
                    _ => ThinkingSuffix::Strict,
                },
                fuzzy: case["fuzzy"].as_bool().unwrap_or(true),
            },
            &models,
            |provider| {
                case["usable"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == provider))
            },
        );
        match result {
            ModelReferenceResult::Resolved {
                model,
                thinking_level,
                warning,
            } => {
                assert_eq!(
                    expected["model"],
                    format!("{}/{}", model.provider, model.id)
                );
                assert_eq!(
                    expected["thinkingLevel"],
                    serde_json::to_value(thinking_level).unwrap()
                );
                match expected["warning"].as_str() {
                    Some(expected) => assert!(warning.unwrap().contains(expected)),
                    None => assert_eq!(warning, None),
                }
            }
            ModelReferenceResult::Ambiguous {
                candidates,
                usable_count,
                ..
            } => {
                let mut actual: Vec<_> = candidates
                    .iter()
                    .map(|m| format!("{}/{}", m.provider, m.id))
                    .collect();
                actual.sort_unstable();
                assert_eq!(serde_json::to_value(actual).unwrap(), expected["ambiguous"]);
                assert_eq!(
                    usable_count,
                    expected["usableCount"].as_u64().unwrap() as usize
                );
            }
            ModelReferenceResult::NotFound { .. } => assert_eq!(expected, "not-found"),
        }
        models.reverse();
    }
}

#[test]
fn exact_id() {
    reference_case(0);
}

#[test]
fn exact_id_is_case_insensitive() {
    reference_case(1);
}

#[test]
fn fuzzy_prefers_aliases_over_dated_ids() {
    reference_case(2);
}

#[test]
fn thinking_suffix() {
    reference_case(3);
}

#[test]
fn colon_in_a_literal_id_is_not_a_thinking_suffix() {
    reference_case(4);
}

#[test]
fn provider_prefix_colon_id_and_thinking_suffix() {
    reference_case(5);
}

#[test]
fn provider_id_containing_a_slash() {
    reference_case(6);
}

#[test]
fn provider_id_containing_a_slash_with_thinking_suffix() {
    reference_case(7);
}

#[test]
fn raw_id_wins_when_the_provider_prefix_names_no_matching_model() {
    reference_case(8);
}

#[test]
fn fuzzy_searches_the_prefixed_provider_first() {
    reference_case(9);
}

#[test]
fn strict_keeps_an_invalid_suffix_in_the_id() {
    reference_case(10);
}

#[test]
fn lenient_drops_an_invalid_suffix_with_a_warning() {
    reference_case(11);
}

#[test]
fn lenient_invalid_outer_suffix_discards_the_inner_thinking_level() {
    reference_case(12);
}

#[test]
fn none_keeps_the_suffix_in_the_id() {
    reference_case(13);
}

#[test]
fn exact_only_skips_fuzzy_matches() {
    reference_case(14);
}

#[test]
fn empty_text() {
    reference_case(15);
}

#[test]
fn sole_usable_provider_wins() {
    reference_case(16);
}

#[test]
fn no_usable_provider_is_ambiguous_instead_of_falling_through_to_fuzzy() {
    reference_case(17);
}

#[test]
fn several_usable_providers_are_ambiguous() {
    reference_case(18);
}

#[test]
fn thinking_suffix_does_not_change_provider_selection() {
    reference_case(19);
}

#[test]
fn thinking_suffix_does_not_bypass_ambiguity() {
    reference_case(20);
}

#[test]
fn provider_prefix_without_a_direct_model_selects_the_usable_raw_id() {
    reference_case(21);
}

#[test]
fn usable_qualified_match_beats_a_usable_raw_id() {
    reference_case(22);
}

#[test]
fn usable_raw_id_beats_an_unusable_qualified_match() {
    reference_case(23);
}

#[test]
fn unusable_qualified_match_is_kept_when_nothing_is_usable() {
    reference_case(24);
}

#[test]
fn named_provider_s_usable_fuzzy_match_beats_a_raw_id_elsewhere() {
    reference_case(25);
}

#[test]
fn usable_raw_id_beats_the_named_provider_s_unusable_fuzzy_match() {
    reference_case(26);
}

#[test]
fn named_provider_s_fuzzy_match_is_kept_when_nothing_is_usable() {
    reference_case(27);
}

#[test]
fn named_provider_s_literal_id_beats_its_fuzzy_matches() {
    reference_case(28);
}

#[test]
fn fuzzy_prefers_usable_providers() {
    reference_case(29);
}

#[test]
fn fuzzy_id_tie_across_usable_providers_is_ambiguous() {
    reference_case(30);
}

#[test]
fn fuzzy_id_tie_resolves_to_the_sole_usable_provider() {
    reference_case(31);
}

#[test]
fn explicit_provider_ignores_usable_providers_elsewhere() {
    reference_case(32);
}

#[test]
fn explicit_provider_accepts_its_own_prefix() {
    reference_case(33);
}

#[test]
fn explicit_provider_allows_fuzzy_matches() {
    reference_case(34);
}

#[test]
fn explicit_provider_never_leaves_the_provider() {
    reference_case(35);
}

fn all_models() -> Vec<ConfiguredModel> {
    [
        ("anthropic", "claude-sonnet-4-5"),
        ("openai", "gpt-4o"),
        ("openrouter", "qwen/qwen3-coder:exacto"),
        ("openrouter", "openai/gpt-4o:extended"),
    ]
    .into_iter()
    .map(|(provider, id)| model(model_value(provider, id)))
    .collect()
}

async fn available_runtime(models: Vec<ConfiguredModel>) -> ModelRuntime {
    let dir = tempdir().unwrap();
    let env = environment(dir.path(), []);
    let mut runtime = runtime(&env, None, Some(models)).await;
    let providers: Vec<_> = runtime
        .get_providers()
        .map(|provider| provider.id.clone())
        .collect();
    for provider in providers {
        runtime.set_runtime_api_key(&provider, "test-key".to_owned());
    }
    runtime
}

#[tokio::test]
async fn returns_scoped_models_and_structured_diagnostics() {
    use ModelScopeDiagnosticCode::{InvalidThinkingLevel, NoMatch};
    let mut runtime = available_runtime(all_models()).await;
    let result = resolve_model_scope_with_diagnostics(
        &[
            "sonnet:high".into(),
            "gpt-4o:invalid".into(),
            "missing".into(),
        ],
        &mut runtime,
        Default::default(),
    )
    .await
    .unwrap();
    let scoped: Vec<_> = result
        .scoped_models
        .iter()
        .map(|item| (item.model.id.as_str(), item.thinking_level))
        .collect();
    assert_eq!(
        scoped,
        [("claude-sonnet-4-5", Some(High)), ("gpt-4o", None)]
    );
    let diagnostics: Vec<_> = result
        .diagnostics
        .iter()
        .map(|item| (item.code, item.pattern.as_str(), item.message.as_str()))
        .collect();
    assert_eq!(
        diagnostics,
        [
            (
                InvalidThinkingLevel,
                "gpt-4o:invalid",
                "Invalid thinking level \"invalid\" in pattern \"gpt-4o:invalid\". Using default instead."
            ),
            (NoMatch, "missing", "No models match pattern \"missing\""),
        ]
    );
}

#[tokio::test]
async fn adds_every_matching_provider_with_a_warning() {
    let result = all_models()
        .into_iter()
        .chain([
            model(model_value("azure", "gpt-4o")),
            model(model_value("openai-codex", "gpt-4o-mini")),
        ])
        .collect();
    let mut runtime = available_runtime(result).await;
    for (pattern, level) in [("gpt-4o:high", Some(High)), ("GPT-4o", None)] {
        let result = resolve_model_scope_with_diagnostics(
            &[pattern.into()],
            &mut runtime,
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(result.scoped_models.len(), 2);
        for provider in ["openai", "azure"] {
            assert!(
                result
                    .scoped_models
                    .iter()
                    .any(|item| item.model.provider == provider
                        && item.model.id == "gpt-4o"
                        && item.thinking_level == level)
            );
        }
        assert_eq!(result.diagnostics.len(), 1);
        let diagnostic = &result.diagnostics[0];
        assert_eq!(diagnostic.code, ModelScopeDiagnosticCode::Ambiguous);
        assert_eq!(diagnostic.pattern, pattern);
        assert_eq!(
            diagnostic.message,
            format!(
                "Pattern \"{pattern}\" matches several providers: azure, openai. Use provider/id to choose one."
            )
        );
    }
}

async fn bracketed_scope(suffix: &str, level: Option<ThinkingLevel>) {
    let mut models = all_models();
    models.push(model(model_value("custom", "bracketed-model[1m]")));
    let mut runtime = available_runtime(models).await;
    let result = resolve_model_scope_with_diagnostics(
        &[format!("custom/bracketed-model[1m]{suffix}")],
        &mut runtime,
        Default::default(),
    )
    .await
    .unwrap();
    assert!(result.diagnostics.is_empty());
    assert_eq!(result.scoped_models.len(), 1);
    assert_eq!(result.scoped_models[0].model.id, "bracketed-model[1m]");
    assert_eq!(result.scoped_models[0].thinking_level, level);
}

#[tokio::test]
async fn resolves_bracketed_model_ids_before_glob_matching() {
    bracketed_scope("", None).await;
}

#[tokio::test]
async fn resolves_bracketed_model_ids_with_thinking_before_glob_matching() {
    bracketed_scope(":high", Some(High)).await;
}

#[tokio::test]
async fn does_not_strip_invalid_suffix_in_cli_model() {
    let runtime = available_runtime(all_models()).await;
    let result = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_provider: Some("openai"),
            cli_model: Some("gpt-4o:extended"),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.model.provider, "openai");
    assert_eq!(result.model.id, "gpt-4o:extended");
}

#[tokio::test]
async fn cli_model_keeps_alias_date_and_provider_prefix_resolution() {
    let runtime = available_runtime(
        [
            ("sandbox", "sample-pro-20261204"),
            ("sandbox", "sample-pro"),
            ("other", "sample-z"),
        ]
        .into_iter()
        .map(|(provider, id)| model(model_value(provider, id)))
        .collect(),
    )
    .await;
    for (input, id, level) in [
        ("sandbox/sample", "sample-pro", None),
        (
            "sandbox/sample-pro-20261204:high",
            "sample-pro-20261204",
            Some(High),
        ),
    ] {
        let result = resolve_cli_model(
            &runtime,
            ResolveCliModelOptions {
                cli_model: Some(input),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.model.provider, "sandbox");
        assert_eq!(result.model.id, id);
        assert_eq!(result.thinking_level, level);
        assert_eq!(result.warning, None);
    }
}

#[tokio::test]
async fn cli_custom_model_inherits_the_registered_default_before_the_first_model() {
    let first = model_value("openai", "first-model");
    let mut default = model_value("openai", "gpt-6.2-sol");
    default["baseUrl"] = "https://default.invalid".into();
    let runtime = available_runtime(vec![model(first), model(default)]).await;
    let result = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_model: Some("openai/custom-model"),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.model.base_url, "https://default.invalid");
    assert_eq!(result.model.id, "custom-model");
    assert_eq!(
        result.warning.as_deref(),
        Some("Model \"custom-model\" not found for provider \"openai\". Using custom model id.")
    );
}

#[tokio::test]
async fn custom_cli_model_for_explicit_provider_is_not_double_prefixed() {
    let runtime = available_runtime(all_models()).await;
    let result = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_provider: Some("openrouter"),
            cli_model: Some("openrouter/openai/ghost-model"),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.model.provider, "openrouter");
    assert_eq!(result.model.id, "openai/ghost-model");
}

#[tokio::test]
async fn returns_clear_error_when_no_models() {
    let runtime = available_runtime(Vec::new()).await;
    let error = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_provider: Some("openai"),
            cli_model: Some("gpt-4o"),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("No models available"));
}

async fn gateways(configured: bool) -> ModelRuntime {
    let dir = tempdir().unwrap();
    let env = environment(dir.path(), []);
    let models = [
        ("anthropic", "claude-sonnet-4-5"),
        ("openrouter", "anthropic/claude-opus-5.5"),
        ("vercel-ai-gateway", "anthropic/claude-opus-5.5"),
    ]
    .into_iter()
    .map(|(provider, id)| model(model_value(provider, id)))
    .collect();
    let mut runtime = runtime(&env, None, Some(models)).await;
    if configured {
        runtime.set_runtime_api_key("vercel-ai-gateway", "test-key".into());
    }
    runtime
}

#[tokio::test]
async fn selects_authenticated_gateway_with_or_without_thinking_suffix() {
    let runtime = gateways(true).await;
    for (text, thinking) in [
        ("anthropic/claude-opus-5.5", None),
        ("anthropic/claude-opus-5.5:high", Some(High)),
    ] {
        let result = resolve_cli_model(
            &runtime,
            ResolveCliModelOptions {
                cli_model: Some(text),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.model.provider, "vercel-ai-gateway");
        assert_eq!(result.thinking_level, thinking);
    }
}

#[tokio::test]
async fn reports_ambiguous_gateway_instead_of_choosing_catalog_order() {
    let runtime = gateways(false).await;
    let error = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_model: Some("anthropic/claude-opus-5.5"),
            ..Default::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains(
        "openrouter/anthropic/claude-opus-5.5, vercel-ai-gateway/anthropic/claude-opus-5.5"
    ));
    assert!(
        error.contains("No matching provider is authenticated. Use --provider or provider/model.")
    );
}

#[tokio::test]
async fn stored_credentials_do_not_choose_inline_api_key_provider() {
    let runtime = gateways(true).await;
    let error = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_model: Some("anthropic/claude-opus-5.5"),
            inline_api_key: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("--api-key does not choose a provider.")
    );
}

async fn custom_fallback(
    provider: Option<&str>,
    text: &str,
    explicit: Option<ThinkingLevel>,
    expected: &str,
    level: Option<ThinkingLevel>,
) -> bool {
    let mut models = all_models();
    let mut base = model_value("neuralwatt", "some-base-model");
    base["reasoning"] = Value::Bool(false);
    models.push(model(base));
    let runtime = available_runtime(models).await;
    let result = resolve_cli_model(
        &runtime,
        ResolveCliModelOptions {
            cli_provider: provider,
            cli_model: Some(text),
            cli_thinking: explicit,
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(result.model.provider, "neuralwatt");
    assert_eq!(result.model.id, expected);
    assert_eq!(result.thinking_level, level);
    result.model.reasoning
}

#[tokio::test]
async fn strips_thinking_suffix_from_custom_fallback() {
    assert!(
        custom_fallback(
            None,
            "neuralwatt/zai-org/GLM-5.1-FP8:high",
            None,
            "zai-org/GLM-5.1-FP8",
            Some(High)
        )
        .await
    );
}

#[tokio::test]
async fn custom_fallback_without_thinking_suffix() {
    custom_fallback(
        None,
        "neuralwatt/zai-org/GLM-5.1-FP8",
        None,
        "zai-org/GLM-5.1-FP8",
        None,
    )
    .await;
}

#[tokio::test]
async fn all_valid_thinking_levels_work_in_custom_fallback() {
    for (text, level) in [
        ("off", Off),
        ("minimal", Minimal),
        ("low", Low),
        ("medium", Medium),
        ("high", High),
        ("xhigh", Xhigh),
        ("max", Max),
    ] {
        custom_fallback(
            None,
            &format!("neuralwatt/zai-org/GLM-5.1-FP8:{text}"),
            None,
            "zai-org/GLM-5.1-FP8",
            Some(level),
        )
        .await;
    }
}

#[tokio::test]
async fn invalid_thinking_suffix_remains_part_of_custom_id() {
    custom_fallback(
        None,
        "neuralwatt/zai-org/GLM-5.1-FP8:banana",
        None,
        "zai-org/GLM-5.1-FP8:banana",
        None,
    )
    .await;
}

#[tokio::test]
async fn explicit_provider_strips_thinking_suffix_from_custom_id() {
    custom_fallback(
        Some("neuralwatt"),
        "zai-org/GLM-5.1-FP8:high",
        None,
        "zai-org/GLM-5.1-FP8",
        Some(High),
    )
    .await;
}

#[tokio::test]
async fn explicit_thinking_preserves_suffix_in_custom_id() {
    custom_fallback(
        None,
        "neuralwatt/zai-org/GLM-5.1-FP8:high",
        Some(Medium),
        "zai-org/GLM-5.1-FP8:high",
        None,
    )
    .await;
}

fn assert_defaults(expected: &[(&str, &str)]) {
    for (provider, id) in expected {
        assert_eq!(default_model_id(provider), Some(*id));
    }
}

#[test]
fn openai_defaults_track_current_models() {
    assert_defaults(&[("openai", "gpt-6.2-sol"), ("openai-codex", "gpt-6.2-sol")]);
}

#[test]
fn zai_minimax_cerebras_and_ant_ling_defaults_track_current_models() {
    assert_defaults(&[
        ("zai", "glm-5.3"),
        ("zai-coding-cn", "glm-5.3"),
        ("minimax", "MiniMax-M3"),
        ("minimax-cn", "MiniMax-M3"),
        ("cerebras", "gpt-oss-120b"),
        ("ant-ling", "Ling-3.1-flash"),
    ]);
}

#[tokio::test]
async fn built_in_chat_providers_have_defaults_in_generated_catalogs() {
    let dir = tempdir().unwrap();
    let runtime = runtime(&environment(dir.path(), []), None, None).await;
    for provider in runtime.get_providers() {
        let default = default_model_id(&provider.id);
        if provider.models.is_empty() {
            assert!(default.is_none(), "{} has no chat models", provider.id);
        } else {
            assert!(
                provider
                    .models
                    .iter()
                    .any(|model| Some(model.id.as_str()) == default),
                "{} default {default:?} should exist in its generated catalog",
                provider.id
            );
        }
    }
}

#[test]
fn ai_gateway_default_tracks_current_model() {
    assert_defaults(&[("vercel-ai-gateway", "zai/glm-5.3")]);
}

#[test]
fn anthropic_default_tracks_current_model() {
    assert_defaults(&[("anthropic", "claude-opus-5-5")]);
}

#[test]
fn xai_default_tracks_current_model() {
    assert_defaults(&[("xai", "grok-4.7")]);
}

#[test]
fn qwen_token_plan_individual_default_tracks_current_model() {
    assert_defaults(&[
        ("qwen-token-plan-individual", "qwen3.8-max"),
        ("qwen-token-plan-individual-cn", "qwen3.8-max"),
    ]);
}

#[tokio::test]
async fn initial_model_search_preserves_builtin_default_order() {
    let expected = [
        ("amazon-bedrock", "us.anthropic.claude-opus-5-5"),
        ("ant-ling", "Ling-3.1-flash"),
        ("anthropic", "claude-opus-5-5"),
        ("openai", "gpt-6.2-sol"),
        ("azure", "gpt-6.2-sol"),
        ("openai-codex", "gpt-6.2-sol"),
        ("nvidia", "nvidia/nemotron-3.5-super-vl-120b-a12b"),
        ("deepseek", "deepseek-v4-pro"),
        ("google", "gemini-4-argon"),
        ("google-vertex", "gemini-4-argon"),
        ("github-copilot", "gpt-6.1-sol"),
        ("openrouter", "moonshotai/kimi-k2.7-code"),
        ("vercel-ai-gateway", "zai/glm-5.3"),
        ("xai", "grok-4.7"),
        ("groq", "openai/gpt-oss-120b"),
        ("cerebras", "gpt-oss-120b"),
        ("zai", "glm-5.3"),
        ("zai-coding-cn", "glm-5.3"),
        ("mistral", "mistral-medium-latest"),
        ("minimax", "MiniMax-M3"),
        ("minimax-cn", "MiniMax-M3"),
        ("moonshotai", "kimi-k2.7-code"),
        ("moonshotai-cn", "kimi-k2.7-code"),
        ("huggingface", "moonshotai/Kimi-K2.7-Code"),
        ("fireworks", "accounts/fireworks/models/kimi-k3"),
        ("together", "moonshotai/Kimi-K3"),
        ("baseten", "zai-org/GLM-5.3"),
        ("opencode", "kimi-k3.1-pro"),
        ("opencode-go", "kimi-k3.1-pro"),
        ("kimi-coding", "kimi-for-coding"),
        ("meta", "muse-spark-1.3"),
        ("cloudflare-workers-ai", "@cf/zai-org/glm-5.3"),
        ("cloudflare-ai-gateway", "workers-ai/@cf/zai-org/glm-5.3"),
        ("qwen-token-plan", "qwen3.8-max"),
        ("qwen-token-plan-cn", "qwen3.8-max"),
        ("qwen-token-plan-individual", "qwen3.8-max"),
        ("qwen-token-plan-individual-cn", "qwen3.8-max"),
        ("xiaomi", "mimo-v2.6-pro"),
        ("xiaomi-token-plan-cn", "mimo-v2.6-pro"),
        ("xiaomi-token-plan-ams", "mimo-v2.6-pro"),
        ("xiaomi-token-plan-sgp", "mimo-v2.6-pro"),
    ];
    assert_defaults(&expected);
    assert_eq!(builtin_default_models().collect::<Vec<_>>(), expected);
    let dir = tempdir().unwrap();
    let env = crate::host_support::environment_from(dir.path(), dir.path(), Vec::new());
    let models = expected
        .iter()
        .rev()
        .map(|&(provider, id)| model(model_value(provider, id)))
        .collect();
    let mut runtime = runtime(&env, None, Some(models)).await;
    for (provider, _) in &expected {
        runtime.set_runtime_api_key(provider, "test-key".to_owned());
    }
    let selected: Vec<_> = (0..expected.len())
        .map_while(|_| {
            let (model, _) = find_initial_model(&runtime, InitialModelOptions::default())?;
            runtime.remove_runtime_api_key(&model.provider);
            Some(model)
        })
        .collect();
    let actual: Vec<_> = selected
        .iter()
        .map(|model| (model.provider.as_str(), model.id.as_str()))
        .collect();
    assert_eq!(actual, expected);
    assert!(find_initial_model(&runtime, InitialModelOptions::default()).is_none());
}

#[tokio::test]
async fn initial_model_selects_ai_gateway_default_when_available() {
    let runtime = available_runtime(vec![model(model_value(
        "vercel-ai-gateway",
        "anthropic/claude-opus-4-6",
    ))])
    .await;
    let (model, _) = find_initial_model(&runtime, InitialModelOptions::default()).unwrap();
    assert_eq!(model.provider, "vercel-ai-gateway");
    assert_eq!(model.id, "anthropic/claude-opus-4-6");
}

#[tokio::test]
async fn initial_model_ignores_unauthenticated_saved_default() {
    let mut runtime = available_runtime(
        [
            ("spark-two", "deepseek-v4-flash"),
            ("deepseek", "deepseek-v4-flash"),
        ]
        .into_iter()
        .map(|(provider, id)| model(model_value(provider, id)))
        .collect(),
    )
    .await;
    runtime.remove_runtime_api_key("deepseek");
    let (model, _) = find_initial_model(
        &runtime,
        InitialModelOptions {
            default_provider: Some("deepseek"),
            default_model_id: Some("deepseek-v4-flash"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(model.provider, "spark-two");
    assert_eq!(model.id, "deepseek-v4-flash");
}
