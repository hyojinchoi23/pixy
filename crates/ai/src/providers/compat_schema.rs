use serde::{Deserialize, Serialize};

use crate::types::{JsonObject, Model, ModelCost};

use super::registration::builtin_provider;

const NVIDIA_HOST: &str = "integrate.api.nvidia.com";
const OPENCODE_HOST: &str = "opencode.ai";

pub(crate) struct ReasoningFieldAlias {
    pub from: &'static str,
    pub to: &'static str,
}

#[derive(Clone, Copy)]
pub(crate) enum ResponsesToolCallIds {
    Flatten,
    Split,
    SplitForApi(&'static str),
}

impl ResponsesToolCallIds {
    pub(crate) fn uses_separate_item_id(self, api: &str) -> bool {
        match self {
            Self::Flatten => false,
            Self::Split => true,
            Self::SplitForApi(expected) => api == expected,
        }
    }
}

pub(crate) struct HistoryCompat {
    pub reasoning_field_alias: Option<ReasoningFieldAlias>,
    pub completions_tool_call_id_limit: Option<usize>,
    pub responses_tool_call_ids: ResponsesToolCallIds,
}

impl HistoryCompat {
    pub(crate) const DEFAULT: Self = Self {
        reasoning_field_alias: None,
        completions_tool_call_id_limit: None,
        responses_tool_call_ids: ResponsesToolCallIds::Flatten,
    };

    pub(crate) fn for_provider(provider: &str) -> &'static Self {
        builtin_provider(provider).map_or(&Self::DEFAULT, |entry| &entry.history_compat)
    }

    pub(crate) fn reasoning_field<'a>(&self, field: &'a str) -> &'a str {
        self.reasoning_field_alias
            .as_ref()
            .filter(|alias| field == alias.from)
            .map_or(field, |alias| alias.to)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestCompat {
    AntLing,
    Cerebras,
    Chutes,
    CloudflareGateway,
    CloudflareWorkers,
    DeepSeek,
    Moonshot,
    Nvidia,
    OpenAi,
    OpenCode,
    OpenCodeHeaders,
    OpenRouter,
    Together,
    Xai,
    Zai,
}

impl RequestCompat {
    fn matches_url_fragment(self, url: &str) -> bool {
        let fragments: &[&str] = match self {
            Self::AntLing => &["api.ant-ling.com"],
            Self::Cerebras => &["cerebras.ai"],
            Self::Chutes => &["chutes.ai"],
            Self::CloudflareGateway => &["gateway.ai.cloudflare.com"],
            Self::CloudflareWorkers => &["api.cloudflare.com"],
            Self::DeepSeek => &["deepseek.com"],
            Self::Moonshot => &["api.moonshot."],
            Self::Nvidia => &[NVIDIA_HOST],
            Self::OpenAi => &["api.openai.com"],
            Self::OpenCode => &[OPENCODE_HOST],
            Self::OpenCodeHeaders => &[],
            Self::OpenRouter => &["openrouter.ai"],
            Self::Together => &["api.together.ai", "api.together.xyz"],
            Self::Xai => &["api.x.ai"],
            Self::Zai => &["api.z.ai", "open.bigmodel.cn"],
        };
        let folded = (self == Self::DeepSeek).then(|| url.to_ascii_lowercase());
        let url = folded.as_deref().unwrap_or(url);
        fragments.iter().any(|&fragment| url.contains(fragment))
    }

    fn anthropic_cache_prefix(self) -> Option<&'static str> {
        (self == Self::OpenRouter).then_some("anthropic/")
    }
}

pub(crate) enum AttributionTarget {
    Nvidia,
    OpenCode,
    OpenRouter,
}

pub(crate) struct RequestTarget<'a> {
    registered: Option<RequestCompat>,
    base_url: &'a str,
}

impl<'a> RequestTarget<'a> {
    pub(crate) fn new(provider: &str, base_url: &'a str) -> Self {
        Self {
            registered: builtin_provider(provider).and_then(|entry| entry.request_compat),
            base_url,
        }
    }

    fn matches(&self, compat: RequestCompat) -> bool {
        self.registered == Some(compat) || compat.matches_url_fragment(self.base_url)
    }

    fn parsed_host_compat(&self) -> Option<RequestCompat> {
        let url = reqwest::Url::parse(self.base_url).ok()?;
        let host = url.host_str()?;
        [
            (NVIDIA_HOST, RequestCompat::Nvidia),
            (OPENCODE_HOST, RequestCompat::OpenCode),
        ]
        .into_iter()
        .find_map(|(alias, compat)| (alias == host).then_some(compat))
    }

    pub(crate) fn is_openrouter(&self) -> bool {
        self.matches(RequestCompat::OpenRouter)
    }

    fn has_registered_open_code_headers(&self) -> bool {
        matches!(
            self.registered,
            Some(RequestCompat::OpenCode | RequestCompat::OpenCodeHeaders)
        )
    }

    pub(crate) fn has_open_code_session_headers(&self) -> bool {
        self.has_registered_open_code_headers()
            || self.parsed_host_compat() == Some(RequestCompat::OpenCode)
    }

    pub(crate) fn attribution(&self) -> Option<AttributionTarget> {
        if self.is_openrouter() {
            return Some(AttributionTarget::OpenRouter);
        }
        let host = self.parsed_host_compat();
        if self.registered == Some(RequestCompat::Nvidia) || host == Some(RequestCompat::Nvidia) {
            Some(AttributionTarget::Nvidia)
        } else if self.has_registered_open_code_headers() || host == Some(RequestCompat::OpenCode) {
            Some(AttributionTarget::OpenCode)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionAffinityFormat {
    OpenAi,
    WithoutSessionId,
    OpenRouter,
}

impl SessionAffinityFormat {
    pub(crate) fn resolve(overrides: Option<&OpenAICompletionsCompat>, openrouter: bool) -> Self {
        match overrides.and_then(|compat| compat.session_affinity_format.as_deref()) {
            Some("openai") => Self::OpenAi,
            Some("openrouter") => Self::OpenRouter,
            Some(_) => Self::WithoutSessionId,
            None if openrouter => Self::OpenRouter,
            None => Self::OpenAi,
        }
    }
}

pub(crate) fn prompt_cache_key_override(compat: Option<&OpenAICompletionsCompat>) -> Option<bool> {
    match compat.and_then(|compat| compat.prompt_cache_key_mode.as_deref()) {
        Some("enabled") => Some(true),
        Some("disabled") => Some(false),
        _ => None,
    }
}

/// Whether to use a cache key when Completions caching is active.
/// Long retention must be both requested and supported for `long_cache` to be true.
pub fn completions_prompt_cache_key_enabled(model: &Model, long_cache: bool) -> bool {
    prompt_cache_key_override(model.compat.as_ref()).unwrap_or_else(|| {
        RequestCompat::OpenAi.matches_url_fragment(&model.base_url) || long_cache
    })
}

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
    pub history: &'static HistoryCompat,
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
    pub anthropic_cache_control: bool,
    pub session_affinity_format: SessionAffinityFormat,
}

impl<'a> ResolvedCompat<'a> {
    pub(crate) fn for_model(model: &'a Model) -> Self {
        let target = RequestTarget::new(&model.provider, &model.base_url);
        let zai = target.matches(RequestCompat::Zai);
        let together = target.matches(RequestCompat::Together);
        let moonshot = target.matches(RequestCompat::Moonshot);
        let openrouter = target.is_openrouter();
        let workers = target.matches(RequestCompat::CloudflareWorkers);
        let gateway = target.matches(RequestCompat::CloudflareGateway);
        let nvidia = target.matches(RequestCompat::Nvidia);
        let ant_ling = target.matches(RequestCompat::AntLing);
        let cerebras = target.matches(RequestCompat::Cerebras);
        let deepseek = target.matches(RequestCompat::DeepSeek);
        let grok = target.matches(RequestCompat::Xai);
        let openai = target.matches(RequestCompat::OpenAi);
        let chutes = target.matches(RequestCompat::Chutes);
        let opencode = target.matches(RequestCompat::OpenCode);
        let nonstandard = nvidia
            || cerebras
            || grok
            || together
            || chutes
            || deepseek
            || zai
            || moonshot
            || opencode
            || workers
            || gateway
            || ant_ling;
        let max_tokens_field =
            if chutes || deepseek || moonshot || gateway || together || nvidia || ant_ling || zai {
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
        let anthropic_cache_control = target
            .registered
            .and_then(RequestCompat::anthropic_cache_prefix)
            .is_some_and(|prefix| model.id.starts_with(prefix));

        let overrides = model.compat.as_ref();
        let thinking_format = match overrides.and_then(|compat| compat.thinking_format.as_deref()) {
            Some("ant-ling") => "deepseek",
            Some(format) => format,
            None => detected_thinking_format,
        };
        Self {
            history: HistoryCompat::for_provider(&model.provider),
            overrides,
            thinking_format,
            max_tokens_field: overrides
                .and_then(|compat| compat.max_tokens_field.as_deref())
                .unwrap_or(max_tokens_field),
            anthropic_cache_control: overrides
                .and_then(|compat| compat.cache_control_format.as_deref())
                .map_or(anthropic_cache_control, |format| {
                    matches!(format, "anthropic")
                }),
            session_affinity_format: SessionAffinityFormat::resolve(overrides, openrouter),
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
