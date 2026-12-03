use crate::{auth::types::AuthContext, types::ProviderEnv};

pub const ANTHROPIC_AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
pub const ANTHROPIC_OAUTH_TOKEN_ENV: &str = "ANTHROPIC_OAUTH_TOKEN";
pub const ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const ANTHROPIC_FEDERATION_RULE_ID_ENV: &str = "ANTHROPIC_FEDERATION_RULE_ID";
pub const ANTHROPIC_ORGANIZATION_ID_ENV: &str = "ANTHROPIC_ORGANIZATION_ID";
pub const ANTHROPIC_SERVICE_ACCOUNT_ID_ENV: &str = "ANTHROPIC_SERVICE_ACCOUNT_ID";
pub const ANTHROPIC_IDENTITY_TOKEN_FILE_ENV: &str = "ANTHROPIC_IDENTITY_TOKEN_FILE";
pub const ANTHROPIC_WORKSPACE_ID_ENV: &str = "ANTHROPIC_WORKSPACE_ID";

pub(crate) fn api_key_env_vars(provider: &str) -> &'static [&'static str] {
    match provider {
        "github-copilot" => &["COPILOT_GITHUB_TOKEN"],
        "anthropic" => &[
            ANTHROPIC_AUTH_TOKEN_ENV,
            ANTHROPIC_OAUTH_TOKEN_ENV,
            ANTHROPIC_API_KEY_ENV,
        ],
        "ant-ling" => &["ANT_LING_API_KEY"],
        "qwen-token-plan" => &["QWEN_TOKEN_PLAN_TEAM_API_KEY", "QWEN_TOKEN_PLAN_API_KEY"],
        "qwen-token-plan-cn" => &[
            "QWEN_TOKEN_PLAN_TEAM_CN_API_KEY",
            "QWEN_TOKEN_PLAN_CN_API_KEY",
        ],
        "qwen-token-plan-individual" => &[
            "QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY",
            "QWEN_TOKEN_PLAN_API_KEY",
        ],
        "qwen-token-plan-individual-cn" => &[
            "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
            "QWEN_TOKEN_PLAN_CN_API_KEY",
        ],
        "openai" => &["OPENAI_API_KEY"],
        "azure" => &["AZURE_OPENAI_API_KEY"],
        "nvidia" => &["NVIDIA_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "google" => &["GEMINI_API_KEY"],
        "google-vertex" => &["GOOGLE_CLOUD_API_KEY"],
        "groq" => &["GROQ_API_KEY"],
        "cerebras" => &["CEREBRAS_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "typesafe" => &["TYPESAFE_API_KEY"],
        "radius" => &["RADIUS_API_KEY"],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "vercel-ai-gateway" => &["AI_GATEWAY_API_KEY"],
        "zai" => &["ZAI_API_KEY"],
        "zai-coding-cn" => &["ZAI_CODING_CN_API_KEY"],
        "mistral" => &["MISTRAL_API_KEY"],
        "minimax" => &["MINIMAX_API_KEY"],
        "minimax-cn" => &["MINIMAX_CN_API_KEY"],
        "moonshotai" => &["MOONSHOT_API_KEY"],
        "moonshotai-cn" => &["MOONSHOT_API_KEY"],
        "huggingface" => &["HF_TOKEN"],
        "fireworks" => &["FIREWORKS_API_KEY"],
        "together" => &["TOGETHER_API_KEY"],
        "baseten" => &["BASETEN_API_KEY"],
        "opencode" => &["OPENCODE_API_KEY"],
        "opencode-go" => &["OPENCODE_API_KEY"],
        "kimi-coding" => &["KIMI_API_KEY"],
        "meta" => &["META_API_KEY"],
        "cloudflare-workers-ai" => &["CLOUDFLARE_API_KEY"],
        "cloudflare-ai-gateway" => &["CLOUDFLARE_API_KEY"],
        "xiaomi" => &["XIAOMI_API_KEY"],
        "xiaomi-token-plan-cn" => &["XIAOMI_TOKEN_PLAN_CN_API_KEY"],
        "xiaomi-token-plan-ams" => &["XIAOMI_TOKEN_PLAN_AMS_API_KEY"],
        "xiaomi-token-plan-sgp" => &["XIAOMI_TOKEN_PLAN_SGP_API_KEY"],
        _ => &[],
    }
}

pub(crate) fn provider_env_value(
    ctx: &dyn AuthContext,
    env: &ProviderEnv,
    name: &str,
) -> Option<String> {
    env.get(name)
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| ctx.raw_env(name).filter(|value| !value.is_empty()))
}

pub fn find_env_keys(
    provider: &str,
    ctx: &dyn AuthContext,
    env: &ProviderEnv,
) -> Option<Vec<&'static str>> {
    let found: Vec<_> = api_key_env_vars(provider)
        .iter()
        .copied()
        .filter(|name| provider_env_value(ctx, env, name).is_some())
        .collect();
    (!found.is_empty()).then_some(found)
}

pub fn get_env_api_key(provider: &str, ctx: &dyn AuthContext, env: &ProviderEnv) -> Option<String> {
    let value = |name| provider_env_value(ctx, env, name);
    if let Some(name) = find_env_keys(provider, ctx, env)
        .into_iter()
        .flatten()
        .find(|name| provider != "anthropic" || *name != ANTHROPIC_AUTH_TOKEN_ENV)
    {
        return value(name);
    }

    let authenticated = match provider {
        "google-vertex" => {
            let credentials = value("GOOGLE_APPLICATION_CREDENTIALS");
            ctx.file_exists(
                credentials
                    .as_deref()
                    .unwrap_or("~/.config/gcloud/application_default_credentials.json"),
            ) && (value("GOOGLE_CLOUD_PROJECT").is_some() || value("GCLOUD_PROJECT").is_some())
                && value("GOOGLE_CLOUD_LOCATION").is_some()
        }
        "amazon-bedrock" => {
            value("AWS_PROFILE").is_some()
                || (value("AWS_ACCESS_KEY_ID").is_some()
                    && value("AWS_SECRET_ACCESS_KEY").is_some())
                || value("AWS_BEARER_TOKEN_BEDROCK").is_some()
                || value("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI").is_some()
                || value("AWS_CONTAINER_CREDENTIALS_FULL_URI").is_some()
                || value("AWS_WEB_IDENTITY_TOKEN_FILE").is_some()
        }
        _ => false,
    };
    authenticated.then(|| "<authenticated>".into())
}
