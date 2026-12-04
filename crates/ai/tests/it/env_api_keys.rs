use pixy_ai::{
    auth::{context::EnvContext, types::AuthContext},
    env_api_keys::{find_env_keys, get_env_api_key},
    types::ProviderEnv,
};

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
    lookup_with_context(provider, &ctx, &overrides)
}

fn lookup_with_context(
    provider: &str,
    ctx: &dyn AuthContext,
    overrides: &ProviderEnv,
) -> (Option<Vec<&'static str>>, Option<String>) {
    (
        find_env_keys(provider, ctx, overrides),
        get_env_api_key(provider, ctx, overrides),
    )
}

#[test]
fn lists_and_returns_each_single_key_providers_environment_key() {
    for (provider, name) in [
        ("ant-ling", "ANT_LING_API_KEY"),
        ("azure", "AZURE_OPENAI_API_KEY"),
        ("baseten", "BASETEN_API_KEY"),
        ("cerebras", "CEREBRAS_API_KEY"),
        ("cloudflare-ai-gateway", "CLOUDFLARE_API_KEY"),
        ("cloudflare-workers-ai", "CLOUDFLARE_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("fireworks", "FIREWORKS_API_KEY"),
        ("github-copilot", "COPILOT_GITHUB_TOKEN"),
        ("google", "GEMINI_API_KEY"),
        ("google-vertex", "GOOGLE_CLOUD_API_KEY"),
        ("groq", "GROQ_API_KEY"),
        ("huggingface", "HF_TOKEN"),
        ("kimi-coding", "KIMI_API_KEY"),
        ("meta", "META_API_KEY"),
        ("minimax", "MINIMAX_API_KEY"),
        ("minimax-cn", "MINIMAX_CN_API_KEY"),
        ("mistral", "MISTRAL_API_KEY"),
        ("moonshotai", "MOONSHOT_API_KEY"),
        ("moonshotai-cn", "MOONSHOT_API_KEY"),
        ("nvidia", "NVIDIA_API_KEY"),
        ("openai", "OPENAI_API_KEY"),
        ("opencode", "OPENCODE_API_KEY"),
        ("opencode-go", "OPENCODE_API_KEY"),
        ("openrouter", "OPENROUTER_API_KEY"),
        ("together", "TOGETHER_API_KEY"),
        ("typesafe", "TYPESAFE_API_KEY"),
        ("vercel-ai-gateway", "AI_GATEWAY_API_KEY"),
        ("xai", "XAI_API_KEY"),
        ("xiaomi", "XIAOMI_API_KEY"),
        ("xiaomi-token-plan-ams", "XIAOMI_TOKEN_PLAN_AMS_API_KEY"),
        ("xiaomi-token-plan-cn", "XIAOMI_TOKEN_PLAN_CN_API_KEY"),
        ("xiaomi-token-plan-sgp", "XIAOMI_TOKEN_PLAN_SGP_API_KEY"),
        ("zai", "ZAI_API_KEY"),
        ("zai-coding-cn", "ZAI_CODING_CN_API_KEY"),
    ] {
        assert_eq!(
            lookup(provider, &[(name, "test-key")]),
            (Some(vec![name]), Some("test-key".into())),
            "{provider}"
        );
    }
}

#[test]
fn lists_qwen_plan_keys_in_priority_order_and_uses_the_first_present_value() {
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
            lookup(provider, &[(shared, "test-shared"), (plan, "test-plan")]),
            (Some(vec![plan, shared]), Some("test-plan".into())),
            "{provider}"
        );
        assert_eq!(
            lookup(provider, &[(plan, "test-plan")]),
            (Some(vec![plan]), Some("test-plan".into())),
            "{provider}"
        );
        assert_eq!(
            lookup(provider, &[(plan, ""), (shared, "test-shared")]),
            (Some(vec![shared]), Some("test-shared".into())),
            "{provider}"
        );
    }
}

#[test]
fn anthropic_bearer_and_api_key_are_both_listed_and_the_api_key_is_returned() {
    assert_eq!(
        lookup(
            "anthropic",
            &[
                ("ANTHROPIC_API_KEY", "test-key"),
                ("ANTHROPIC_AUTH_TOKEN", "test-bearer"),
            ],
        ),
        (
            Some(vec!["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]),
            Some("test-key".into()),
        ),
    );
}

struct VertexContext<'a> {
    values: &'a [(&'a str, &'a str)],
    existing_path: &'a str,
}

impl AuthContext for VertexContext<'_> {
    fn raw_env(&self, name: &str) -> Option<String> {
        self.values
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).into())
    }

    fn file_exists(&self, path: &str) -> bool {
        path == self.existing_path
    }
}

#[test]
fn vertex_adc_requires_credentials_file_project_and_location() {
    let overrides = ProviderEnv::new();
    let lookup = |values: &[(&str, &str)], existing_path: &str| {
        lookup_with_context(
            "google-vertex",
            &VertexContext {
                values,
                existing_path,
            },
            &overrides,
        )
    };
    let default_path = "~/.config/gcloud/application_default_credentials.json";
    let project = ("GOOGLE_CLOUD_PROJECT", "test-project");
    let legacy_project = ("GCLOUD_PROJECT", "test-project");
    let location = ("GOOGLE_CLOUD_LOCATION", "test-location");
    let explicit_path = ("GOOGLE_APPLICATION_CREDENTIALS", "test-credentials.json");
    assert_eq!(
        lookup(&[project, location], default_path),
        (None, Some("<authenticated>".into()))
    );
    assert_eq!(
        lookup(&[legacy_project, location, explicit_path], explicit_path.1),
        (None, Some("<authenticated>".into()))
    );
    for (values, existing_path) in [
        (&[project, location][..], "missing"),
        (&[project, location, explicit_path][..], default_path),
        (&[location][..], default_path),
        (&[project][..], default_path),
    ] {
        assert_eq!(lookup(values, existing_path), (None, None));
    }
    assert_eq!(
        lookup(
            &[project, location, ("GOOGLE_CLOUD_API_KEY", "test-key")],
            default_path,
        ),
        (Some(vec!["GOOGLE_CLOUD_API_KEY"]), Some("test-key".into())),
    );
}

#[test]
fn bedrock_ambient_credentials_are_detected_without_listing_an_api_key() {
    let access_key = ("AWS_ACCESS_KEY_ID", "test-access");
    let secret_key = ("AWS_SECRET_ACCESS_KEY", "test-secret");
    for values in [
        &[("AWS_PROFILE", "test-profile")][..],
        &[access_key, secret_key][..],
        &[("AWS_BEARER_TOKEN_BEDROCK", "test-bearer")][..],
        &[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/test")][..],
        &[(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "http://example.invalid",
        )][..],
        &[("AWS_WEB_IDENTITY_TOKEN_FILE", "test-token-file")][..],
    ] {
        assert_eq!(
            lookup("amazon-bedrock", values),
            (None, Some("<authenticated>".into())),
            "{values:?}",
        );
    }
    for values in [
        &[][..],
        &[access_key][..],
        &[secret_key][..],
        &[("AWS_EC2_INSTANCE_PROFILE_NAME", "test-instance-profile")][..],
    ] {
        assert_eq!(lookup("amazon-bedrock", values), (None, None));
    }
}

#[test]
fn lookup_with_no_declared_keys_ignores_other_providers_environment() {
    let values = [
        ("OPENAI_API_KEY", "test-key"),
        ("AWS_PROFILE", "test-profile"),
        ("CUSTOM_API_KEY", "test-custom-key"),
    ];
    assert_eq!(lookup("custom", &values), (None, None));
    assert_eq!(lookup("openai-codex", &values), (None, None));
}

#[test]
fn ignores_generic_github_tokens_for_copilot() {
    assert_eq!(
        lookup(
            "github-copilot",
            &[("GH_TOKEN", "gh-token"), ("GITHUB_TOKEN", "github-token")]
        ),
        (None, None)
    );
}

#[test]
fn resolves_copilot_github_token() {
    assert_eq!(
        lookup(
            "github-copilot",
            &[
                ("COPILOT_GITHUB_TOKEN", "copilot-token"),
                ("GH_TOKEN", "gh-token"),
                ("GITHUB_TOKEN", "github-token")
            ]
        ),
        (
            Some(vec!["COPILOT_GITHUB_TOKEN"]),
            Some("copilot-token".into())
        ),
    );
}

#[test]
fn resolves_zai_china_coding_plan_key() {
    assert_eq!(
        lookup(
            "zai-coding-cn",
            &[("ZAI_CODING_CN_API_KEY", "zai-coding-cn-token")]
        ),
        (
            Some(vec!["ZAI_CODING_CN_API_KEY"]),
            Some("zai-coding-cn-token".into())
        )
    );
}

#[test]
fn reports_anthropic_auth_token_and_prefers_oauth_for_api_key() {
    assert_eq!(
        lookup(
            "anthropic",
            &[
                ("ANTHROPIC_AUTH_TOKEN", "auth-token"),
                ("ANTHROPIC_OAUTH_TOKEN", "oauth-token"),
                ("ANTHROPIC_API_KEY", "api-key")
            ]
        ),
        (
            Some(vec![
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_OAUTH_TOKEN",
                "ANTHROPIC_API_KEY"
            ]),
            Some("oauth-token".into())
        ),
    );
}

#[test]
fn does_not_use_anthropic_auth_token_as_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_AUTH_TOKEN", "auth-token")]),
        (Some(vec!["ANTHROPIC_AUTH_TOKEN"]), None)
    );
}

#[test]
fn preserves_anthropic_oauth_token_as_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_OAUTH_TOKEN", "oauth-token")]),
        (
            Some(vec!["ANTHROPIC_OAUTH_TOKEN"]),
            Some("oauth-token".into())
        )
    );
}

#[test]
fn falls_back_to_anthropic_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_API_KEY", "api-key")])
            .1
            .as_deref(),
        Some("api-key")
    );
}
