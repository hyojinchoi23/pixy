use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["DEEPSEEK_API_KEY"];

pub fn deepseek_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("deepseek");
    let mut options = CreateProviderOptions::new(
        "deepseek",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "DeepSeek API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("DeepSeek".into());
    options.base_url = Some("https://api.deepseek.com".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
