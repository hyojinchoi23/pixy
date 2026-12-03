use serde::{Deserialize, Serialize};

use crate::types::{JsonObject, Model, ModelCost};
use crate::utils::openrouter_cost::is_openrouter_model;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAICompletionsCompat {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_store: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_developer_role: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_effort: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_usage_in_streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_finish_reason: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_tool_result_name: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_assistant_after_tool_result: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_non_null_assistant_content: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_tools_with_tool_history: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_thinking_as_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_reasoning_content_on_assistant_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zai_tool_stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_thinking_token_budget: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_strict_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_mid_convo_system_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_additional_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_tool_search: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_explicit_prompt_cache_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_max_output_tokens: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_replay: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_mid_convo_effort: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_mid_convo_tool_additions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_session_affinity_headers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_long_cache_retention: Option<bool>,
    #[serde(
        rename = "supportsOpenAIGrammarTools",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_openai_grammar_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_router_routing: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vercel_gateway_routing: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_template_kwargs: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_template_args: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_token_budget_field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_affinity_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vllm_priority: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_eager_tool_input_streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_cache_control_on_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_temperature: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_empty_signature: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_adaptive_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_strict_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_mid_convo_tool_changes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_message_threads: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_fallback_models: Vec<AnthropicFallbackModel>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AnthropicFallbackModel {
    pub provider: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCost>,
}

pub(crate) struct ResolvedCompat<'a> {
    pub overrides: Option<&'a OpenAICompletionsCompat>,
    pub supports_store: bool,
    pub supports_developer_role: bool,
    pub supports_reasoning_effort: bool,
    pub supports_usage_in_streaming: bool,
    pub supports_finish_reason: bool,
    pub requires_tool_result_name: bool,
    pub requires_assistant_after_tool_result: bool,
    pub requires_non_null_assistant_content: bool,
    pub requires_tools_with_tool_history: bool,
    pub requires_thinking_as_text: bool,
    pub requires_reasoning_content_on_assistant_messages: bool,
    pub zai_tool_stream: bool,
    pub supports_thinking_token_budget: bool,
    pub supports_strict_mode: bool,
    pub supports_mid_convo_system_messages: bool,
    pub supports_mid_convo_tool_additions: bool,
    pub send_session_affinity_headers: bool,
    pub supports_long_cache_retention: bool,
    pub supports_openai_grammar_tools: bool,
    pub max_tokens_field: &'a str,
    pub thinking_format: &'a str,
    pub cache_control_format: Option<&'a str>,
    pub session_affinity_format: &'a str,
}

impl<'a> ResolvedCompat<'a> {
    pub(crate) fn for_model(model: &'a Model) -> Self {
        let provider = model.provider.as_str();
        let url = model.base_url.as_str();
        let zai = matches!(provider, "zai" | "zai-coding-cn")
            || url.contains("api.z.ai")
            || url.contains("open.bigmodel.cn");
        let together = provider == "together"
            || url.contains("api.together.ai")
            || url.contains("api.together.xyz");
        let moonshot =
            matches!(provider, "moonshotai" | "moonshotai-cn") || url.contains("api.moonshot.");
        let openrouter = is_openrouter_model(model);
        let workers = provider == "cloudflare-workers-ai" || url.contains("api.cloudflare.com");
        let gateway =
            provider == "cloudflare-ai-gateway" || url.contains("gateway.ai.cloudflare.com");
        let nvidia = provider == "nvidia" || url.contains("integrate.api.nvidia.com");
        let ant_ling = provider == "ant-ling" || url.contains("api.ant-ling.com");
        let cerebras = provider == "cerebras" || url.contains("cerebras.ai");
        let deepseek = provider == "deepseek" || url.to_ascii_lowercase().contains("deepseek.com");
        let grok = provider == "xai" || url.contains("api.x.ai");
        let openai = provider == "openai" || url.contains("api.openai.com");
        let nonstandard = nvidia
            || cerebras
            || grok
            || together
            || url.contains("chutes.ai")
            || deepseek
            || zai
            || moonshot
            || provider == "opencode"
            || url.contains("opencode.ai")
            || workers
            || gateway
            || ant_ling;
        let max_tokens_field = if url.contains("chutes.ai")
            || deepseek
            || moonshot
            || gateway
            || together
            || nvidia
            || ant_ling
            || zai
        {
            "max_tokens"
        } else {
            "max_completion_tokens"
        };
        let detected_thinking_format = if deepseek || ant_ling {
            "deepseek"
        } else if zai {
            "zai"
        } else if together {
            "together"
        } else if openrouter {
            "openrouter"
        } else {
            "openai"
        };
        let anthropic_cache =
            (provider == "openrouter" && model.id.starts_with("anthropic/")).then_some("anthropic");

        let overrides = model.compat.as_ref();
        let session_affinity_format = if openrouter { "openrouter" } else { "openai" };
        let thinking_format = match overrides.and_then(|compat| compat.thinking_format.as_deref()) {
            Some("ant-ling") => "deepseek",
            Some(format) => format,
            None => detected_thinking_format,
        };
        Self {
            overrides,
            thinking_format,
            max_tokens_field: overrides
                .and_then(|compat| compat.max_tokens_field.as_deref())
                .unwrap_or(max_tokens_field),
            cache_control_format: overrides
                .and_then(|compat| compat.cache_control_format.as_deref())
                .or(anthropic_cache),
            session_affinity_format: overrides
                .and_then(|compat| compat.session_affinity_format.as_deref())
                .unwrap_or(session_affinity_format),
            supports_store: overrides
                .and_then(|compat| compat.supports_store)
                .unwrap_or(!nonstandard),
            supports_developer_role: overrides
                .and_then(|compat| compat.supports_developer_role)
                .unwrap_or(openai),
            supports_reasoning_effort: overrides
                .and_then(|compat| compat.supports_reasoning_effort)
                .unwrap_or(!(grok || zai || moonshot || together || gateway || nvidia || ant_ling)),
            supports_usage_in_streaming: overrides
                .and_then(|compat| compat.supports_usage_in_streaming)
                .unwrap_or(true),
            supports_finish_reason: overrides
                .and_then(|compat| compat.supports_finish_reason)
                .unwrap_or(true),
            requires_tool_result_name: overrides
                .and_then(|compat| compat.requires_tool_result_name)
                .unwrap_or_default(),
            requires_assistant_after_tool_result: overrides
                .and_then(|compat| compat.requires_assistant_after_tool_result)
                .unwrap_or_default(),
            requires_non_null_assistant_content: overrides
                .and_then(|compat| compat.requires_non_null_assistant_content)
                .unwrap_or_default(),
            requires_tools_with_tool_history: overrides
                .and_then(|compat| compat.requires_tools_with_tool_history)
                .unwrap_or_default(),
            requires_thinking_as_text: overrides
                .and_then(|compat| compat.requires_thinking_as_text)
                .unwrap_or_default(),
            requires_reasoning_content_on_assistant_messages: overrides
                .and_then(|compat| compat.requires_reasoning_content_on_assistant_messages)
                .unwrap_or(deepseek),
            zai_tool_stream: overrides
                .and_then(|compat| compat.zai_tool_stream)
                .unwrap_or_default(),
            supports_thinking_token_budget: overrides
                .and_then(|compat| compat.supports_thinking_token_budget)
                .unwrap_or_default(),
            supports_strict_mode: overrides
                .and_then(|compat| compat.supports_strict_mode)
                .unwrap_or_default(),
            supports_mid_convo_system_messages: overrides
                .and_then(|compat| compat.supports_mid_convo_system_messages)
                .unwrap_or_default(),
            supports_mid_convo_tool_additions: overrides
                .and_then(|compat| compat.supports_mid_convo_tool_additions)
                .unwrap_or_default(),
            send_session_affinity_headers: overrides
                .and_then(|compat| compat.send_session_affinity_headers)
                .unwrap_or(openrouter),
            supports_long_cache_retention: overrides
                .and_then(|compat| compat.supports_long_cache_retention)
                .unwrap_or(!(together || workers || gateway || nvidia || ant_ling)),
            supports_openai_grammar_tools: overrides
                .and_then(|compat| compat.supports_openai_grammar_tools)
                .unwrap_or_default(),
        }
    }

    pub(crate) fn tool_additions(&self) -> bool {
        self.supports_mid_convo_system_messages && self.supports_mid_convo_tool_additions
    }
}

static SCHEMAS: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("compat_schemas.json")).expect("compat schemas")
});

pub fn provider_compat_schema() -> serde_json::Value {
    SCHEMAS["ProviderCompatSchema"].clone()
}

pub fn compat_schema_for_api(api: &str) -> Option<serde_json::Value> {
    SCHEMAS["CompatSchemasByApi"].get(api).cloned()
}

pub fn compat_schema_apis() -> Vec<String> {
    SCHEMAS["CompatSchemasByApi"]
        .as_object()
        .map(|schemas| schemas.keys().cloned().collect())
        .unwrap_or_default()
}

pub fn named_compat_schema(name: &str) -> Option<serde_json::Value> {
    SCHEMAS.get(name).cloned()
}
