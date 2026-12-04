use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["XIAOMI_TOKEN_PLAN_SGP_API_KEY"];

pub fn xiaomi_token_plan_sgp_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("xiaomi-token-plan-sgp");
    let mut options = CreateProviderOptions::new(
        "xiaomi-token-plan-sgp",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Xiaomi Token Plan SGP API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Xiaomi Token Plan SGP".into());
    options.base_url = Some("https://token-plan-sgp.xiaomimimo.com/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
