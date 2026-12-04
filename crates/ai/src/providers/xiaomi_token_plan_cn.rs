use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["XIAOMI_TOKEN_PLAN_CN_API_KEY"];

pub fn xiaomi_token_plan_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("xiaomi-token-plan-cn");
    let mut options = CreateProviderOptions::new(
        "xiaomi-token-plan-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Xiaomi Token Plan CN API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Xiaomi Token Plan CN".into());
    options.base_url = Some("https://token-plan-cn.xiaomimimo.com/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
