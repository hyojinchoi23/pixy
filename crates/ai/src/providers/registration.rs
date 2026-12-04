use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use crate::{
    api::openai_responses::COPILOT_DYNAMIC_HEADERS,
    auth::{
        helpers::env_api_key_auth,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthContext, AuthFuture, AuthInteraction, AuthResult,
            AuthResultValue, ModelAuth, OAuthAuth, ProviderAuth,
        },
    },
    env_api_keys::{ANTHROPIC_AUTH_TOKEN_ENV, find_env_keys, get_env_api_key},
    models::{ApiStreamOptions, Provider, ProviderStreams, RefreshModelsContext},
    models_generated::{ProviderCatalog, provider_catalog},
    types::{
        AnyModel, AssistantMessageEventStream, DeferredCancelOptions, DeferredFetchOptions,
        DeferredHandle, Message, Model, ProviderEnv, ProviderHeaders, SimpleStreamOptions,
        StreamError, TranscriptContext,
    },
    utils::http::Fetch,
};

use super::compat_schema::{
    HistoryCompat, ReasoningFieldAlias, RequestCompat, ResponsesToolCallIds,
};
use super::*;

type ProviderFactory = fn(Arc<dyn AuthContext>) -> Arc<dyn Provider>;
pub type CatalogPersonalizer = for<'a> fn(
    Vec<AnyModel>,
    &'a RefreshModelsContext,
    &'a dyn Fetch,
) -> BoxFuture<'a, AuthResultValue<Vec<AnyModel>>>;
type AmbientAuthDetector = fn(&dyn AuthContext, &ProviderEnv) -> bool;
type OAuthFactory = fn(Arc<dyn AuthContext>) -> Arc<dyn OAuthAuth>;
type StreamWrapper = fn(Arc<dyn ProviderStreams>) -> Arc<dyn ProviderStreams>;
pub(crate) type DynamicRequestHeaders = fn(&[Message]) -> ProviderHeaders;

#[derive(Clone, Copy)]
pub(crate) enum AnthropicKeyAuth {
    ApiKeyOrOAuth,
    Bearer,
}

pub struct BuiltinProviderRegistration {
    id: &'static str,
    factory: ProviderFactory,
    pub(crate) api_key_env_vars: &'static [&'static str],
    pub(crate) bearer_token_env_var: Option<&'static str>,
    pub(crate) detect_ambient_auth: Option<AmbientAuthDetector>,
    pub(crate) request_compat: Option<RequestCompat>,
    pub(crate) history_compat: HistoryCompat,
    pub(crate) anthropic_key_auth: AnthropicKeyAuth,
    pub(crate) anthropic_federation: bool,
    anthropic_thread_endpoint: Option<&'static str>,
    pub(crate) anthropic_session_affinity: bool,
    pub(crate) dynamic_request_headers: Option<DynamicRequestHeaders>,
    pub(crate) supports_responses_reasoning_off: bool,
    pub(crate) responses_error_label: Option<&'static str>,
    pub(crate) responses_chatgpt_sign_in_endpoint: Option<&'static str>,
    pub(crate) responses_include_encrypted_reasoning: bool,
    catalog_personalizer: Option<CatalogPersonalizer>,
    use_native_api_key: bool,
    catalog_oauth: Option<OAuthFactory>,
    default_model: Option<(usize, &'static str)>,
    preferred_rank: Option<usize>,
    stream_wrapper: Option<StreamWrapper>,
}

impl BuiltinProviderRegistration {
    const fn new(
        id: &'static str,
        api_key_env_vars: &'static [&'static str],
        factory: ProviderFactory,
    ) -> Self {
        Self {
            id,
            factory,
            api_key_env_vars,
            bearer_token_env_var: None,
            detect_ambient_auth: None,
            request_compat: None,
            history_compat: HistoryCompat::DEFAULT,
            anthropic_key_auth: AnthropicKeyAuth::ApiKeyOrOAuth,
            anthropic_federation: false,
            anthropic_thread_endpoint: None,
            anthropic_session_affinity: true,
            dynamic_request_headers: None,
            supports_responses_reasoning_off: true,
            responses_error_label: None,
            responses_chatgpt_sign_in_endpoint: None,
            responses_include_encrypted_reasoning: false,
            catalog_personalizer: None,
            use_native_api_key: false,
            catalog_oauth: None,
            default_model: None,
            preferred_rank: None,
            stream_wrapper: None,
        }
    }

    const fn with_catalog_personalizer(mut self, personalizer: CatalogPersonalizer) -> Self {
        self.catalog_personalizer = Some(personalizer);
        self
    }

    const fn with_bearer_token(mut self, env_var: &'static str) -> Self {
        self.bearer_token_env_var = Some(env_var);
        self
    }

    const fn with_ambient_auth(mut self, detect: AmbientAuthDetector) -> Self {
        self.detect_ambient_auth = Some(detect);
        self
    }

    const fn with_request_compat(mut self, compat: RequestCompat) -> Self {
        self.request_compat = Some(compat);
        self
    }

    const fn with_history_compat(mut self, compat: HistoryCompat) -> Self {
        self.history_compat = compat;
        self
    }

    const fn with_native_api_key(mut self) -> Self {
        self.use_native_api_key = true;
        self
    }

    const fn with_catalog_oauth(mut self, factory: OAuthFactory) -> Self {
        self.catalog_oauth = Some(factory);
        self
    }

    const fn with_default_model(mut self, search_rank: usize, model: &'static str) -> Self {
        self.default_model = Some((search_rank, model));
        self
    }

    const fn with_preferred_rank(mut self, rank: usize) -> Self {
        self.preferred_rank = Some(rank);
        self
    }

    const fn with_stream_wrapper(mut self, wrapper: StreamWrapper) -> Self {
        self.stream_wrapper = Some(wrapper);
        self
    }

    pub fn stream_wrapper(&self) -> Option<StreamWrapper> {
        self.stream_wrapper
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub fn default_model_id(&self) -> Option<&'static str> {
        self.default_model.map(|(_, model)| model)
    }

    pub fn preferred_rank(&self) -> Option<usize> {
        self.preferred_rank
    }

    pub fn catalog(&self) -> Option<&'static ProviderCatalog> {
        provider_catalog(self.id)
    }

    pub fn create(&self, auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
        (self.factory)(auth_context)
    }

    pub fn streams(&self, auth_context: Arc<dyn AuthContext>) -> impl ProviderStreams + use<> {
        RegisteredStreams(self.create(auth_context))
    }

    pub fn oauth(&self, auth_context: Arc<dyn AuthContext>) -> Option<Arc<dyn OAuthAuth>> {
        self.create(auth_context).auth().oauth.clone()
    }

    pub fn catalog_auth(
        &self,
        name: &str,
        native: Option<&dyn Provider>,
        context: &Arc<dyn AuthContext>,
    ) -> ProviderAuth {
        let mut auth = match native {
            Some(provider) => provider.auth().clone(),
            None => self.create(context.clone()).auth().clone(),
        };
        if !self.use_native_api_key && auth.api_key.is_some() {
            auth.api_key = Some(Arc::new(CatalogApiKey {
                id: self.id,
                name: format!("{name} API key"),
            }));
        }
        if let Some(factory) = self.catalog_oauth {
            auth.oauth = Some(factory(context.clone()));
        }
        auth
    }
}

struct CatalogApiKey {
    id: &'static str,
    name: String,
}

impl ApiKeyAuth for CatalogApiKey {
    fn name(&self) -> &str {
        &self.name
    }

    fn has_login(&self) -> bool {
        true
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, ApiKeyCredential> {
        Box::pin(async move {
            env_api_key_auth(&self.name, &[])
                .login(interaction, signal)
                .await
        })
    }

    fn resolve<'a>(
        &'a self,
        context: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
        signal: &'a CancellationToken,
    ) -> AuthFuture<'a, Option<AuthResult>> {
        Box::pin(async move {
            let auth = env_api_key_auth(&self.name, &[]);
            let stored = auth.resolve(context, credential, signal).await?;
            Ok(stored.or_else(|| {
                let env = ProviderEnv::new();
                let api_key = get_env_api_key(self.id, context, &env)?;
                Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some(api_key),
                        ..Default::default()
                    },
                    source: find_env_keys(self.id, context, &env)
                        .and_then(|names| names.first().map(|name| (*name).to_owned())),
                    env: None,
                })
            }))
        })
    }
}

pub fn builtin_provider(id: &str) -> Option<&'static BuiltinProviderRegistration> {
    BUILTIN_PROVIDERS.iter().find(|entry| entry.id() == id)
}

pub(crate) fn default_anthropic_message_threads(base_url: &str) -> bool {
    BUILTIN_PROVIDERS
        .iter()
        .filter_map(|entry| entry.anthropic_thread_endpoint)
        .any(|endpoint| base_url.contains(endpoint))
}

pub fn builtin_default_models() -> impl Iterator<Item = (&'static str, &'static str)> {
    static DEFAULTS: LazyLock<Vec<(usize, &'static str, &'static str)>> = LazyLock::new(|| {
        let mut defaults: Vec<_> = BUILTIN_PROVIDERS
            .iter()
            .filter_map(|entry| {
                let (rank, model) = entry.default_model?;
                Some((rank, entry.id(), model))
            })
            .collect();
        defaults.sort_unstable_by_key(|&(rank, _, _)| rank);
        defaults
    });
    DEFAULTS
        .iter()
        .map(|&(_, provider, model)| (provider, model))
}

pub fn catalog_personalizer(id: &str) -> Option<CatalogPersonalizer> {
    builtin_provider(id)?.catalog_personalizer
}

struct RegisteredStreams(Arc<dyn Provider>);

impl ProviderStreams for RegisteredStreams {
    fn stream(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: ApiStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.0.stream(model, context, options)
    }

    fn stream_simple(
        &self,
        model: Arc<Model>,
        context: TranscriptContext,
        options: SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.0.stream_simple(model, context, options)
    }

    fn fetch_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredFetchOptions,
    ) -> Option<Result<AssistantMessageEventStream, StreamError>> {
        self.0.fetch_deferred(model, handle, options)
    }

    fn cancel_deferred(
        &self,
        model: Arc<Model>,
        handle: DeferredHandle,
        options: DeferredCancelOptions,
    ) -> Option<BoxFuture<'static, Result<(), StreamError>>> {
        self.0.cancel_deferred(model, handle, options)
    }
}

pub(super) static BUILTIN_PROVIDERS: &[BuiltinProviderRegistration] = &[
    BuiltinProviderRegistration::new("amazon-bedrock", &[], |_| {
        amazon_bedrock::amazon_bedrock_provider()
    })
    .with_ambient_auth(amazon_bedrock::has_ambient_auth)
    .with_native_api_key()
    .with_default_model(0, "us.anthropic.claude-opus-5-5"),
    BuiltinProviderRegistration::new("ant-ling", ant_ling::API_KEY_ENV_VARS, |_| {
        ant_ling::ant_ling_provider()
    })
    .with_request_compat(RequestCompat::AntLing)
    .with_default_model(1, "Ling-3.1-flash"),
    BuiltinProviderRegistration {
        anthropic_federation: true,
        anthropic_thread_endpoint: Some("api.anthropic.com"),
        ..BuiltinProviderRegistration::new(
            "anthropic",
            anthropic::API_KEY_ENV_VARS,
            anthropic::anthropic_provider,
        )
    }
    .with_bearer_token(ANTHROPIC_AUTH_TOKEN_ENV)
    .with_native_api_key()
    .with_default_model(2, "claude-opus-5-5"),
    BuiltinProviderRegistration::new("azure", azure::API_KEY_ENV_VARS, |_| {
        azure::azure_provider()
    })
    .with_default_model(4, "gpt-6.2-sol")
    .with_history_compat(HistoryCompat {
        responses_tool_call_ids: ResponsesToolCallIds::SplitForApi("azure-openai-responses"),
        ..HistoryCompat::DEFAULT
    }),
    BuiltinProviderRegistration::new("baseten", baseten::API_KEY_ENV_VARS, |_| {
        baseten::baseten_provider()
    })
    .with_default_model(26, "zai-org/GLM-5.3"),
    BuiltinProviderRegistration::new("cerebras", cerebras::API_KEY_ENV_VARS, |_| {
        cerebras::cerebras_provider()
    })
    .with_request_compat(RequestCompat::Cerebras)
    .with_default_model(15, "gpt-oss-120b"),
    BuiltinProviderRegistration::new(
        "cloudflare-ai-gateway",
        cloudflare_auth::API_KEY_ENV_VARS,
        |_| cloudflare_ai_gateway::cloudflare_ai_gateway_provider(),
    )
    .with_request_compat(RequestCompat::CloudflareGateway)
    .with_stream_wrapper(cloudflare_stream::cloudflare_streams)
    .with_native_api_key()
    .with_default_model(32, "workers-ai/@cf/zai-org/glm-5.3"),
    BuiltinProviderRegistration::new(
        "cloudflare-workers-ai",
        cloudflare_auth::API_KEY_ENV_VARS,
        |_| cloudflare_workers_ai::cloudflare_workers_ai_provider(),
    )
    .with_request_compat(RequestCompat::CloudflareWorkers)
    .with_stream_wrapper(cloudflare_stream::cloudflare_streams)
    .with_native_api_key()
    .with_default_model(31, "@cf/zai-org/glm-5.3"),
    BuiltinProviderRegistration::new("deepseek", deepseek::API_KEY_ENV_VARS, |_| {
        deepseek::deepseek_provider()
    })
    .with_request_compat(RequestCompat::DeepSeek)
    .with_default_model(7, "deepseek-v4-pro"),
    BuiltinProviderRegistration::new("fireworks", fireworks::API_KEY_ENV_VARS, |_| {
        fireworks::fireworks_provider()
    })
    .with_default_model(24, "accounts/fireworks/models/kimi-k3"),
    BuiltinProviderRegistration {
        anthropic_key_auth: AnthropicKeyAuth::Bearer,
        anthropic_session_affinity: false,
        dynamic_request_headers: Some(COPILOT_DYNAMIC_HEADERS),
        supports_responses_reasoning_off: false,
        ..BuiltinProviderRegistration::new(
            github_copilot::PROVIDER_ID,
            github_copilot::API_KEY_ENV_VARS,
            github_copilot::github_copilot_provider,
        )
    }
    .with_catalog_oauth(github_copilot::catalog_oauth)
    .with_default_model(10, "gpt-6.1-sol"),
    BuiltinProviderRegistration::new("google", google::API_KEY_ENV_VARS, |_| {
        google::google_provider()
    })
    .with_default_model(8, "gemini-4-argon"),
    BuiltinProviderRegistration::new(
        "google-vertex",
        &[google_vertex::GOOGLE_CLOUD_API_KEY],
        |_| google_vertex::google_vertex_provider(),
    )
    .with_ambient_auth(google_vertex::has_ambient_auth)
    .with_native_api_key()
    .with_default_model(9, "gemini-4-argon"),
    BuiltinProviderRegistration::new("groq", groq::API_KEY_ENV_VARS, |_| groq::groq_provider())
        .with_default_model(14, "openai/gpt-oss-120b"),
    BuiltinProviderRegistration::new("huggingface", huggingface::API_KEY_ENV_VARS, |_| {
        huggingface::huggingface_provider()
    })
    .with_default_model(23, "moonshotai/Kimi-K2.7-Code"),
    BuiltinProviderRegistration::new(
        "kimi-coding",
        kimi_coding::API_KEY_ENV_VARS,
        kimi_coding::kimi_coding_provider,
    )
    .with_default_model(29, "kimi-for-coding"),
    BuiltinProviderRegistration::new("meta", meta::API_KEY_ENV_VARS, meta::meta_provider)
        .with_default_model(30, "muse-spark-1.3"),
    BuiltinProviderRegistration::new("minimax", minimax::API_KEY_ENV_VARS, |_| {
        minimax::minimax_provider()
    })
    .with_default_model(19, "MiniMax-M3"),
    BuiltinProviderRegistration::new("minimax-cn", minimax_cn::API_KEY_ENV_VARS, |_| {
        minimax_cn::minimax_cn_provider()
    })
    .with_default_model(20, "MiniMax-M3"),
    BuiltinProviderRegistration::new("mistral", mistral::API_KEY_ENV_VARS, |_| {
        mistral::mistral_provider()
    })
    .with_default_model(18, "mistral-medium-latest"),
    BuiltinProviderRegistration::new("moonshotai", moonshotai::API_KEY_ENV_VARS, |_| {
        moonshotai::moonshotai_provider()
    })
    .with_request_compat(RequestCompat::Moonshot)
    .with_default_model(21, "kimi-k2.7-code"),
    BuiltinProviderRegistration::new("moonshotai-cn", moonshotai::API_KEY_ENV_VARS, |_| {
        moonshotai_cn::moonshotai_cn_provider()
    })
    .with_request_compat(RequestCompat::Moonshot)
    .with_default_model(22, "kimi-k2.7-code"),
    BuiltinProviderRegistration::new("nvidia", nvidia::API_KEY_ENV_VARS, |_| {
        nvidia::nvidia_provider()
    })
    .with_request_compat(RequestCompat::Nvidia)
    .with_default_model(6, "nvidia/nemotron-3.5-super-vl-120b-a12b"),
    BuiltinProviderRegistration {
        responses_error_label: Some("OpenAI"),
        responses_chatgpt_sign_in_endpoint: Some("https://api.openai.com/v1"),
        ..BuiltinProviderRegistration::new(
            "openai",
            openai::API_KEY_ENV_VARS,
            openai::openai_provider,
        )
    }
    .with_request_compat(RequestCompat::OpenAi)
    .with_default_model(3, "gpt-6.2-sol")
    .with_history_compat(HistoryCompat {
        completions_tool_call_id_limit: Some(40),
        responses_tool_call_ids: ResponsesToolCallIds::Split,
        ..HistoryCompat::DEFAULT
    }),
    BuiltinProviderRegistration::new("openai-codex", &[], openai_codex::openai_codex_provider)
        .with_default_model(5, "gpt-6.2-sol")
        .with_history_compat(HistoryCompat {
            responses_tool_call_ids: ResponsesToolCallIds::Split,
            ..HistoryCompat::DEFAULT
        }),
    BuiltinProviderRegistration::new("opencode", opencode::API_KEY_ENV_VARS, |_| {
        opencode::opencode_provider()
    })
    .with_request_compat(RequestCompat::OpenCode)
    .with_default_model(27, "kimi-k3.1-pro")
    .with_history_compat(HistoryCompat {
        responses_tool_call_ids: ResponsesToolCallIds::Split,
        ..HistoryCompat::DEFAULT
    }),
    BuiltinProviderRegistration::new("opencode-go", opencode::API_KEY_ENV_VARS, |_| {
        opencode_go::opencode_go_provider()
    })
    .with_request_compat(RequestCompat::OpenCodeHeaders)
    .with_default_model(28, "kimi-k3.1-pro")
    .with_history_compat(HistoryCompat {
        reasoning_field_alias: Some(ReasoningFieldAlias {
            from: "reasoning",
            to: "reasoning_content",
        }),
        ..HistoryCompat::DEFAULT
    }),
    BuiltinProviderRegistration::new(
        "openrouter",
        openrouter::API_KEY_ENV_VARS,
        openrouter::openrouter_provider,
    )
    .with_request_compat(RequestCompat::OpenRouter)
    .with_catalog_personalizer(|catalog, context, fetch| {
        Box::pin(openrouter::personalize_openrouter_catalog(
            catalog, context, fetch,
        ))
    })
    .with_default_model(11, "moonshotai/kimi-k2.7-code")
    .with_preferred_rank(0),
    BuiltinProviderRegistration::new("qwen-token-plan", qwen_token_plan::API_KEY_ENV_VARS, |_| {
        qwen_token_plan::qwen_token_plan_provider()
    })
    .with_default_model(33, "qwen3.8-max"),
    BuiltinProviderRegistration::new(
        "qwen-token-plan-cn",
        qwen_token_plan_cn::API_KEY_ENV_VARS,
        |_| qwen_token_plan_cn::qwen_token_plan_cn_provider(),
    )
    .with_default_model(34, "qwen3.8-max"),
    BuiltinProviderRegistration::new(
        "qwen-token-plan-individual",
        qwen_token_plan_individual::API_KEY_ENV_VARS,
        |_| qwen_token_plan_individual::qwen_token_plan_individual_provider(),
    )
    .with_default_model(35, "qwen3.8-max"),
    BuiltinProviderRegistration::new(
        "qwen-token-plan-individual-cn",
        qwen_token_plan_individual_cn::API_KEY_ENV_VARS,
        |_| qwen_token_plan_individual_cn::qwen_token_plan_individual_cn_provider(),
    )
    .with_default_model(36, "qwen3.8-max"),
    BuiltinProviderRegistration::new("together", together::API_KEY_ENV_VARS, |_| {
        together::together_provider()
    })
    .with_request_compat(RequestCompat::Together)
    .with_default_model(25, "moonshotai/Kimi-K3"),
    BuiltinProviderRegistration::new("typesafe", typesafe::API_KEY_ENV_VARS, |_| {
        typesafe::typesafe_provider()
    }),
    BuiltinProviderRegistration::new(
        "vercel-ai-gateway",
        vercel_ai_gateway::API_KEY_ENV_VARS,
        |_| vercel_ai_gateway::vercel_ai_gateway_provider(),
    )
    .with_default_model(12, "zai/glm-5.3"),
    BuiltinProviderRegistration {
        responses_include_encrypted_reasoning: true,
        ..BuiltinProviderRegistration::new("xai", xai::API_KEY_ENV_VARS, xai::xai_provider)
    }
    .with_request_compat(RequestCompat::Xai)
    .with_default_model(13, "grok-4.7"),
    BuiltinProviderRegistration::new("xiaomi", xiaomi::API_KEY_ENV_VARS, |_| {
        xiaomi::xiaomi_provider()
    })
    .with_default_model(37, "mimo-v2.6-pro"),
    BuiltinProviderRegistration::new(
        "xiaomi-token-plan-ams",
        xiaomi_token_plan_ams::API_KEY_ENV_VARS,
        |_| xiaomi_token_plan_ams::xiaomi_token_plan_ams_provider(),
    )
    .with_default_model(39, "mimo-v2.6-pro"),
    BuiltinProviderRegistration::new(
        "xiaomi-token-plan-cn",
        xiaomi_token_plan_cn::API_KEY_ENV_VARS,
        |_| xiaomi_token_plan_cn::xiaomi_token_plan_cn_provider(),
    )
    .with_default_model(38, "mimo-v2.6-pro"),
    BuiltinProviderRegistration::new(
        "xiaomi-token-plan-sgp",
        xiaomi_token_plan_sgp::API_KEY_ENV_VARS,
        |_| xiaomi_token_plan_sgp::xiaomi_token_plan_sgp_provider(),
    )
    .with_default_model(40, "mimo-v2.6-pro"),
    BuiltinProviderRegistration::new("zai", zai::API_KEY_ENV_VARS, |_| zai::zai_provider())
        .with_request_compat(RequestCompat::Zai)
        .with_default_model(16, "glm-5.3"),
    BuiltinProviderRegistration::new("zai-coding-cn", zai_coding_cn::API_KEY_ENV_VARS, |_| {
        zai_coding_cn::zai_coding_cn_provider()
    })
    .with_request_compat(RequestCompat::Zai)
    .with_default_model(17, "glm-5.3"),
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use crate::models_generated::builtin_provider_ids;

    use super::{BUILTIN_PROVIDERS, BuiltinProviderRegistration};

    #[test]
    fn builtin_catalog_manifest_and_registrations_cover_the_same_providers() {
        let manifest: Value = serde_json::from_str(include_str!(
            "../../../../packages/ai/src/providers/data/.manifest.json"
        ))
        .unwrap();
        let manifest_ids: BTreeSet<_> = manifest["files"]
            .as_object()
            .unwrap()
            .keys()
            .map(|file| file.strip_suffix(".json").unwrap())
            .filter(|id| *id != "radius")
            .collect();
        let catalog_ids: BTreeSet<_> = builtin_provider_ids().into_iter().collect();
        let registration_ids: BTreeSet<_> = BUILTIN_PROVIDERS
            .iter()
            .map(BuiltinProviderRegistration::id)
            .collect();

        assert_eq!(catalog_ids, manifest_ids);
        assert_eq!(registration_ids, catalog_ids);
    }
}
