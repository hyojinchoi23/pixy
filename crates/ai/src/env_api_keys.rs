use crate::{
    auth::types::AuthContext,
    providers::registration::{BuiltinProviderRegistration, builtin_provider},
    types::ProviderEnv,
};

pub const ANTHROPIC_AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
pub const ANTHROPIC_OAUTH_TOKEN_ENV: &str = "ANTHROPIC_OAUTH_TOKEN";
pub const ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub const ANTHROPIC_FEDERATION_RULE_ID_ENV: &str = "ANTHROPIC_FEDERATION_RULE_ID";
pub const ANTHROPIC_ORGANIZATION_ID_ENV: &str = "ANTHROPIC_ORGANIZATION_ID";
pub const ANTHROPIC_SERVICE_ACCOUNT_ID_ENV: &str = "ANTHROPIC_SERVICE_ACCOUNT_ID";
pub const ANTHROPIC_IDENTITY_TOKEN_FILE_ENV: &str = "ANTHROPIC_IDENTITY_TOKEN_FILE";
pub const ANTHROPIC_WORKSPACE_ID_ENV: &str = "ANTHROPIC_WORKSPACE_ID";

pub(crate) fn api_key_env_vars(provider: &str) -> &'static [&'static str] {
    builtin_provider(provider).map_or(&[], |entry| entry.api_key_env_vars)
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

fn present_env_keys(
    provider: &BuiltinProviderRegistration,
    ctx: &dyn AuthContext,
    env: &ProviderEnv,
) -> (Option<&'static str>, Vec<&'static str>) {
    let is_present = |name| provider_env_value(ctx, env, name).is_some();
    let bearer_token = provider
        .bearer_token_env_var
        .filter(|name| is_present(name));
    let api_keys = provider
        .api_key_env_vars
        .iter()
        .copied()
        .filter(|name| is_present(name))
        .collect();
    (bearer_token, api_keys)
}

pub fn find_env_keys(
    provider: &str,
    ctx: &dyn AuthContext,
    env: &ProviderEnv,
) -> Option<Vec<&'static str>> {
    let (bearer_token, mut api_keys) = present_env_keys(builtin_provider(provider)?, ctx, env);
    if let Some(name) = bearer_token {
        api_keys.insert(0, name);
    }
    (!api_keys.is_empty()).then_some(api_keys)
}

pub fn get_env_api_key(provider: &str, ctx: &dyn AuthContext, env: &ProviderEnv) -> Option<String> {
    let provider = builtin_provider(provider)?;
    let (_, api_keys) = present_env_keys(provider, ctx, env);
    if let Some(&name) = api_keys.first() {
        return provider_env_value(ctx, env, name);
    }

    provider
        .detect_ambient_auth
        .filter(|detect| detect(ctx, env))
        .map(|_| "<authenticated>".into())
}
