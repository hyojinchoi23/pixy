use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use futures::StreamExt;
use indexmap::IndexMap;
use pixy_ai::{
    auth::{
        helpers::env_api_key_auth,
        types::{
            ApiKeyAuth, ApiKeyCredential, AuthContext, AuthEvent, AuthFuture, AuthPrompt,
            AuthResult, ModelAuth, ProviderAuth,
        },
    },
    models::{
        CreateModelsOptions, CreateProviderOptions, ModelsRefreshOptions, ModelsRequestTransforms,
        ProviderApis, ProviderStreams, create_models, create_provider,
        get_supported_thinking_levels,
    },
    models_generated::{
        builtin_catalog, builtin_provider_ids, is_copilot_catalog_key, provider_catalog,
    },
    models_store::{InMemoryModelsStore, ModelsStore},
    providers::{
        all::{
            builtin_models, builtin_providers, get_all_builtin_models,
            get_builtin_classifier_model, get_builtin_classifier_models, get_builtin_image_model,
            get_builtin_image_models, get_builtin_model, get_builtin_models, get_builtin_providers,
        },
        amazon_bedrock::amazon_bedrock_provider,
        anthropic::anthropic_provider,
        cloudflare_ai_gateway::cloudflare_ai_gateway_provider,
        cloudflare_workers_ai::cloudflare_workers_ai_provider,
        faux::{faux_assistant_message, faux_provider},
        google_vertex::google_vertex_provider,
        registration::builtin_provider,
    },
    types::{AnyModel, Model, ProviderEnv, SimpleStreamOptions, ThinkingLevel},
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::support::{
    Interaction,
    models::{AmbientAuth, FakeContext, RecordingStreams, TestProvider, api_model, chat_context},
};

fn builtin(provider: &str, id: &str) -> Arc<Model> {
    get_builtin_model(provider, id).unwrap_or_else(|| panic!("missing {provider}/{id}"))
}

fn compat(model: &Model) -> Value {
    serde_json::to_value(&model.compat).expect("compat")
}

fn answers(values: &[&str]) -> Arc<Mutex<VecDeque<String>>> {
    Arc::new(Mutex::new(
        values.iter().map(|value| (*value).into()).collect(),
    ))
}

fn interaction(
    queue: Arc<Mutex<VecDeque<String>>>,
    events: Arc<Mutex<Vec<AuthEvent>>>,
) -> impl pixy_ai::auth::types::AuthInteraction {
    Interaction {
        prompt: move |_: AuthPrompt, _| -> AuthFuture<'static, String> {
            let answer = queue.lock().expect("answers").pop_front().expect("answer");
            Box::pin(async move { Ok(answer) })
        },
        notify: move |event| events.lock().expect("events").push(event),
    }
}

#[test]
fn builtin_catalog_preserves_provider_order() {
    let expected = [
        "amazon-bedrock",
        "ant-ling",
        "anthropic",
        "azure",
        "baseten",
        "cerebras",
        "cloudflare-ai-gateway",
        "cloudflare-workers-ai",
        "deepseek",
        "fireworks",
        "github-copilot",
        "google-vertex",
        "google",
        "groq",
        "huggingface",
        "kimi-coding",
        "meta",
        "minimax-cn",
        "minimax",
        "mistral",
        "moonshotai-cn",
        "moonshotai",
        "nvidia",
        "openai-codex",
        "openai",
        "opencode-go",
        "opencode",
        "openrouter",
        "qwen-token-plan-cn",
        "qwen-token-plan-individual-cn",
        "qwen-token-plan-individual",
        "qwen-token-plan",
        "together",
        "typesafe",
        "vercel-ai-gateway",
        "xai",
        "xiaomi-token-plan-ams",
        "xiaomi-token-plan-cn",
        "xiaomi-token-plan-sgp",
        "xiaomi",
        "zai-coding-cn",
        "zai",
    ];
    assert_eq!(builtin_provider_ids(), expected);
    assert_eq!(get_builtin_providers(), expected);
    assert_eq!(
        builtin_catalog()
            .unwrap()
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn builtin_factories_preserve_provider_order_and_display_names() {
    let expected = [
        ("amazon-bedrock", "Amazon Bedrock"),
        ("ant-ling", "Ant Ling"),
        ("anthropic", "Anthropic"),
        ("azure", "Azure"),
        ("baseten", "Baseten"),
        ("cerebras", "Cerebras"),
        ("cloudflare-ai-gateway", "Cloudflare AI Gateway"),
        ("cloudflare-workers-ai", "Cloudflare Workers AI"),
        ("deepseek", "DeepSeek"),
        ("fireworks", "Fireworks"),
        ("github-copilot", "GitHub Copilot"),
        ("google", "Google"),
        ("google-vertex", "Google Vertex AI"),
        ("groq", "Groq"),
        ("huggingface", "Hugging Face"),
        ("kimi-coding", "Kimi For Coding"),
        ("meta", "Meta"),
        ("minimax", "MiniMax"),
        ("minimax-cn", "MiniMax CN"),
        ("mistral", "Mistral"),
        ("moonshotai", "Moonshot AI"),
        ("moonshotai-cn", "Moonshot AI CN"),
        ("nvidia", "NVIDIA"),
        ("openai", "OpenAI"),
        ("openai-codex", "OpenAI Codex"),
        ("opencode", "OpenCode Zen"),
        ("opencode-go", "OpenCode Go"),
        ("openrouter", "OpenRouter"),
        ("qwen-token-plan", "Qwen Token Plan Team"),
        ("qwen-token-plan-cn", "Qwen Token Plan Team CN"),
        ("qwen-token-plan-individual", "Qwen Token Plan Individual"),
        (
            "qwen-token-plan-individual-cn",
            "Qwen Token Plan Individual CN",
        ),
        ("together", "Together"),
        ("typesafe", "TypeSafe"),
        ("vercel-ai-gateway", "Vercel AI Gateway"),
        ("xai", "xAI"),
        ("xiaomi", "Xiaomi"),
        ("xiaomi-token-plan-ams", "Xiaomi Token Plan AMS"),
        ("xiaomi-token-plan-cn", "Xiaomi Token Plan CN"),
        ("xiaomi-token-plan-sgp", "Xiaomi Token Plan SGP"),
        ("zai", "Z.AI"),
        ("zai-coding-cn", "Z.AI Coding CN"),
    ];
    for providers in [
        builtin_providers(FakeContext::new(&[], &[])),
        builtin_models(CreateModelsOptions::default()).get_providers(),
    ] {
        let actual: Vec<_> = providers
            .iter()
            .map(|provider| (provider.id(), provider.name()))
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn copilot_catalog_keys_are_distinct_from_model_ids() {
    assert!(is_copilot_catalog_key("chat:gpt-6.1-sol"));
    assert!(!is_copilot_catalog_key("gpt-6.1-sol"));
    assert!(get_builtin_model("github-copilot", "chat:gpt-6.1-sol").is_none());
    assert_eq!(builtin("github-copilot", "gpt-6.1-sol").id, "gpt-6.1-sol");

    assert!(is_copilot_catalog_key("classifier:microsoft-decision-1"));
    assert!(!is_copilot_catalog_key("microsoft-decision-1"));
    assert!(
        get_builtin_classifier_model("github-copilot", "classifier:microsoft-decision-1").is_none()
    );
    assert_eq!(
        get_builtin_classifier_model("github-copilot", "microsoft-decision-1")
            .unwrap()
            .id,
        "microsoft-decision-1"
    );
}

#[test]
fn builtin_registration_links_provider_ids_to_their_catalog_and_factory() {
    let context = FakeContext::new(&[], &[]);
    for id in builtin_provider_ids() {
        let registration = builtin_provider(id).unwrap();
        assert_eq!(registration.id(), id);
        assert!(std::ptr::eq(
            registration.catalog().unwrap(),
            provider_catalog(id).unwrap()
        ));
        assert_eq!(registration.create(context.clone()).id(), id);
    }
    assert!(builtin_provider("radius").is_none());
    assert!(builtin_provider("not-a-provider").is_none());
}

#[test]
fn builtin_registration_reuses_oauth_and_stream_dispatch() {
    let registration = builtin_provider("github-copilot").unwrap();
    let context = FakeContext::new(&[], &[]);
    let oauth = registration.oauth(context.clone()).unwrap();
    assert_eq!(oauth.name(), "GitHub Copilot");
    assert!(oauth.is_subscription());
    assert!(
        builtin_provider("google")
            .unwrap()
            .oauth(context.clone())
            .is_none()
    );

    let model = api_model("unknown-api", "github-copilot", "test-model");
    let error = registration
        .streams(context)
        .stream_simple(model, Default::default(), Default::default())
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Provider github-copilot has no API implementation for \"unknown-api\""
    );
}

#[test]
fn builtin_models_registers_every_builtin_provider_with_models() {
    let models = builtin_models(CreateModelsOptions::default());
    let providers = models.get_providers();
    assert_eq!(
        providers.len(),
        builtin_providers(FakeContext::new(&[], &[])).len()
    );
    assert!(
        providers
            .iter()
            .any(|provider| provider.id() == "anthropic")
    );
    assert_eq!(
        models
            .get_model("anthropic", "claude-haiku-4-5")
            .expect("haiku")
            .api,
        "anthropic-messages"
    );
    assert!(models.get_models(None).len() > 500);
    for provider in &providers {
        let list = models.get_all_models(Some(provider.id()));
        assert!(!list.is_empty(), "{}", provider.id());
        assert!(list.iter().all(|model| model.provider() == provider.id()));
    }
    assert!(providers.iter().all(|provider| provider.id() != "radius"));
    assert!(!get_builtin_providers().contains(&"radius"));
    assert!(get_all_builtin_models("radius").is_empty());
}

#[test]
fn returns_empty_results_for_unknown_provider_ids() {
    assert!(get_builtin_model("not-a-provider", "x").is_none());
    assert!(get_builtin_image_model("not-a-provider", "x").is_none());
    assert!(get_builtin_classifier_model("not-a-provider", "x").is_none());
    assert!(get_builtin_models("not-a-provider").is_empty());
    assert!(get_builtin_image_models("not-a-provider").is_empty());
    assert!(get_builtin_classifier_models("not-a-provider").is_empty());
    assert!(get_all_builtin_models("not-a-provider").is_empty());
}

#[test]
fn stores_native_constrained_sampling_capabilities_in_model_metadata() {
    let gpt4o = builtin("openai", "gpt-4o");
    assert_eq!(compat(&gpt4o)["supportsStrictMode"], true);
    assert!(compat(&gpt4o).get("supportsOpenAIGrammarTools").is_none());
    let gpt54 = compat(&builtin("openai", "gpt-5.4"));
    assert_eq!(gpt54["supportsStrictMode"], true);
    assert_eq!(gpt54["supportsOpenAIGrammarTools"], true);
    assert_eq!(
        compat(&builtin("anthropic", "claude-haiku-4-5"))["supportsStrictTools"],
        true
    );
    let copilot_claude: Vec<_> = get_builtin_models("github-copilot")
        .into_iter()
        .filter(|model| model.api == "anthropic-messages")
        .collect();
    assert!(!copilot_claude.is_empty());
    for model in copilot_claude {
        assert_eq!(compat(&model)["supportsStrictTools"], true);
    }
}

#[test]
fn sends_effort_changes_in_the_conversation_and_warms_the_cache_on_github_copilot() {
    let opus = builtin("github-copilot", "claude-opus-5.5");
    assert_eq!(compat(&opus)["supportsMidConvoEffort"], true);
    assert_eq!(
        serde_json::to_value(&opus.prompt_cache).expect("cache"),
        json!({"short": 300.0, "long": 3600.0})
    );
    assert_eq!(
        compat(&builtin("github-copilot", "gpt-6-sol"))["supportsMidConvoEffort"],
        true
    );
    assert!(
        compat(&builtin("github-copilot", "gpt-5.6-sol"))
            .get("supportsMidConvoEffort")
            .is_none()
    );
}

fn default_resize() -> Value {
    json!({"maxWidth": 2000, "maxHeight": 2000, "maxBytes": 4718592, "jpegQuality": 80})
}

#[test]
fn keeps_the_conservative_resize_profile_on_every_vision_model() {
    let vision: Vec<Arc<Model>> = get_builtin_providers()
        .into_iter()
        .flat_map(get_builtin_models)
        .filter(|model| model.input.contains(&pixy_ai::types::InputModality::Image))
        .collect();
    assert!(!vision.is_empty());
    for model in vision {
        let limits = serde_json::to_value(&model.input_limits).expect("limits");
        assert_eq!(limits["images"]["resize"], default_resize(), "{}", model.id);
    }
}

#[test]
fn records_known_direct_provider_image_request_limits() {
    let limits =
        |provider, id| serde_json::to_value(&builtin(provider, id).input_limits).expect("limits");
    let haiku = limits("anthropic", "claude-haiku-4-5");
    assert_eq!(haiku["maxRequestBytes"], 32 * 1024 * 1024);
    assert_eq!(haiku["images"]["maxPerRequest"], 100);
    assert_eq!(
        limits("anthropic", "claude-opus-5")["images"]["maxPerRequest"],
        600
    );
    assert_eq!(
        limits("amazon-bedrock", "anthropic.claude-haiku-4-5-20251001-v1:0")["images"]["maxPerMessage"],
        20
    );
    let openai = limits("openai", "gpt-4o");
    assert_eq!(openai["maxRequestBytes"], 512 * 1024 * 1024);
    assert_eq!(openai["images"]["maxPerRequest"], 1500);
    let google = limits("google", "gemini-2.5-flash");
    assert_eq!(google["maxRequestBytes"], 20 * 1024 * 1024);
    assert_eq!(google["images"]["maxPerRequest"], 3600);
}

#[test]
fn does_not_infer_image_limits_from_gateway_api_compatibility() {
    let model = get_builtin_models("openrouter")
        .into_iter()
        .find(|model| model.input.contains(&pixy_ai::types::InputModality::Image))
        .expect("vision model");
    assert_eq!(
        serde_json::to_value(&model.input_limits).expect("limits"),
        json!({"images": {"resize": default_resize()}})
    );
}

#[test]
fn uses_models_dev_effort_levels_for_google_thinking_models() {
    use ThinkingLevel::{High, Low, Medium, Minimal};
    for provider in ["google", "google-vertex"] {
        assert!(
            get_supported_thinking_levels(&builtin(provider, "gemini-3.6-flash"))
                .contains(&Minimal)
        );
        assert_eq!(
            get_supported_thinking_levels(&builtin(provider, "gemini-3.8-flash")),
            [Low, Medium, High]
        );
        assert_eq!(
            get_supported_thinking_levels(&builtin(provider, "gemini-3.1-pro-preview")),
            [Low, Medium, High]
        );
    }
    assert_eq!(
        get_supported_thinking_levels(&builtin("opencode", "gemini-3.8-flash")),
        [Low, Medium, High]
    );
    assert_eq!(
        get_supported_thinking_levels(&builtin("google", "gemma-4-31b-it")),
        [Minimal, High]
    );
}

#[test]
fn enables_mid_conversation_system_messages_only_for_verified_models() {
    let models = builtin_models(CreateModelsOptions::default());
    let supported = [
        ("moonshotai", "kimi-k2.6"),
        ("moonshotai", "kimi-k2.7-code"),
        ("moonshotai", "kimi-k2.7-code-highspeed"),
        ("moonshotai", "kimi-k3"),
        ("moonshotai-cn", "kimi-k2.6"),
        ("moonshotai-cn", "kimi-k2.7-code"),
        ("moonshotai-cn", "kimi-k2.7-code-highspeed"),
        ("moonshotai-cn", "kimi-k3"),
        ("fireworks", "accounts/fireworks/models/kimi-k3"),
        ("fireworks", "accounts/fireworks/routers/kimi-k3-fast"),
        ("openai", "gpt-5.4"),
        ("openai", "gpt-5.5"),
        ("openai", "gpt-6-astra"),
        ("openai-codex", "gpt-5.6-sol"),
        ("anthropic", "claude-opus-5"),
        ("opencode", "gpt-5.4"),
        ("opencode", "gpt-5.6-terra"),
        ("opencode-go", "gpt-5.6-luna"),
        ("opencode", "claude-opus-4-8"),
        ("opencode", "claude-opus-5"),
        ("opencode", "kimi-k3"),
        ("opencode-go", "kimi-k3"),
        ("github-copilot", "gpt-6.1-terra"),
        ("github-copilot", "claude-opus-5.5"),
        ("github-copilot", "claude-opus-4.8"),
        ("github-copilot", "kimi-k3"),
        ("github-copilot", "gpt-5.3-codex"),
        ("github-copilot", "mai-code-2-flash"),
        ("deepseek", "deepseek-flash"),
        ("openrouter", "openai/gpt-5.6-terra"),
    ];
    let unsupported = [
        ("fireworks", "accounts/fireworks/models/deepseek-v4p1-flash"),
        ("openai", "gpt-4.1"),
        ("openai", "gpt-5.2"),
        ("anthropic", "claude-sonnet-4-6"),
        ("google", "gemini-2.5-pro"),
        ("opencode", "gpt-5.2"),
        ("opencode", "claude-sonnet-4-5"),
        ("github-copilot", "claude-sonnet-4.6"),
        ("github-copilot", "grok-4.7"),
        ("deepseek", "deepseek-v4-pro"),
        ("openrouter", "anthropic/claude-opus-5"),
        ("openrouter", "moonshotai/kimi-k3"),
        ("openrouter", "openai/gpt-5.6-terra:batch"),
    ];
    for (provider, id) in supported {
        let model = models
            .get_model(provider, id)
            .unwrap_or_else(|| panic!("{provider}/{id}"));
        assert_eq!(
            compat(&model)["supportsMidConvoSystemMessages"],
            true,
            "{provider}/{id}"
        );
    }
    for (provider, id) in unsupported {
        let model = models
            .get_model(provider, id)
            .unwrap_or_else(|| panic!("{provider}/{id}"));
        assert!(
            compat(&model)
                .get("supportsMidConvoSystemMessages")
                .is_none(),
            "{provider}/{id}"
        );
    }
}

#[test]
fn routes_proxied_tool_changes_through_verified_transports_only() {
    let models = builtin_models(CreateModelsOptions::default());
    let compat_of = |provider: &str, id: &str| {
        compat(
            &models
                .get_model(provider, id)
                .unwrap_or_else(|| panic!("{provider}/{id}")),
        )
    };
    for (provider, id) in [
        ("opencode", "gpt-5.6-terra"),
        ("github-copilot", "gpt-6.1-terra"),
    ] {
        let compat = compat_of(provider, id);
        assert_eq!(compat["supportsAdditionalTools"], true, "{provider}/{id}");
        assert!(
            compat.get("supportsToolSearch").is_none(),
            "{provider}/{id}"
        );
    }
    assert!(
        compat_of("opencode", "claude-opus-5")
            .get("supportsMidConvoToolChanges")
            .is_none()
    );
    for (provider, id) in [
        ("anthropic", "claude-opus-5"),
        ("github-copilot", "claude-opus-5.5"),
    ] {
        assert_eq!(
            compat_of(provider, id)["supportsMidConvoToolChanges"],
            true,
            "{provider}/{id}"
        );
    }
    for provider in ["moonshotai", "moonshotai-cn", "opencode", "opencode-go"] {
        assert_eq!(
            compat_of(provider, "kimi-k3")["supportsMidConvoToolAdditions"],
            true,
            "{provider}"
        );
    }
    for provider in ["moonshotai", "moonshotai-cn"] {
        for id in ["kimi-k2.6", "kimi-k2.7-code", "kimi-k2.7-code-highspeed"] {
            assert!(
                compat_of(provider, id)
                    .get("supportsMidConvoToolAdditions")
                    .is_none(),
                "{provider}/{id}"
            );
        }
    }
    assert!(
        compat_of("github-copilot", "kimi-k3")
            .get("supportsMidConvoToolAdditions")
            .is_none()
    );
    assert!(
        compat_of("openrouter", "openai/gpt-5.6-terra")
            .get("supportsMidConvoToolAdditions")
            .is_none()
    );
}

#[test]
fn uses_official_kimi_k3_pricing_for_moonshot_providers() {
    for provider in ["moonshotai", "moonshotai-cn"] {
        assert_eq!(
            serde_json::to_value(&builtin(provider, "kimi-k3").cost).expect("cost"),
            json!({"input": 3.0, "output": 15.0, "cacheRead": 0.3, "cacheWrite": 0.0})
        );
    }
}

#[test]
fn uses_api_equivalent_implied_pricing_for_kimi_coding_subscription_models() {
    let cost = |id| serde_json::to_value(&builtin("kimi-coding", id).cost).expect("cost");
    assert_eq!(
        cost("k3"),
        json!({"input": 3.0, "output": 15.0, "cacheRead": 0.3, "cacheWrite": 0.0})
    );
    assert_eq!(
        cost("kimi-for-coding-highspeed"),
        json!({"input": 1.9, "output": 8.0, "cacheRead": 0.38, "cacheWrite": 0.0})
    );
}

fn models_with(context: Arc<dyn AuthContext>) -> pixy_ai::models::Models {
    create_models(CreateModelsOptions {
        auth_context: Some(context),
        ..Default::default()
    })
}

#[tokio::test]
async fn resolves_anthropic_bearer_auth_from_env_with_auth_token_precedence() {
    let mut models = models_with(FakeContext::new(
        &[
            ("ANTHROPIC_AUTH_TOKEN", "auth-token"),
            ("ANTHROPIC_OAUTH_TOKEN", "oauth-token"),
            ("ANTHROPIC_API_KEY", "api-key"),
        ],
        &[],
    ));
    models.set_provider(anthropic_provider(std::sync::Arc::new(
        pixy_ai::auth::context::EmptyAuthContext,
    )));
    let result = models
        .get_auth("anthropic", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert!(result.auth.api_key.is_none());
    assert_eq!(
        serde_json::to_value(&result.auth.headers).expect("headers"),
        json!({"Authorization": "Bearer auth-token"})
    );
    assert_eq!(result.source.as_deref(), Some("ANTHROPIC_AUTH_TOKEN"));
}

#[tokio::test]
async fn preserves_anthropic_oauth_token_precedence_over_the_api_key() {
    let mut models = models_with(FakeContext::new(
        &[
            ("ANTHROPIC_API_KEY", "key"),
            ("ANTHROPIC_OAUTH_TOKEN", "oauth-token"),
        ],
        &[],
    ));
    models.set_provider(anthropic_provider(std::sync::Arc::new(
        pixy_ai::auth::context::EmptyAuthContext,
    )));
    let result = models
        .get_auth("anthropic", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(result.auth.api_key.as_deref(), Some("oauth-token"));
    assert_eq!(result.source.as_deref(), Some("ANTHROPIC_OAUTH_TOKEN"));
}

#[tokio::test]
async fn runs_provider_owned_bedrock_bearer_token_and_aws_profile_login_flows() {
    let provider = amazon_bedrock_provider();
    let auth = provider.auth().api_key.clone().expect("api key auth");
    let signal = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let bearer = auth
        .login(
            &interaction(answers(&["bearer-token", "bedrock-token"]), events.clone()),
            &signal,
        )
        .await
        .expect("login");
    assert_eq!(
        (bearer.key.as_deref(), bearer.env.is_none()),
        (Some("bedrock-token"), true)
    );

    let profile = auth
        .login(
            &interaction(answers(&["aws-profile", "work"]), events.clone()),
            &signal,
        )
        .await
        .expect("login");
    assert!(profile.key.is_none());
    assert_eq!(
        profile
            .env
            .as_ref()
            .and_then(|env| env.get("AWS_PROFILE"))
            .map(String::as_str),
        Some("work")
    );
    {
        let recorded = events.lock().expect("events");
        assert_eq!(recorded.len(), 1);
        match &recorded[0] {
            AuthEvent::Info { links, .. } => {
                assert_eq!(
                    links[0].label.as_deref(),
                    Some("AWS credential provider chain")
                );
            }
            _ => panic!("expected an info event"),
        }
    }
    let credential = ApiKeyCredential {
        key: None,
        env: Some(ProviderEnv::from([(
            "AWS_PROFILE".to_owned(),
            "work".to_owned(),
        )])),
    };
    let ctx = FakeContext::new(&[], &[]);
    let resolved = auth
        .resolve(&*ctx, Some(&credential), &signal)
        .await
        .expect("resolve")
        .expect("some");
    assert!(resolved.auth.api_key.is_none());
    assert_eq!(
        resolved
            .env
            .as_ref()
            .and_then(|env| env.get("AWS_PROFILE"))
            .map(String::as_str),
        Some("work")
    );
}

#[tokio::test]
async fn reports_bedrock_as_configured_from_ambient_aws_credentials_without_an_api_key() {
    let mut models = models_with(FakeContext::new(&[("AWS_PROFILE", "dev")], &[]));
    models.set_provider(amazon_bedrock_provider());
    let result = models
        .get_auth("amazon-bedrock", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert!(result.auth.api_key.is_none() && result.auth.headers.is_empty());
    assert_eq!(result.source.as_deref(), Some("AWS_PROFILE"));

    let mut unconfigured = models_with(FakeContext::new(&[], &[]));
    unconfigured.set_provider(amazon_bedrock_provider());
    assert!(
        unconfigured
            .get_auth("amazon-bedrock", Default::default())
            .await
            .expect("auth")
            .is_none()
    );
}

#[tokio::test]
async fn carries_the_ambient_bedrock_bearer_token_into_the_request_env() {
    let mut models = models_with(FakeContext::new(
        &[
            ("AWS_BEARER_TOKEN_BEDROCK", "ambient-bearer"),
            ("AWS_REGION", "eu-west-1"),
        ],
        &[],
    ));
    models.set_provider(amazon_bedrock_provider());
    let result = models
        .get_auth("amazon-bedrock", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(result.source.as_deref(), Some("AWS_BEARER_TOKEN_BEDROCK"));
    let env = result.session_env.expect("session env");
    assert_eq!(
        env.get("AWS_BEARER_TOKEN_BEDROCK").map(String::as_str),
        Some("ambient-bearer")
    );
    assert_eq!(env.get("AWS_REGION").map(String::as_str), Some("eu-west-1"));
    assert!(result.env.is_none());
}

#[tokio::test]
async fn requires_cloudflare_workers_ai_account_config_and_returns_scoped_env() {
    let mut missing = models_with(FakeContext::new(&[("CLOUDFLARE_API_KEY", "cf-key")], &[]));
    missing.set_provider(cloudflare_workers_ai_provider());
    assert!(
        missing
            .get_auth("cloudflare-workers-ai", Default::default())
            .await
            .expect("auth")
            .is_none()
    );

    let mut configured = models_with(FakeContext::new(
        &[
            ("CLOUDFLARE_API_KEY", "cf-key"),
            ("CLOUDFLARE_ACCOUNT_ID", "account-id"),
        ],
        &[],
    ));
    configured.set_provider(cloudflare_workers_ai_provider());
    let result = configured
        .get_auth("cloudflare-workers-ai", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(result.auth.api_key.as_deref(), Some("cf-key"));
    assert_eq!(
        serde_json::to_value(&result.env).expect("env"),
        json!({"CLOUDFLARE_ACCOUNT_ID": "account-id"})
    );
}

#[tokio::test]
async fn requires_cloudflare_ai_gateway_account_and_gateway_config_and_returns_scoped_env_headers()
{
    let mut missing = models_with(FakeContext::new(
        &[
            ("CLOUDFLARE_API_KEY", "cf-key"),
            ("CLOUDFLARE_ACCOUNT_ID", "account-id"),
        ],
        &[],
    ));
    missing.set_provider(cloudflare_ai_gateway_provider());
    assert!(
        missing
            .get_auth("cloudflare-ai-gateway", Default::default())
            .await
            .expect("auth")
            .is_none()
    );

    let mut configured = models_with(FakeContext::new(
        &[
            ("CLOUDFLARE_API_KEY", "cf-key"),
            ("CLOUDFLARE_ACCOUNT_ID", "account-id"),
            ("CLOUDFLARE_GATEWAY_ID", "gateway-id"),
        ],
        &[],
    ));
    configured.set_provider(cloudflare_ai_gateway_provider());
    let result = configured
        .get_auth("cloudflare-ai-gateway", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert!(result.auth.api_key.is_none());
    assert_eq!(
        serde_json::to_value(&result.auth.headers).expect("headers"),
        json!({"cf-aig-authorization": "Bearer cf-key", "Authorization": null, "x-api-key": null})
    );
    assert_eq!(
        serde_json::to_value(&result.env).expect("env"),
        json!({"CLOUDFLARE_ACCOUNT_ID": "account-id", "CLOUDFLARE_GATEWAY_ID": "gateway-id"})
    );
}

#[tokio::test]
async fn runs_provider_owned_vertex_api_key_and_adc_login_flows() {
    let provider = google_vertex_provider();
    let auth = provider.auth().api_key.clone().expect("api key auth");
    let signal = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let key = auth
        .login(
            &interaction(answers(&["api-key", "vertex-key"]), events.clone()),
            &signal,
        )
        .await
        .expect("login");
    assert_eq!(key.key.as_deref(), Some("vertex-key"));

    let adc = auth
        .login(
            &interaction(
                answers(&["adc", "project-id", "us-central1"]),
                events.clone(),
            ),
            &signal,
        )
        .await
        .expect("login");
    assert!(adc.key.is_none());
    assert_eq!(
        serde_json::to_value(&adc.env).expect("env"),
        json!({"GOOGLE_CLOUD_PROJECT": "project-id", "GOOGLE_CLOUD_LOCATION": "us-central1"})
    );
    match &events.lock().expect("events")[0] {
        AuthEvent::Info { links, .. } => {
            assert_eq!(
                links[0].label.as_deref(),
                Some("Application Default Credentials")
            );
        }
        _ => panic!("expected an info event"),
    }
    let ctx = FakeContext::new(
        &[],
        &["~/.config/gcloud/application_default_credentials.json"],
    );
    let resolved = auth
        .resolve(&*ctx, Some(&adc), &signal)
        .await
        .expect("resolve")
        .expect("some");
    assert!(resolved.auth.api_key.is_none());
    assert_eq!(
        serde_json::to_value(&resolved.env).expect("env"),
        json!({"GOOGLE_CLOUD_PROJECT": "project-id", "GOOGLE_CLOUD_LOCATION": "us-central1"})
    );
}

#[tokio::test]
async fn resolves_vertex_via_adc_file_plus_project_and_location() {
    let adc = "~/.config/gcloud/application_default_credentials.json";
    let mut configured = models_with(FakeContext::new(
        &[
            ("GOOGLE_CLOUD_PROJECT", "proj"),
            ("GOOGLE_CLOUD_LOCATION", "us-central1"),
        ],
        &[adc],
    ));
    configured.set_provider(google_vertex_provider());
    let result = configured
        .get_auth("google-vertex", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert!(result.auth.api_key.is_none());
    assert!(
        result
            .source
            .as_deref()
            .expect("source")
            .contains("application default")
    );

    let mut partial = models_with(FakeContext::new(
        &[("GOOGLE_CLOUD_PROJECT", "proj")],
        &[adc],
    ));
    partial.set_provider(google_vertex_provider());
    assert!(
        partial
            .get_auth("google-vertex", Default::default())
            .await
            .expect("auth")
            .is_none()
    );

    let mut keyed = models_with(FakeContext::new(
        &[("GOOGLE_CLOUD_API_KEY", "vertex-key")],
        &[],
    ));
    keyed.set_provider(google_vertex_provider());
    let result = keyed
        .get_auth("google-vertex", Default::default())
        .await
        .expect("auth")
        .expect("some");
    assert_eq!(result.auth.api_key.as_deref(), Some("vertex-key"));
}

#[tokio::test]
async fn env_api_key_auth_prefers_the_stored_credential_key_and_falls_back_through_env_vars_in_order()
 {
    let auth = env_api_key_auth("Test key", &["FIRST_KEY", "SECOND_KEY"]);
    let signal = CancellationToken::new();
    let stored = ApiKeyCredential {
        key: Some("stored".into()),
        env: None,
    };
    let resolved = auth
        .resolve(
            &*FakeContext::new(&[("FIRST_KEY", "env")], &[]),
            Some(&stored),
            &signal,
        )
        .await
        .expect("resolve")
        .expect("some");
    assert_eq!(resolved.auth.api_key.as_deref(), Some("stored"));
    assert_eq!(resolved.source.as_deref(), Some("stored credential"));
    let second = auth
        .resolve(
            &*FakeContext::new(&[("SECOND_KEY", "second")], &[]),
            None,
            &signal,
        )
        .await
        .expect("resolve")
        .expect("some");
    assert_eq!(second.auth.api_key.as_deref(), Some("second"));
    assert_eq!(second.source.as_deref(), Some("SECOND_KEY"));
    assert!(
        auth.resolve(&*FakeContext::new(&[], &[]), None, &signal)
            .await
            .expect("resolve")
            .is_none()
    );
}

#[tokio::test]
async fn env_api_key_auth_login_prompts_for_a_secret_and_returns_an_api_key_credential() {
    let auth = env_api_key_auth("Test key", &["TEST_KEY"]);
    let kinds = Arc::new(Mutex::new(Vec::<bool>::new()));
    let recorded = kinds.clone();
    let interaction = Interaction {
        prompt: move |prompt: AuthPrompt, _| -> AuthFuture<'static, String> {
            recorded
                .lock()
                .expect("kinds")
                .push(matches!(prompt, AuthPrompt::Secret { .. }));
            Box::pin(async { Ok("entered-key".into()) })
        },
        notify: |_| {},
    };
    let credential = auth
        .login(&interaction, &CancellationToken::new())
        .await
        .expect("login");
    assert_eq!(credential.key.as_deref(), Some("entered-key"));
    assert_eq!(*kinds.lock().expect("kinds"), [true]);
}

fn mixed_provider(
    calls: &Arc<Mutex<Vec<String>>>,
    api: Option<ProviderApis>,
    models: Vec<Arc<Model>>,
) -> Arc<dyn pixy_ai::models::Provider> {
    let mut options = CreateProviderOptions::new(
        "mixed",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    options.models = models.into_iter().map(AnyModel::Chat).collect();
    options.api = api.or_else(|| {
        Some(ProviderApis::ByApi(IndexMap::from([
            (
                "api-a".to_owned(),
                Arc::new(RecordingStreams {
                    label: "a",
                    calls: calls.clone(),
                }) as Arc<dyn pixy_ai::models::ProviderStreams>,
            ),
            (
                "api-b".to_owned(),
                Arc::new(RecordingStreams {
                    label: "b",
                    calls: calls.clone(),
                }),
            ),
        ])))
    });
    create_provider(options).expect("provider")
}

#[tokio::test]
async fn create_provider_dispatches_on_model_api_for_mixed_api_providers() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let model_a = api_model("api-a", "mixed", "model-a");
    let model_b = api_model("api-b", "mixed", "model-b");
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(mixed_provider(
        &calls,
        None,
        vec![model_a.clone(), model_b.clone()],
    ));
    let models = Arc::new(models);
    for model in [model_a, model_b] {
        models
            .complete_simple(
                model,
                chat_context(),
                Default::default(),
                ModelsRequestTransforms::default(),
            )
            .await
            .expect("complete");
    }
    assert_eq!(*calls.lock().expect("calls"), ["a:model-a", "b:model-b"]);
}

#[tokio::test]
async fn create_provider_merges_provider_resolved_env_into_stream_options() {
    struct Resolving;
    impl ApiKeyAuth for Resolving {
        fn name(&self) -> &str {
            "Test"
        }
        fn resolve<'a>(
            &'a self,
            _ctx: &'a dyn AuthContext,
            _credential: Option<&'a ApiKeyCredential>,
            _signal: &'a CancellationToken,
        ) -> AuthFuture<'a, Option<AuthResult>> {
            Box::pin(async {
                Ok(Some(AuthResult {
                    session_env: None,
                    auth: ModelAuth {
                        api_key: Some("provider-key".into()),
                        ..Default::default()
                    },
                    env: Some(ProviderEnv::from([
                        ("PROVIDER_ONLY".to_owned(), "provider".to_owned()),
                        ("SHARED".to_owned(), "provider".to_owned()),
                    ])),
                    source: None,
                }))
            })
        }
    }
    let mut provider = TestProvider::new("env-provider");
    provider.auth = ProviderAuth {
        api_key: Some(Arc::new(Resolving)),
        oauth: None,
    };
    let calls = provider.calls.clone();
    let model = api_model("api-a", "env-provider", "model-a");
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(provider.with_models(vec![model.clone()]).build());
    let models = Arc::new(models);
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("request-key".into());
    options.stream.env = ProviderEnv::from([
        ("REQUEST_ONLY".to_owned(), "request".to_owned()),
        ("SHARED".to_owned(), "request".to_owned()),
    ]);
    models
        .complete_simple(
            model,
            chat_context(),
            options,
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    let calls = calls.lock().expect("calls");
    assert_eq!(calls[0].options.api_key.as_deref(), Some("request-key"));
    let env: std::collections::BTreeMap<_, _> = calls[0].options.env.iter().collect();
    assert_eq!(
        env,
        [
            (&"PROVIDER_ONLY".to_owned(), &"provider".to_owned()),
            (&"REQUEST_ONLY".to_owned(), &"request".to_owned()),
            (&"SHARED".to_owned(), &"request".to_owned()),
        ]
        .into_iter()
        .collect()
    );
}

#[tokio::test]
async fn create_provider_produces_a_stream_error_for_a_model_whose_api_has_no_implementation() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let provider = mixed_provider(
        &calls,
        Some(ProviderApis::ByApi(IndexMap::from([(
            "api-a".to_owned(),
            Arc::new(RecordingStreams {
                label: "a",
                calls: calls.clone(),
            }) as Arc<dyn pixy_ai::models::ProviderStreams>,
        )]))),
        vec![api_model("api-a", "mixed", "model-a")],
    );
    let error = match provider.stream_simple(
        api_model("api-ghost", "mixed", "model-x"),
        pixy_ai::utils::transcript::normalize_context(chat_context()),
        Default::default(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("expected a stream error"),
    };
    assert!(error.message.contains("no API implementation"));
}

#[tokio::test]
async fn create_provider_lets_a_newer_dynamic_refresh_bypass_and_supersede_older_network_work() {
    let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut options = CreateProviderOptions::new(
        "dynamic",
        ProviderAuth {
            api_key: Some(Arc::new(AmbientAuth)),
            oauth: None,
        },
    );
    options.api = Some(ProviderApis::Single(Arc::new(RecordingStreams {
        label: "a",
        calls,
    })));
    options.fetch_models = Some(Arc::new({
        let fetches = fetches.clone();
        let started = started.clone();
        let release = release.clone();
        move |_| {
            let fetches = fetches.clone();
            let started = started.clone();
            let release = release.clone();
            Box::pin(async move {
                let current = fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if current == 1 {
                    started.notify_one();
                    release.notified().await;
                }
                Ok(vec![
                    serde_json::to_value(&*api_model(
                        "api-a",
                        "dynamic",
                        &format!("listed-{current}"),
                    ))
                    .expect("model"),
                ])
            })
        }
    }));
    let provider = create_provider(options).expect("provider");
    let store = Arc::new(InMemoryModelsStore::default());
    let mut models = create_models(CreateModelsOptions {
        models_store: Some(store.clone()),
        ..Default::default()
    });
    models.set_provider(provider.clone());
    assert!(
        pixy_ai::models::Provider::get_models(&*provider)
            .expect("models")
            .is_empty()
    );
    let models = Arc::new(models);
    let refresh = || ModelsRefreshOptions {
        providers: Some(vec!["dynamic".into()]),
        ..Default::default()
    };
    let first = tokio::spawn({
        let models = models.clone();
        async move { models.refresh(refresh()).await }
    });
    started.notified().await;
    let second = models.refresh(refresh()).await;
    assert!(!second.aborted);
    let first = first.await.expect("first");
    assert!(!first.aborted);
    assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 2);
    let listed = |provider: &Arc<pixy_ai::models::ConfiguredProvider>| -> Vec<String> {
        pixy_ai::models::Provider::get_models(&**provider)
            .expect("models")
            .iter()
            .map(|model| model.id.clone())
            .collect()
    };
    assert_eq!(listed(&provider), ["listed-2"]);
    let stored = store
        .read("dynamic", Default::default())
        .await
        .expect("read")
        .expect("entry");
    assert_eq!(stored.models[0]["id"], "listed-2");
    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(listed(&provider), ["listed-2"]);
    let stored = store
        .read("dynamic", Default::default())
        .await
        .expect("read")
        .expect("entry");
    assert_eq!(stored.models[0]["id"], "listed-2");
}

#[tokio::test]
async fn faux_provider_streams_queued_responses_through_a_models_collection() {
    let faux = faux_provider(Default::default());
    let mut models = create_models(CreateModelsOptions::default());
    models.set_provider(faux.provider.clone());
    let models = Arc::new(models);
    faux.set_responses(vec![
        faux_assistant_message("hello from faux", Default::default()).into(),
    ]);
    let model = models
        .get_models(Some(faux.provider.id()))
        .into_iter()
        .next()
        .expect("model");
    let result = models
        .complete_simple(
            model,
            chat_context(),
            Default::default(),
            ModelsRequestTransforms::default(),
        )
        .await
        .expect("complete");
    result.read(|message| {
        assert_eq!(message.stop_reason, pixy_ai::types::StopReason::Stop);
        assert_eq!(
            serde_json::to_value(&message.content).expect("content"),
            json!([{"type": "text", "text": "hello from faux"}])
        );
    });
    assert_eq!(faux.state().call_count, 1);
    let mut stream = models.stream_simple(
        faux.get_model(None).expect("model"),
        chat_context(),
        Default::default(),
        ModelsRequestTransforms::default(),
    );
    assert!(stream.next().await.is_some());
}

#[test]
fn builtin_providers_have_unique_ids() {
    let providers = builtin_providers(FakeContext::new(&[], &[]));
    let mut ids: Vec<String> = providers
        .iter()
        .map(|provider| provider.id().to_owned())
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), providers.len());
    assert_eq!(ids.len(), 42);
    assert_eq!(ids, {
        let mut catalog: Vec<String> = get_builtin_providers()
            .into_iter()
            .map(str::to_owned)
            .collect();
        catalog.sort();
        catalog
    });
}

#[tokio::test]
async fn keeps_ambient_aws_keys_out_of_the_env_when_a_stored_profile_is_scoped() {
    let mut models = models_with(FakeContext::new(
        &[
            ("AWS_ACCESS_KEY_ID", "AKIAAMBIENT"),
            ("AWS_SECRET_ACCESS_KEY", "ambient-secret"),
        ],
        &[],
    ));
    models.set_provider(amazon_bedrock_provider());
    let auth = amazon_bedrock_provider()
        .auth()
        .api_key
        .clone()
        .expect("api key auth");
    let credential = ApiKeyCredential {
        key: None,
        env: Some(ProviderEnv::from([(
            "AWS_PROFILE".to_owned(),
            "work".to_owned(),
        )])),
    };
    let ctx = FakeContext::new(
        &[
            ("AWS_ACCESS_KEY_ID", "AKIAAMBIENT"),
            ("AWS_SECRET_ACCESS_KEY", "s"),
        ],
        &[],
    );
    let resolved = auth
        .resolve(&*ctx, Some(&credential), &CancellationToken::new())
        .await
        .expect("resolve")
        .expect("some");
    let env = resolved.env.expect("env");
    assert_eq!(env.get("AWS_PROFILE").map(String::as_str), Some("work"));
    assert!(!env.contains_key("AWS_ACCESS_KEY_ID"));
    drop(models);
}

#[tokio::test]
async fn carries_the_session_region_next_to_a_stored_bedrock_api_key() {
    let mut models = models_with(FakeContext::new(&[("AWS_REGION", "eu-west-1")], &[]));
    models.set_provider(amazon_bedrock_provider());
    let result = models
        .get_auth(
            "amazon-bedrock",
            pixy_ai::auth::resolve::AuthResolutionOverrides {
                api_key: Some("stored-key"),
                ..Default::default()
            },
        )
        .await
        .expect("auth")
        .expect("some");
    let env = result.session_env.expect("session env");
    assert_eq!(env.get("AWS_REGION").map(String::as_str), Some("eu-west-1"));
    assert!(result.env.is_none());
}
