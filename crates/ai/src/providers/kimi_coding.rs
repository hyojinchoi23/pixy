use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_completions_api, builtin},
};

pub fn kimi_coding_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "kimi-coding",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Kimi API key",
                &["KIMI_API_KEY"],
            ))),
            oauth: None,
        },
    );
    options.name = Some("Kimi For Coding".into());
    options.base_url = Some("https://api.kimi.com/coding/v1".into());
    options.models = provider_models("kimi-coding");
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
