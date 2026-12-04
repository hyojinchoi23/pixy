use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const SHARED_API_KEY_ENV_VAR: &str = "QWEN_TOKEN_PLAN_CN_API_KEY";

pub(super) const API_KEY_ENV_VARS: &[&str] =
    &["QWEN_TOKEN_PLAN_TEAM_CN_API_KEY", SHARED_API_KEY_ENV_VAR];

pub fn qwen_token_plan_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("qwen-token-plan-cn");
    let mut options = CreateProviderOptions::new(
        "qwen-token-plan-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Qwen Token Plan Team CN API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Qwen Token Plan Team CN".into());
    options.base_url = Some("https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
