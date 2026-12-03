use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_responses_api, builtin},
};

pub fn xai_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "xai",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth("xAI API key", &["XAI_API_KEY"]))),
            oauth: None,
        },
    );
    options.name = Some("xAI".into());
    options.base_url = Some("https://api.x.ai/v1".into());
    options.models = provider_models("xai");
    options.api = Some(ProviderApis::Single(openai_responses_api()));
    builtin(options)
}
