use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_responses_api, builtin},
};

pub fn meta_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "meta",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Meta Model API key",
                &["META_API_KEY"],
            ))),
            oauth: None,
        },
    );
    options.name = Some("Meta".into());
    options.base_url = Some("https://api.meta.ai/v1".into());
    options.models = provider_models("meta");
    options.api = Some(ProviderApis::Single(openai_responses_api()));
    builtin(options)
}
