use crate::{auth::types::AuthContext, types::ProviderEnv};

pub fn get_provider_env_value(
    context: &dyn AuthContext,
    env: &ProviderEnv,
    name: &str,
) -> Option<String> {
    crate::env_api_keys::provider_env_value(context, env, name)
}
