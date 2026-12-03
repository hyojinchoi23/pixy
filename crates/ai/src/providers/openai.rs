use std::sync::Arc;

use crate::{
    auth::{
        helpers::env_api_key_auth,
        types::{Credential, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_responses_api, builtin},
    types::{AnyModel, ModelType},
};

pub fn openai_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "openai",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "OpenAI API key",
                &["OPENAI_API_KEY"],
            ))),
            oauth: None,
        },
    );
    options.name = Some("OpenAI".into());
    options.base_url = Some("https://api.openai.com/v1".into());
    options.models = provider_catalog("openai")
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.filter_all_models = Some(Arc::new(|models: Vec<AnyModel>, credential| {
        if matches!(credential, Some(Credential::OAuth(_))) {
            models
                .into_iter()
                .filter(|model| model.model_type() != ModelType::Classifier)
                .collect()
        } else {
            models
        }
    }));
    options.api = Some(ProviderApis::Single(openai_responses_api()));
    builtin(options)
}
