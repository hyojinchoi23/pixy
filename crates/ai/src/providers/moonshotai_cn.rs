use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

use super::moonshotai::API_KEY_ENV_VARS;

pub fn moonshotai_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("moonshotai-cn");
    let mut options = CreateProviderOptions::new(
        "moonshotai-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Moonshot AI API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Moonshot AI CN".into());
    options.base_url = Some("https://api.moonshot.cn/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
