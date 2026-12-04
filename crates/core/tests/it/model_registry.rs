use crate::support;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use pixy_ai::{
    auth::types::{ApiKeyCredential, Credential},
    types::{Model, ThinkingLevel},
};
use pixy_core::core::{
    model_config::ConfiguredModel,
    model_registry::{ModelRegistry, ProviderConfigInput},
    model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
    provider_composer::{AuthSource, AuthStatus},
    session_environment::SessionEnvironment,
};
use serde_json::{Value, json};
use support::{environment, model, model_value, provider_config, runtime, storage};
use tempfile::{TempDir, tempdir};

const PROXY: &str = "https://my-proxy.example.com/v1";
const SONNET: &str = "anthropic/claude-sonnet-4.5";
const OPUS: &str = "anthropic/claude-opus-4.1";

struct Fixture {
    dir: TempDir,
    env: SessionEnvironment,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let env = environment(dir.path(), []);
        Self { dir, env }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("models.json")
    }

    fn write(&self, providers: &Value) {
        fs::write(self.path(), json!({"providers": providers}).to_string()).unwrap();
    }

    async fn runtime(&self) -> ModelRuntime {
        runtime(&self.env, Some(self.path()), None).await
    }

    async fn custom_runtime(&self) -> ModelRuntime {
        runtime(&self.env, Some(self.path()), Some(Vec::new())).await
    }

    fn config(&self, name: &str, revision: usize) {
        let configs: Value =
            serde_json::from_str(include_str!("../fixtures/model_registry_configs.json")).unwrap();
        self.write(configs[name].get(revision).unwrap());
    }
}

async fn configured(name: &str) -> (Fixture, ModelRuntime) {
    let fixture = Fixture::new();
    fixture.config(name, 0);
    let runtime = fixture.runtime().await;
    (fixture, runtime)
}

fn models_for(registry: &ModelRegistry<'_>, provider: &str) -> Vec<Arc<ConfiguredModel>> {
    registry
        .get_all()
        .into_iter()
        .filter(|model| model.provider == provider)
        .collect()
}

fn compat(registry: &ModelRegistry<'_>, provider: &str, id: &str) -> Value {
    serde_json::to_value(&registry.find(provider, id).unwrap().compat).unwrap()
}

async fn refresh(registry: &mut ModelRegistry<'_>) {
    registry.refresh(Default::default()).await.unwrap();
}

#[tokio::test]
async fn overriding_base_url_keeps_all_built_in_models() {
    let (_fixture, mut runtime) = configured("overriding baseUrl keeps all built-in models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let models = models_for(&registry, "anthropic");
    assert!(models.len() > 1);
    assert!(models.iter().any(|model| model.id.contains("claude")));
}

#[tokio::test]
async fn overriding_base_url_changes_url_on_all_built_in_models() {
    let (_fixture, mut runtime) =
        configured("overriding baseUrl changes URL on all built-in models").await;
    let registry = ModelRegistry::new(&mut runtime);
    for model in models_for(&registry, "anthropic") {
        assert_eq!(model.base_url, PROXY);
    }
}

async fn check_headers(name: &str, check_error: bool) {
    let (_fixture, mut runtime) = configured(name).await;
    let registry = ModelRegistry::new(&mut runtime);
    if check_error {
        assert!(registry.get_error().is_none());
    }
    for model in models_for(&registry, "anthropic") {
        let auth = registry.get_api_key_and_headers(&model).await.unwrap();
        assert_eq!(
            auth.headers["X-Custom-Header"].as_deref(),
            Some("custom-value")
        );
    }
}

#[tokio::test]
async fn overriding_headers_resolves_at_request_time() {
    check_headers("overriding headers resolves at request time", false).await;
}

#[tokio::test]
async fn headers_only_override_resolves_at_request_time() {
    check_headers("headers-only override resolves at request time", true).await;
}

#[tokio::test]
async fn unconfigured_compatibility_auth_includes_static_model_headers() {
    let fixture = Fixture::new();
    let mut runtime = fixture.runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    let mut model: Model = registry.get_all()[0].model.as_ref().clone();
    model.provider = "missing-provider".into();
    model
        .headers
        .insert("X-Static-Model".into(), Some("static-value".into()));
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(auth.headers, model.headers);
    assert!(auth.api_key.is_none() && auth.base_url.is_none() && auth.env.is_none());
}

#[tokio::test]
async fn base_url_only_override_does_not_affect_other_providers() {
    let (_fixture, mut runtime) =
        configured("baseUrl-only override does not affect other providers").await;
    let registry = ModelRegistry::new(&mut runtime);
    let models = models_for(&registry, "google");
    assert!(!models.is_empty());
    assert_ne!(models[0].base_url, PROXY);
}

#[tokio::test]
async fn can_mix_base_url_override_and_models_merge() {
    let (_fixture, mut runtime) = configured("can mix baseUrl override and models merge").await;
    let registry = ModelRegistry::new(&mut runtime);
    let anthropic = models_for(&registry, "anthropic");
    assert!(anthropic.len() > 1);
    assert_eq!(
        anthropic[0].base_url,
        "https://anthropic-proxy.example.com/v1"
    );
    let google = models_for(&registry, "google");
    assert!(google.len() > 1);
    assert!(google.iter().any(|model| model.id == "gemini-custom"));
}

#[tokio::test]
async fn refresh_picks_up_base_url_override_changes() {
    let name = "refresh() picks up baseUrl override changes";
    let (fixture, mut runtime) = configured(name).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        models_for(&registry, "anthropic")[0].base_url,
        "https://first-proxy.example.com/v1"
    );
    fixture.config(name, 1);
    refresh(&mut registry).await;
    assert_eq!(
        models_for(&registry, "anthropic")[0].base_url,
        "https://second-proxy.example.com/v1"
    );
}

#[tokio::test]
async fn built_in_provider_custom_models_inherit_api_and_base_url() {
    let (_fixture, mut runtime) = configured(
        "built-in provider custom models inherit api and baseUrl without explicit fields",
    )
    .await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    let model = registry
        .find("openrouter", "fake-provider/fake-model")
        .unwrap();
    assert_eq!(model.api, "openai-completions");
    assert_eq!(model.base_url, "https://openrouter.ai/api/v1");
}

#[tokio::test]
async fn custom_models_without_api_or_url_prefer_the_first_completions_template() {
    let provider = "template-provider";
    let models: Vec<_> = [
        ("first", "openai-responses", "https://first.invalid"),
        (
            "completions",
            "openai-completions",
            "https://completions.invalid",
        ),
        ("later", "openai-completions", "https://later.invalid"),
    ]
    .into_iter()
    .map(|(id, api, url)| {
        let mut value = model_value(provider, id);
        value["api"] = json!(api);
        value["baseUrl"] = json!(url);
        model(value)
    })
    .collect();
    let fixture = Fixture::new();
    fixture.write(&json!({provider: {"models": [{"id": "from-file"}]}}));
    let mut configured = runtime(&fixture.env, Some(fixture.path()), Some(models.clone())).await;
    let mut extended = runtime(&fixture.env, None, Some(models)).await;
    let config = ModelRegistry::new(&mut configured);
    let mut extension = ModelRegistry::new(&mut extended);
    extension
        .register_provider(
            provider,
            ProviderConfigInput {
                models: Some(vec![support::definition(json!({"id": "from-extension"}))]),
                ..Default::default()
            },
        )
        .unwrap();

    assert_eq!(config.get_error(), None);
    for model in [
        config.find(provider, "from-file").unwrap(),
        extension.find(provider, "from-extension").unwrap(),
    ] {
        assert_eq!(model.api, "openai-completions");
        assert_eq!(model.base_url, "https://completions.invalid");
    }
}

#[tokio::test]
async fn non_built_in_provider_custom_models_require_base_url() {
    let (_fixture, mut runtime) =
        configured("non-built-in provider custom models still require baseUrl").await;
    assert!(
        ModelRegistry::new(&mut runtime)
            .get_error()
            .unwrap()
            .contains("baseUrl")
    );
}

#[tokio::test]
async fn reports_every_provider_composition_error() {
    let (_fixture, mut runtime) = configured("reports every provider composition error").await;
    let error = ModelRegistry::new(&mut runtime).get_error().unwrap();
    assert!(error.contains("Provider \"broken-one\""));
    assert!(error.contains("Provider \"broken-two\""));
}

#[tokio::test]
async fn custom_provider_merges_with_built_in_models() {
    let (_fixture, mut runtime) =
        configured("custom provider with same name as built-in merges with built-in models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let models = models_for(&registry, "anthropic");
    assert!(models.len() > 1);
    assert!(models.iter().any(|model| model.id == "claude-custom"));
    assert!(models.iter().any(|model| model.id.contains("claude")));
}

#[tokio::test]
async fn custom_model_replaces_built_in_model_by_id() {
    let (_fixture, mut runtime) =
        configured("custom model with same id replaces built-in model by id").await;
    let registry = ModelRegistry::new(&mut runtime);
    let matches: Vec<_> = models_for(&registry, "openrouter")
        .into_iter()
        .filter(|model| model.id == SONNET)
        .collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].base_url, PROXY);
}

#[tokio::test]
async fn custom_provider_does_not_affect_other_built_in_providers() {
    let (_fixture, mut runtime) = configured(
        "custom provider with same name as built-in does not affect other built-in providers",
    )
    .await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(!models_for(&registry, "google").is_empty());
    assert!(!models_for(&registry, "openai").is_empty());
}

#[tokio::test]
async fn provider_base_url_applies_to_built_in_and_custom_models() {
    let (_fixture, mut runtime) =
        configured("provider-level baseUrl applies to both built-in and custom models").await;
    let registry = ModelRegistry::new(&mut runtime);
    for model in models_for(&registry, "anthropic") {
        assert_eq!(model.base_url, "https://merged-proxy.example.com/v1");
    }
}

#[tokio::test]
async fn provider_compat_applies_to_custom_models() {
    let (_fixture, mut runtime) =
        configured("provider-level compat applies to custom models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let compat = compat(&registry, "demo", "demo-model");
    assert_eq!(compat["supportsUsageInStreaming"], false);
    assert_eq!(compat["maxTokensField"], "max_tokens");
}

#[tokio::test]
async fn model_compat_overrides_provider_compat() {
    let (_fixture, mut runtime) =
        configured("model-level compat overrides provider-level compat for custom models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let compat = compat(&registry, "demo", "demo-model");
    assert_eq!(compat["supportsUsageInStreaming"], true);
    assert_eq!(compat["maxTokensField"], "max_completion_tokens");
}

#[tokio::test]
async fn provider_compat_applies_to_built_in_models() {
    let (_fixture, mut runtime) =
        configured("provider-level compat applies to built-in models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let models = models_for(&registry, "openrouter");
    assert!(!models.is_empty());
    for model in models {
        let compat = model.compat.as_ref().unwrap();
        assert_eq!(compat.supports_usage_in_streaming, Some(false));
        assert_eq!(compat.supports_strict_mode, Some(false));
    }
}

#[tokio::test]
async fn accepts_thinking_map_strict_mode_and_cache_control() {
    let (_fixture, mut runtime) = configured("model schema accepts thinkingLevelMap and compat schema accepts supportsStrictMode and cacheControlFormat").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    let found = registry.find("demo", "demo-model").unwrap();
    assert_eq!(
        json!(found.thinking_level_map),
        json!({"minimal":null, "high":"max"})
    );
    let compat = compat(&registry, "demo", "demo-model");
    assert_eq!(compat["supportsStrictMode"], false);
    assert_eq!(compat["cacheControlFormat"], "anthropic");
}

#[tokio::test]
async fn compat_accepts_chat_template_thinking_configuration() {
    let (_fixture, mut runtime) =
        configured("compat schema accepts chat template thinking configuration").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    let kwargs = compat(&registry, "demo", "kwargs-model");
    assert_eq!(kwargs["thinkingFormat"], "chat-template");
    assert_eq!(
        kwargs["chatTemplateKwargs"],
        json!({"preserve_thinking":true,"thinking":{"$var":"thinking.enabled"}})
    );
    let args = compat(&registry, "demo", "args-model");
    assert_eq!(args["thinkingFormat"], "baseten");
    assert_eq!(
        args["chatTemplateArgs"],
        json!({"enable_thinking":{"$var":"thinking.enabled"}})
    );
}

#[tokio::test]
async fn compat_accepts_anthropic_eager_tool_input_streaming() {
    let (_fixture, mut runtime) =
        configured("compat schema accepts Anthropic eager tool input streaming flag").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert_eq!(
        compat(&registry, "demo", "demo-model")["supportsEagerToolInputStreaming"],
        false
    );
}

#[tokio::test]
async fn custom_models_inherit_and_override_prompt_cache_key_mode() {
    let (_fixture, mut runtime) = configured(
        "custom models inherit and override prompt cache key mode independently of long retention",
    )
    .await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    for (id, mode) in [("inherited", "enabled"), ("disabled", "disabled")] {
        let compat = compat(&registry, "demo", id);
        assert_eq!(compat["promptCacheKeyMode"], mode);
        assert_eq!(compat["supportsLongCacheRetention"], false);
    }
}

#[tokio::test]
async fn compat_accepts_long_cache_retention_flag() {
    let (_fixture, mut runtime) =
        configured("compat schema accepts long cache retention flag").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert_eq!(
        compat(&registry, "demo", "demo-model")["supportsLongCacheRetention"],
        false
    );
}

#[tokio::test]
async fn model_base_url_overrides_provider_base_url() {
    let (_fixture, mut runtime) =
        configured("model-level baseUrl overrides provider-level baseUrl for custom models").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry
            .find("opencode-go", "minimax-m2.5")
            .unwrap()
            .base_url,
        "https://opencode.ai/zen/go"
    );
    assert_eq!(
        registry.find("opencode-go", "glm-5").unwrap().base_url,
        "https://opencode.ai/zen/go/v1"
    );
}

#[tokio::test]
async fn model_overrides_apply_alongside_model_definitions() {
    let (_fixture, mut runtime) =
        configured("modelOverrides still apply when provider also defines models").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(
        registry
            .find("openrouter", "custom/openrouter-model")
            .is_some()
    );
    assert_eq!(
        registry.find("openrouter", SONNET).unwrap().name,
        "Overridden Built-in Sonnet"
    );
}

#[tokio::test]
async fn refresh_reloads_merged_custom_models_from_disk() {
    let name = "refresh() reloads merged custom models from disk";
    let (fixture, mut runtime) = configured(name).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    assert!(registry.find("anthropic", "claude-custom").is_some());
    fixture.config(name, 1);
    refresh(&mut registry).await;
    assert!(registry.find("anthropic", "claude-custom").is_none());
    assert!(registry.find("anthropic", "claude-custom-2").is_some());
    assert!(
        models_for(&registry, "anthropic")
            .iter()
            .any(|model| model.id.contains("claude"))
    );
}

#[tokio::test]
async fn removing_custom_models_keeps_built_in_provider_models() {
    let name = "removing custom models from models.json keeps built-in provider models";
    let (fixture, mut runtime) = configured(name).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    assert!(registry.find("anthropic", "claude-custom").is_some());
    fixture.config(name, 1);
    refresh(&mut registry).await;
    assert!(registry.find("anthropic", "claude-custom").is_none());
    assert!(
        models_for(&registry, "anthropic")
            .iter()
            .any(|model| model.id.contains("claude"))
    );
}

#[tokio::test]
async fn override_applies_to_a_single_built_in_model() {
    let (_fixture, mut runtime) =
        configured("model override applies to a single built-in model").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry.find("openrouter", SONNET).unwrap().name,
        "Custom Sonnet Name"
    );
    assert_ne!(
        registry.find("openrouter", OPUS).unwrap().name,
        "Custom Sonnet Name"
    );
}

#[tokio::test]
async fn anthropic_override_replaces_allowed_fallback_metadata() {
    let (_fixture, mut runtime) =
        configured("Anthropic model override replaces allowed fallback metadata").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert_eq!(
        compat(&registry, "anthropic", "claude-fable-5")["allowedFallbackModels"],
        json!([
            {"provider":"anthropic","model":"claude-opus-5","cost":{"input":5.0,"output":25.0,"cacheRead":0.5,"cacheWrite":6.25}},
            {"provider":"anthropic","model":"claude-opus-4-8","cost":{"input":4.0,"output":20.0,"cacheRead":0.4,"cacheWrite":5.0}}
        ])
    );
}

#[tokio::test]
async fn empty_allowed_fallback_override_disables_server_side_fallback() {
    let (_fixture, mut runtime) =
        configured("empty allowed fallback model override disables server-side fallback").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert!(
        registry
            .find("anthropic", "claude-fable-5")
            .unwrap()
            .compat
            .as_ref()
            .unwrap()
            .allowed_fallback_models
            .is_empty()
    );
}

#[tokio::test]
async fn custom_models_and_model_overrides_carry_sampling_params() {
    let (_fixture, mut runtime) =
        configured("custom models and model overrides carry sampling params").await;
    let registry = ModelRegistry::new(&mut runtime);
    let custom = registry
        .find("openrouter", "custom/sampling-model")
        .unwrap();
    assert_eq!(
        json!(custom.sampling_params),
        json!({"temperature":1,"top_p":0.95,"top_k":0})
    );
    assert_eq!(
        json!(custom.sampling_params_by_thinking_level),
        json!({
            "low":{"temperature":0.5,"top_p":0.95,"top_k":20},"high":{"temperature":0.8},"max":{"temperature":1}
        })
    );
    let sonnet = registry.find("openrouter", SONNET).unwrap();
    assert_eq!(json!(sonnet.sampling_params), json!({"top_p":0.9}));
    assert_eq!(
        json!(sonnet.sampling_params_by_thinking_level),
        json!({"high":{"temperature":0.8}})
    );
    let opus = serde_json::to_value(registry.find("openrouter", OPUS).unwrap()).unwrap();
    assert!(opus.get("samplingParams").is_none());
    assert!(opus.get("samplingParamsByThinkingLevel").is_none());
}

#[tokio::test]
async fn model_and_override_carry_prompt_cache_lifetimes() {
    let (_fixture, mut runtime) =
        configured("custom model and model override carry prompt cache lifetimes").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    let cache = |provider, id| json!(registry.find(provider, id).unwrap().prompt_cache);
    assert_eq!(
        cache("openrouter", "custom/cached-model"),
        json!({"short":120})
    );
    assert_eq!(cache("openrouter", SONNET), json!({"short":300}));
    assert_eq!(cache("openrouter", OPUS), Value::Null);
    assert_eq!(
        cache("anthropic", "claude-sonnet-4-6"),
        json!({"short":300,"long":1800})
    );
}

#[tokio::test]
async fn model_override_deep_merges_image_resize_limits() {
    let (_fixture, mut runtime) =
        configured("model override deep-merges image resize limits").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert_eq!(
        json!(registry.find("test", "vision-model").unwrap().input_limits),
        json!({
            "maxRequestBytes": 32 * 1024 * 1024, "images": {
                "maxPerRequest":100,"resize":{"maxWidth":1568,"maxHeight":2000,"maxBytes":524288,"jpegQuality":75}
            }
        })
    );
}

#[tokio::test]
async fn model_override_with_openrouter_routing() {
    let (_fixture, mut runtime) = configured("model override with compat.openRouterRouting").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        compat(&registry, "openrouter", SONNET)["openRouterRouting"],
        json!({"only":["amazon-bedrock"]})
    );
}

#[tokio::test]
async fn supports_finish_reason_at_provider_and_model_levels() {
    let (_fixture, mut runtime) =
        configured("supportsFinishReason can be configured at provider and model levels").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        compat(&registry, "openrouter", SONNET)["supportsFinishReason"],
        false
    );
    assert_eq!(
        compat(&registry, "openrouter", OPUS)["supportsFinishReason"],
        true
    );
}

#[tokio::test]
async fn built_in_models_inherit_prompt_cache_key_support_unless_overridden() {
    let (_fixture, mut runtime) =
        configured("built-in models inherit prompt cache key support unless overridden").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(registry.get_error().is_none());
    assert_eq!(
        compat(&registry, "openai", "gpt-4o")["promptCacheKeyMode"],
        "enabled"
    );
    assert_eq!(
        compat(&registry, "openai", "gpt-4o-mini")["promptCacheKeyMode"],
        "disabled"
    );
}

#[tokio::test]
async fn model_override_deep_merges_compat_settings() {
    let (_fixture, mut runtime) = configured("model override deep merges compat settings").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        compat(&registry, "openrouter", SONNET)["openRouterRouting"],
        json!({"order":["anthropic","together"]})
    );
}

#[tokio::test]
async fn multiple_model_overrides_on_same_provider() {
    let (_fixture, mut runtime) = configured("multiple model overrides on same provider").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        compat(&registry, "openrouter", SONNET)["openRouterRouting"],
        json!({"only":["amazon-bedrock"]})
    );
    assert_eq!(
        compat(&registry, "openrouter", OPUS)["openRouterRouting"],
        json!({"only":["anthropic"]})
    );
}

#[tokio::test]
async fn model_override_combined_with_base_url_override() {
    let (_fixture, mut runtime) = configured("model override combined with baseUrl override").await;
    let registry = ModelRegistry::new(&mut runtime);
    let sonnet = registry.find("openrouter", SONNET).unwrap();
    let opus = registry.find("openrouter", OPUS).unwrap();
    assert_eq!(sonnet.base_url, PROXY);
    assert_eq!(sonnet.name, "Proxied Sonnet");
    assert_eq!(opus.base_url, PROXY);
    assert_ne!(opus.name, "Proxied Sonnet");
}

#[tokio::test]
async fn model_override_for_nonexistent_id_is_ignored() {
    let (_fixture, mut runtime) =
        configured("model override for non-existent model ID is ignored").await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(
        registry
            .find("openrouter", "nonexistent/model-id")
            .is_none()
    );
    assert!(registry.get_error().is_none());
}

#[tokio::test]
async fn model_override_can_change_cost_fields_partially() {
    let (_fixture, mut runtime) =
        configured("model override can change cost fields partially").await;
    let registry = ModelRegistry::new(&mut runtime);
    let sonnet = registry.find("openrouter", SONNET).unwrap();
    assert_eq!(sonnet.cost.rates.input, 99.0);
    assert_eq!(sonnet.cost.image_output, Some(60.0));
    assert!(sonnet.cost.rates.output > 0.0);
}

#[tokio::test]
async fn model_override_can_add_headers_at_request_time() {
    let (_fixture, mut runtime) =
        configured("model override can add headers at request time").await;
    let registry = ModelRegistry::new(&mut runtime);
    let model = registry.find("openrouter", SONNET).unwrap();
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(
        auth.headers["X-Custom-Model-Header"].as_deref(),
        Some("value")
    );
}

#[tokio::test]
async fn refresh_picks_up_model_override_changes() {
    let name = "refresh() picks up model override changes";
    let (fixture, mut runtime) = configured(name).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry.find("openrouter", SONNET).unwrap().name,
        "First Name"
    );
    fixture.config(name, 1);
    refresh(&mut registry).await;
    assert_eq!(
        registry.find("openrouter", SONNET).unwrap().name,
        "Second Name"
    );
}

#[tokio::test]
async fn removing_model_override_restores_built_in_values() {
    let name = "removing model override restores built-in values";
    let (fixture, mut runtime) = configured(name).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry.find("openrouter", SONNET).unwrap().name,
        "Custom Name"
    );
    fixture.config(name, 1);
    refresh(&mut registry).await;
    assert_ne!(
        registry.find("openrouter", SONNET).unwrap().name,
        "Custom Name"
    );
}

#[tokio::test]
async fn provider_display_name_resolves_registered_oauth_builtin_and_fallback_names() {
    let fixture = Fixture::new();
    let mut runtime = fixture.runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    for (id, expected) in [
        ("openai", "OpenAI"),
        ("github-copilot", "GitHub Copilot"),
        ("zai", "Z.AI"),
        ("unknown-provider", "unknown-provider"),
    ] {
        assert_eq!(registry.get_provider_display_name(id), expected);
    }
    registry
        .register_provider(
            "named-provider",
            ProviderConfigInput {
                name: Some("Named Provider".into()),
                ..provider_config(
                    "https://provider.test/v1",
                    "openai-completions",
                    &["named-model"],
                )
            },
        )
        .unwrap();
    assert_eq!(
        registry.get_provider_display_name("named-provider"),
        "Named Provider"
    );
    let mut config = provider_config(
        "https://provider.test/v1",
        "openai-completions",
        &["oauth-model"],
    );
    config.api_key = None;
    config.oauth = Some(oauth("OAuth Provider"));
    registry
        .register_provider("oauth-provider", config)
        .unwrap();
    assert_eq!(
        registry.get_provider_display_name("oauth-provider"),
        "OAuth Provider"
    );
}

fn oauth(name: &'static str) -> Arc<support::TestOAuth> {
    Arc::new(support::TestOAuth {
        name,
        subscription: false,
        refresh_signal: None,
    })
}

#[tokio::test]
async fn model_overrides_apply_to_dynamically_registered_models() {
    let fixture = Fixture::new();
    let provider = "extension-provider";
    let id = "extension-model";
    fixture.write(&json!({provider: {"modelOverrides": {id: {
        "name":"Overridden Extension Model", "reasoning":true,
        "thinkingLevelMap":{"off":null,"minimal":null,"low":null,"medium":null,"xhigh":"max"},
        "headers":{"x-model-override":"enabled"}
    }}}}));
    let mut runtime = fixture.custom_runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    registry
        .register_provider(
            provider,
            provider_config("https://provider.test/v1", "openai-completions", &[id]),
        )
        .unwrap();
    let model = registry.find(provider, id).unwrap();
    assert_eq!(model.name, "Overridden Extension Model");
    assert_eq!(
        json!(model.thinking_level_map),
        json!({"off":null,"minimal":null,"low":null,"medium":null,"xhigh":"max"})
    );
    let supported: Vec<_> = model.supported_thinking_levels().collect();
    assert_eq!(supported, [ThinkingLevel::High, ThinkingLevel::Xhigh]);
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(auth.headers["x-model-override"].as_deref(), Some("enabled"));
}

#[tokio::test]
async fn registration_treats_uppercase_key_and_headers_as_literals() {
    let fixture = Fixture::new();
    let env = environment(
        fixture.dir.path(),
        [
            ("CUSTOM_NAME", "env-CUSTOM_NAME"),
            ("BEARER", "env-BEARER"),
            ("MODEL_TOKEN", "env-MODEL_TOKEN"),
        ],
    );
    let mut runtime = runtime(&env, None, Some(Vec::new())).await;
    let mut registry = ModelRegistry::new(&mut runtime);
    let mut config = provider_config(
        "https://provider.test/v1",
        "openai-completions",
        &["demo-model"],
    );
    config.api_key = Some("CUSTOM_NAME".into());
    config.headers = Some([("Authorization".into(), "BEARER".into())].into());
    config.models.as_mut().unwrap()[0].fields.headers =
        Some([("x-model-token".into(), "MODEL_TOKEN".into())].into());
    registry
        .register_provider("literal-provider", config)
        .unwrap();
    assert_eq!(
        registry
            .get_api_key_for_provider("literal-provider")
            .await
            .as_deref(),
        Some("CUSTOM_NAME")
    );
    let model = registry.find("literal-provider", "demo-model").unwrap();
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(auth.api_key.as_deref(), Some("CUSTOM_NAME"));
    assert_eq!(
        json!(auth.headers),
        json!({"Authorization":"BEARER","x-model-token":"MODEL_TOKEN"})
    );
}

#[tokio::test]
async fn failed_registration_does_not_persist_invalid_stream_config() {
    let fixture = Fixture::new();
    let mut runtime = fixture.custom_runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    let error = registry
        .register_provider(
            "broken-provider",
            ProviderConfigInput {
                stream_simple: Some(Arc::new(|_, _, _| panic!("should not run"))),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(
        error,
        "Provider broken-provider: \"api\" is required when registering streamSimple."
    );
    refresh(&mut registry).await;
    assert!(registry.get_provider("broken-provider").is_none());
}

#[tokio::test]
async fn failed_registration_keeps_existing_provider_models() {
    let fixture = Fixture::new();
    let mut runtime = fixture.custom_runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    registry
        .register_provider(
            "demo-provider",
            provider_config(
                "https://provider.test/v1",
                "openai-completions",
                &["demo-model"],
            ),
        )
        .unwrap();
    assert!(registry.find("demo-provider", "demo-model").is_some());
    let mut invalid = provider_config(
        "https://provider.test/v2",
        "openai-completions",
        &["broken-model"],
    );
    invalid.api = None;
    let error = registry
        .register_provider("demo-provider", invalid)
        .unwrap_err();
    assert!(error.contains("Provider demo-provider, model broken-model: no \"api\" specified."));
    assert!(registry.find("demo-provider", "demo-model").is_some());
    refresh(&mut registry).await;
    assert!(registry.find("demo-provider", "demo-model").is_some());
}

#[tokio::test]
async fn unregister_removes_runtime_oauth_without_affecting_other_sessions() {
    let fixture = Fixture::new();
    let mut first = fixture.runtime().await;
    let second = fixture.runtime().await;
    first
        .register_provider(
            "anthropic",
            ProviderConfigInput {
                oauth: Some(oauth("Custom Anthropic OAuth")),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        first
            .get_registered_provider_config("anthropic")
            .unwrap()
            .oauth
            .as_ref()
            .unwrap()
            .name(),
        "Custom Anthropic OAuth"
    );
    assert!(second.get_registered_provider_config("anthropic").is_none());
    first.unregister_provider("anthropic");
    assert!(first.get_registered_provider_config("anthropic").is_none());
}

#[tokio::test]
async fn stream_overlays_are_session_owned_and_unregistration_restores_dispatch() {
    use pixy_ai::types::{SimpleStreamOptions, StopReason, StreamError, TranscriptContext};
    use tokio_util::sync::CancellationToken;
    let fixture = Fixture::new();
    let models = || Some(vec![model(model_value("openai", "test-openai-model"))]);
    let mut first = runtime(&fixture.env, None, models()).await;
    let mut second = runtime(&fixture.env, None, models()).await;
    first.set_runtime_api_key("openai", "session-one".into());
    second.set_runtime_api_key("openai", "session-two".into());
    first
        .register_provider(
            "openai",
            ProviderConfigInput {
                api: Some("openai-completions".into()),
                stream_simple: Some(Arc::new(|_, _, _| {
                    Err(StreamError::new("custom streamSimple override"))
                })),
                ..Default::default()
            },
        )
        .unwrap();

    let model = first.get_model("openai", "test-openai-model").unwrap();
    let context = TranscriptContext {
        messages: Vec::new(),
    };
    let stream = first
        .stream_simple(
            model.clone(),
            context.clone(),
            SimpleStreamOptions::default(),
            None,
            None,
        )
        .await;
    let message = stream.result().await.unwrap();
    assert_eq!(
        message.read(|value| value.error_message.clone()).as_deref(),
        Some("custom streamSimple override")
    );
    let assert_default_stream = |mut prepared: pixy_core::core::model_runtime::PreparedRequest,
                                 key| {
        assert_eq!(prepared.options.stream.api_key.as_deref(), Some(key));
        let signal = CancellationToken::new();
        signal.cancel();
        prepared.options.stream.signal = Some(signal);
        prepared.start(context.clone()).unwrap()
    };
    let prepared = second
        .prepare_request(model.clone(), Default::default(), None, None)
        .await
        .unwrap();
    let message = assert_default_stream(prepared, "session-two")
        .result()
        .await
        .unwrap();
    assert_eq!(message.read(|value| value.stop_reason), StopReason::Aborted);
    first.unregister_provider("openai");
    let prepared = first
        .prepare_request(model, Default::default(), None, None)
        .await
        .unwrap();
    let message = assert_default_stream(prepared, "session-one")
        .result()
        .await
        .unwrap();
    assert_eq!(message.read(|value| value.stop_reason), StopReason::Aborted);
}

#[tokio::test]
async fn base_url_only_override_keeps_built_in_models_after_refresh() {
    let fixture = Fixture::new();
    let mut runtime = fixture.runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    registry
        .register_provider(
            "anthropic",
            ProviderConfigInput {
                base_url: Some("https://proxy.test/anthropic".into()),
                ..Default::default()
            },
        )
        .unwrap();
    refresh(&mut registry).await;
    let models = models_for(&registry, "anthropic");
    assert!(models.len() > 1);
    assert!(
        models
            .iter()
            .all(|model| model.base_url == "https://proxy.test/anthropic")
    );
}

async fn replaced_builtins(proxy: Option<&str>, expected: &str) {
    let fixture = Fixture::new();
    let mut runtime = fixture.runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    registry
        .register_provider(
            "anthropic",
            provider_config(
                "https://custom.test/anthropic",
                "anthropic-messages",
                &["custom-claude"],
            ),
        )
        .unwrap();
    if let Some(url) = proxy {
        registry
            .register_provider(
                "anthropic",
                ProviderConfigInput {
                    base_url: Some(url.into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    refresh(&mut registry).await;
    let models = models_for(&registry, "anthropic");
    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["custom-claude"]
    );
    assert_eq!(
        registry
            .find("anthropic", "custom-claude")
            .unwrap()
            .base_url,
        expected
    );
}

#[tokio::test]
async fn models_only_override_replaces_built_ins_after_refresh() {
    replaced_builtins(None, "https://custom.test/anthropic").await;
}

#[tokio::test]
async fn models_and_base_url_override_replace_built_ins_after_refresh() {
    replaced_builtins(
        Some("https://proxy.test/anthropic"),
        "https://proxy.test/anthropic",
    )
    .await;
}

async fn custom_registration(
    update: Option<ProviderConfigInput>,
    expected_url: Option<&str>,
    expect_header: bool,
) {
    let fixture = Fixture::new();
    let mut runtime = fixture.custom_runtime().await;
    let mut registry = ModelRegistry::new(&mut runtime);
    registry
        .register_provider(
            "custom-provider",
            provider_config(
                "https://custom.test/v1",
                "openai-completions",
                &["custom-a", "custom-b"],
            ),
        )
        .unwrap();
    if let Some(update) = update {
        registry
            .register_provider("custom-provider", update)
            .unwrap();
    }
    refresh(&mut registry).await;
    let models = models_for(&registry, "custom-provider");
    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["custom-a", "custom-b"]
    );
    if let Some(url) = expected_url {
        assert!(models.iter().all(|model| model.base_url == url));
    }
    if expect_header {
        let auth = registry.get_api_key_and_headers(&models[0]).await.unwrap();
        assert_eq!(auth.headers["x-proxy"].as_deref(), Some("enabled"));
    }
}

#[tokio::test]
async fn models_only_custom_provider_survives_refresh() {
    custom_registration(None, None, false).await;
}

#[tokio::test]
async fn base_url_only_override_preserves_custom_models_after_refresh() {
    custom_registration(
        Some(ProviderConfigInput {
            base_url: Some("https://proxy.test/custom".into()),
            ..Default::default()
        }),
        Some("https://proxy.test/custom"),
        false,
    )
    .await;
}

#[tokio::test]
async fn headers_only_override_preserves_custom_models_after_refresh() {
    custom_registration(
        Some(ProviderConfigInput {
            headers: Some([("x-proxy".into(), "enabled".into())].into()),
            ..Default::default()
        }),
        Some("https://custom.test/v1"),
        true,
    )
    .await;
}

fn provider_key(key: &str) -> Value {
    json!({
        "baseUrl":"https://example.com/v1", "apiKey":key, "api":"anthropic-messages",
        "models":[{"id":"test-model","name":"Test Model", "reasoning":false, "input":["text"],
            "cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0}, "contextWindow":100000,"maxTokens":8000}]
    })
}

async fn assert_key(
    key: &str,
    expected: Option<&str>,
    env_values: &[(&'static str, &'static str)],
) {
    let fixture = Fixture::new();
    fixture.write(&json!({"custom-provider":provider_key(key)}));
    let env = environment(fixture.dir.path(), env_values.iter().copied());
    let mut runtime = runtime(&env, Some(fixture.path()), Some(Vec::new())).await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry
            .get_api_key_for_provider("custom-provider")
            .await
            .as_deref(),
        expected
    );
}

#[tokio::test]
async fn command_key_executes_command_and_uses_stdout() {
    assert_key(
        "!echo test-api-key-from-command",
        Some("test-api-key-from-command"),
        &[],
    )
    .await;
}

#[tokio::test]
async fn command_key_trims_whitespace() {
    assert_key("!echo '  spaced-key  '", Some("spaced-key"), &[]).await;
}

#[tokio::test]
async fn command_key_preserves_multiline_stdout() {
    assert_key("!printf 'line1\\nline2'", Some("line1\nline2"), &[]).await;
}

#[tokio::test]
async fn command_key_returns_none_on_command_failure() {
    assert_key("!exit 1", None, &[]).await;
}

#[tokio::test]
async fn command_key_returns_none_on_nonexistent_command() {
    assert_key("!nonexistent-command-12345", None, &[]).await;
}

#[tokio::test]
async fn command_key_returns_none_on_empty_stdout() {
    assert_key("!printf ''", None, &[]).await;
}

#[tokio::test]
async fn dollar_prefix_resolves_to_env_value() {
    assert_key(
        "$TEST_API_KEY_12345",
        Some("env-api-key-value"),
        &[("TEST_API_KEY_12345", "env-api-key-value")],
    )
    .await;
}

#[tokio::test]
async fn braced_env_syntax_resolves_to_env_value() {
    assert_key(
        "${TEST_BRACED_API_KEY_12345}",
        Some("braced-env-api-key-value"),
        &[("TEST_BRACED_API_KEY_12345", "braced-env-api-key-value")],
    )
    .await;
}

#[tokio::test]
async fn braced_references_interpolate_inside_literals() {
    assert_key(
        "${TEST_INTERPOLATED_PART_A_12345}_${TEST_INTERPOLATED_PART_B_12345}",
        Some("left_right"),
        &[
            ("TEST_INTERPOLATED_PART_A_12345", "left"),
            ("TEST_INTERPOLATED_PART_B_12345", "right"),
        ],
    )
    .await;
}

#[tokio::test]
async fn double_dollar_escapes_leading_dollar() {
    assert_key("$$TEST_API_KEY_12345", Some("$TEST_API_KEY_12345"), &[]).await;
}

#[tokio::test]
async fn escaped_bang_still_interpolates_later_references() {
    assert_key(
        "$!literal-$TEST_API_KEY_12345",
        Some("!literal-env-api-key-value"),
        &[("TEST_API_KEY_12345", "env-api-key-value")],
    )
    .await;
}

#[tokio::test]
async fn plain_key_is_literal_even_when_matching_env_var() {
    assert_key(
        "TEST_API_KEY_12345",
        Some("TEST_API_KEY_12345"),
        &[("TEST_API_KEY_12345", "env-api-key-value")],
    )
    .await;
}

#[tokio::test]
async fn plain_key_is_literal_without_matching_env_var() {
    assert_key("literal_api_key_value", Some("literal_api_key_value"), &[]).await;
}

#[tokio::test]
async fn command_key_can_use_shell_pipes() {
    assert_key("!echo 'hello world' | tr ' ' '-'", Some("hello-world"), &[]).await;
}

fn quoted_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .replace('"', "\\\"")
}

fn counter_command(path: &Path, last: &str) -> String {
    let path = quoted_path(path);
    format!(
        "!sh -c 'count=$(cat \"{path}\"); count=$((count + 1)); echo \"$count\" > \"{path}\"; {last}'"
    )
}

#[tokio::test]
async fn command_executes_on_every_provider_lookup() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("counter");
    fs::write(&counter, "0").unwrap();
    fixture.write(
        &json!({"custom-provider":provider_key(&counter_command(&counter, "echo key-value"))}),
    );
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    for _ in 0..3 {
        registry.get_api_key_for_provider("custom-provider").await;
    }
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "3");
}

#[tokio::test]
async fn commands_are_reexecuted_across_registries() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("counter");
    fs::write(&counter, "0").unwrap();
    fixture.write(
        &json!({"custom-provider":provider_key(&counter_command(&counter, "echo key-value"))}),
    );
    for _ in 0..2 {
        let mut runtime = fixture.custom_runtime().await;
        ModelRegistry::new(&mut runtime)
            .get_api_key_for_provider("custom-provider")
            .await;
    }
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "2");
}

#[tokio::test]
async fn different_commands_resolve_independently() {
    let fixture = Fixture::new();
    fixture.write(
        &json!({"provider-a":provider_key("!echo key-a"),"provider-b":provider_key("!echo key-b")}),
    );
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry
            .get_api_key_for_provider("provider-a")
            .await
            .as_deref(),
        Some("key-a")
    );
    assert_eq!(
        registry
            .get_api_key_for_provider("provider-b")
            .await
            .as_deref(),
        Some("key-b")
    );
}

#[tokio::test]
async fn failed_commands_are_retried() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("counter");
    fs::write(&counter, "0").unwrap();
    fixture.write(&json!({"custom-provider":provider_key(&counter_command(&counter, "exit 1"))}));
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    for _ in 0..2 {
        assert!(
            registry
                .get_api_key_for_provider("custom-provider")
                .await
                .is_none()
        );
    }
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "2");
}

async fn key_status(key: &str, env_values: &[(&'static str, &'static str)]) -> (AuthStatus, bool) {
    let fixture = Fixture::new();
    fixture.write(&json!({"custom-provider":provider_key(key)}));
    let env = environment(fixture.dir.path(), env_values.iter().copied());
    let mut runtime = runtime(&env, Some(fixture.path()), Some(Vec::new())).await;
    let registry = ModelRegistry::new(&mut runtime);
    (
        registry.get_provider_auth_status("custom-provider"),
        registry
            .get_available()
            .iter()
            .any(|model| model.provider == "custom-provider"),
    )
}

#[tokio::test]
async fn provider_auth_status_reports_api_key_environment_variable() {
    let var = "TEST_API_KEY_STATUS_TEST_98765";
    let (status, _) = key_status(
        "$TEST_API_KEY_STATUS_TEST_98765",
        &[(var, "status-test-key")],
    )
    .await;
    assert_eq!(
        status,
        AuthStatus {
            configured: true,
            source: Some(AuthSource::Environment),
            label: Some(var.into())
        }
    );
}

#[tokio::test]
async fn provider_auth_status_reports_interpolated_variables() {
    let (status, _) = key_status(
        "${TEST_API_KEY_STATUS_PART_A_98765}_${TEST_API_KEY_STATUS_PART_B_98765}",
        &[
            ("TEST_API_KEY_STATUS_PART_A_98765", "left"),
            ("TEST_API_KEY_STATUS_PART_B_98765", "right"),
        ],
    )
    .await;
    assert_eq!(
        status,
        AuthStatus {
            configured: true,
            source: Some(AuthSource::Environment),
            label: Some(
                "TEST_API_KEY_STATUS_PART_A_98765, TEST_API_KEY_STATUS_PART_B_98765".into()
            )
        }
    );
}

#[tokio::test]
async fn provider_auth_status_reports_literal_config_key() {
    let (status, _) = key_status("literal_api_key_value", &[]).await;
    assert_eq!(
        status,
        AuthStatus {
            configured: true,
            source: Some(AuthSource::ModelsJsonKey),
            label: None
        }
    );
}

#[tokio::test]
async fn missing_explicit_env_key_keeps_provider_unavailable() {
    let (status, available) = key_status("$TEST_API_KEY_MISSING_TEST_98765", &[]).await;
    assert_eq!(status, AuthStatus::default());
    assert!(!available);
}

#[tokio::test]
async fn provider_status_reports_command_without_executing_it() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("counter");
    fs::write(&counter, "0").unwrap();
    let command = format!(
        "!sh -c 'echo 1 > \"{}\"; echo key-value'",
        quoted_path(&counter)
    );
    fixture.write(&json!({"custom-provider":provider_key(&command)}));
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry.get_provider_auth_status("custom-provider"),
        AuthStatus {
            configured: true,
            source: Some(AuthSource::ModelsJsonCommand),
            label: None
        }
    );
    assert_eq!(fs::read_to_string(counter).unwrap(), "0");
}

#[tokio::test]
async fn changed_environment_values_are_read_on_each_request() {
    let fixture = Fixture::new();
    let var = "TEST_API_KEY_CACHE_TEST_98765";
    fixture.write(&json!({"custom-provider":provider_key("$TEST_API_KEY_CACHE_TEST_98765")}));
    let current = Arc::new(parking_lot::Mutex::new("first-value"));
    let observed = current.clone();
    let env = SessionEnvironment::new(fixture.dir.path(), fixture.dir.path(), move |name| {
        (name == var).then(|| (*observed.lock()).to_owned())
    });
    let mut runtime = runtime(&env, Some(fixture.path()), Some(Vec::new())).await;
    let registry = ModelRegistry::new(&mut runtime);
    assert_eq!(
        registry
            .get_api_key_for_provider("custom-provider")
            .await
            .as_deref(),
        Some("first-value")
    );
    *current.lock() = "second-value";
    assert_eq!(
        registry
            .get_api_key_for_provider("custom-provider")
            .await
            .as_deref(),
        Some("second-value")
    );
}

#[tokio::test]
async fn availability_does_not_execute_command_backed_keys() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("counter");
    fs::write(&counter, "0").unwrap();
    fixture.write(
        &json!({"custom-provider":provider_key(&counter_command(&counter,"echo key-value"))}),
    );
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    assert!(
        registry
            .get_available()
            .iter()
            .any(|model| model.provider == "custom-provider")
    );
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "0");
}

fn with_auth_header(mut provider: Value) -> Value {
    provider["authHeader"] = json!(true);
    provider
}

async fn expect_bearer(runtime: &mut ModelRuntime, key: &str) {
    let registry = ModelRegistry::new(runtime);
    let model = registry.find("custom-provider", "test-model").unwrap();
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(auth.api_key.as_deref(), Some(key));
    assert_eq!(
        json!(auth.headers),
        json!({"Authorization":format!("Bearer {key}")})
    );
    assert!(auth.base_url.is_none() && auth.env.is_none());
}

#[tokio::test]
async fn auth_header_resolves_on_every_request() {
    let fixture = Fixture::new();
    let token = fixture.dir.path().join("token");
    fs::write(&token, "token-1").unwrap();
    let command = format!("!sh -c 'cat \"{}\"", quoted_path(&token)) + "'";
    fixture.write(&json!({"custom-provider":with_auth_header(provider_key(&command))}));
    let mut runtime = fixture.custom_runtime().await;
    expect_bearer(&mut runtime, "token-1").await;
    fs::write(&token, "token-2").unwrap();
    expect_bearer(&mut runtime, "token-2").await;
}

#[tokio::test]
async fn configured_auth_resolves_exactly_once_per_request() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("auth-counter");
    fs::write(&counter, "0").unwrap();
    let command = counter_command(&counter, "echo token-$count");
    fixture.write(&json!({"custom-provider":with_auth_header(provider_key(&command))}));
    let mut runtime = fixture.custom_runtime().await;
    expect_bearer(&mut runtime, "token-1").await;
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "1");
}

#[tokio::test]
async fn stored_credentials_bypass_configured_auth_commands() {
    let fixture = Fixture::new();
    let counter = fixture.dir.path().join("fallback-counter");
    fs::write(&counter, "0").unwrap();
    let command = format!(
        "!sh -c 'echo 1 > \"{}\"; echo fallback-key'",
        quoted_path(&counter)
    );
    fixture.write(&json!({"custom-provider":provider_key(&command)}));
    let mut runtime = ModelRuntime::create(
        &fixture.env,
        CreateModelRuntimeOptions {
            credentials: Some(storage([(
                "custom-provider".into(),
                Credential::ApiKey(ApiKeyCredential {
                    key: Some("stored-key".into()),
                    env: None,
                }),
            )])),
            models_path: ModelsPath::File(fixture.path()),
            builtin_models: Some(Vec::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let registry = ModelRegistry::new(&mut runtime);
    let model = registry.find("custom-provider", "test-model").unwrap();
    let auth = registry.get_api_key_and_headers(&model).await.unwrap();
    assert_eq!(auth.api_key.as_deref(), Some("stored-key"));
    assert_eq!(fs::read_to_string(counter).unwrap().trim(), "0");
}

#[tokio::test]
async fn preserves_legacy_missing_key_auth_header_error() {
    let fixture = Fixture::new();
    fixture.write(&json!({"custom-provider": {
        "baseUrl":"https://example.test/v1", "api":"openai-completions", "authHeader":true, "models":[{"id":"test-model"}]
    }}));
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    let model = registry.find("custom-provider", "test-model").unwrap();
    assert_eq!(
        registry.get_api_key_and_headers(&model).await.unwrap_err(),
        "No API key found for \"custom-provider\""
    );
}

#[tokio::test]
async fn returns_error_for_failed_configured_auth_header_resolution() {
    let fixture = Fixture::new();
    fixture.write(&json!({"custom-provider":with_auth_header(provider_key("!exit 1"))}));
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);
    let model = registry.find("custom-provider", "test-model").unwrap();
    assert!(
        registry
            .get_api_key_and_headers(&model)
            .await
            .unwrap_err()
            .contains("Failed to resolve API key for provider \"custom-provider\"")
    );
}

fn wire_keys(model: &ConfiguredModel) -> Vec<String> {
    serde_json::to_value(model)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[tokio::test]
async fn models_from_models_json_list_their_keys_in_the_original_order() {
    let fixture = Fixture::new();
    fixture.write(&json!({"custom": {
        "baseUrl": "http://localhost:1/v1",
        "apiKey": "key",
        "api": "openai-completions",
        "models": [{
            "id": "custom-model",
            "compat": {"supportsStore": false},
            "maxTokens": 2048,
            "thinkingLevelMap": {"high": "high"},
            "reasoning": true,
        }]
    }}));
    let mut runtime = fixture.custom_runtime().await;
    let registry = ModelRegistry::new(&mut runtime);

    let model = registry.find("custom", "custom-model").unwrap();

    assert_eq!(
        wire_keys(&model),
        [
            "id",
            "name",
            "api",
            "provider",
            "baseUrl",
            "reasoning",
            "thinkingLevelMap",
            "input",
            "cost",
            "contextWindow",
            "maxTokens",
            "compat"
        ]
    );
}

#[tokio::test]
async fn catalog_models_keep_the_key_order_of_their_catalog() {
    let (_fixture, mut runtime) = configured("overriding baseUrl keeps all built-in models").await;
    let registry = ModelRegistry::new(&mut runtime);
    let catalog: Value = serde_json::from_str(include_str!(
        "../../../../packages/ai/src/providers/data/anthropic.json"
    ))
    .unwrap();
    let entry = catalog
        .as_object()
        .unwrap()
        .values()
        .flat_map(|group| group.as_object().unwrap().values())
        .find(|entry| entry["type"] == "chat")
        .unwrap();
    let id = entry["id"].as_str().unwrap();
    let expected: Vec<String> = entry.as_object().unwrap().keys().cloned().collect();

    let model = registry.find("anthropic", id).unwrap();

    assert_eq!(wire_keys(&model), expected);
}

#[tokio::test]
async fn stored_api_key_env_propagates_to_request_auth_and_resolves_headers() {
    let fixture = Fixture::new();
    fixture.write(&json!({"cloudflare-ai-gateway": {
        "headers": {"x-account": "$CLOUDFLARE_ACCOUNT_ID"},
    }}));
    let env: pixy_ai::types::ProviderEnv = [
        ("CLOUDFLARE_API_KEY", "stored-cf-token"),
        ("CLOUDFLARE_ACCOUNT_ID", "stored-account"),
        ("CLOUDFLARE_GATEWAY_ID", "stored-gateway"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    let mut runtime = ModelRuntime::create(
        &fixture.env,
        CreateModelRuntimeOptions {
            credentials: Some(storage([(
                "cloudflare-ai-gateway".into(),
                Credential::ApiKey(ApiKeyCredential {
                    key: Some("$CLOUDFLARE_API_KEY".into()),
                    env: Some(env),
                }),
            )])),
            models_path: ModelsPath::File(fixture.path()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let registry = ModelRegistry::new(&mut runtime);
    let model = models_for(&registry, "cloudflare-ai-gateway")
        .into_iter()
        .next()
        .expect("a Cloudflare AI Gateway model");

    let auth = registry.get_api_key_and_headers(&model).await.unwrap();

    assert_eq!(auth.api_key, None);
    let headers: Vec<(&str, Option<&str>)> = auth
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_deref()))
        .collect();
    assert_eq!(
        headers,
        [
            ("cf-aig-authorization", Some("Bearer stored-cf-token")),
            ("Authorization", None),
            ("x-api-key", None),
            ("x-account", Some("stored-account")),
        ]
    );
    let env: Vec<(&str, &str)> = auth
        .env
        .iter()
        .flatten()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        env,
        [
            ("CLOUDFLARE_ACCOUNT_ID", "stored-account"),
            ("CLOUDFLARE_GATEWAY_ID", "stored-gateway"),
        ]
    );
}

#[tokio::test]
async fn get_available_filters_github_copilot_oauth_models_to_account_picker_availability() {
    let fixture = Fixture::new();
    let copilot_model = {
        let mut probe = fixture.runtime().await;
        let registry = ModelRegistry::new(&mut probe);
        models_for(&registry, "github-copilot")
            .into_iter()
            .next()
            .expect("Expected at least one GitHub Copilot model")
            .id
            .clone()
    };
    let mut extra = serde_json::Map::new();
    extra.insert("availableModelIds".into(), json!([copilot_model]));
    let mut runtime = ModelRuntime::create(
        &fixture.env,
        CreateModelRuntimeOptions {
            credentials: Some(storage([(
                "github-copilot".into(),
                Credential::OAuth(pixy_ai::auth::types::OAuthCredential {
                    refresh: "github-access-token".into(),
                    access: "tid=test;exp=9999999999;proxy-ep=proxy.individual.githubcopilot.com;"
                        .into(),
                    expires: 4_102_444_800_000.0,
                    extra,
                }),
            )])),
            models_path: ModelsPath::File(fixture.path()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let registry = ModelRegistry::new(&mut runtime);

    let available: Vec<String> = registry
        .get_available()
        .into_iter()
        .filter(|model| model.provider == "github-copilot")
        .map(|model| model.id.clone())
        .collect();
    assert_eq!(available, [copilot_model]);
}
