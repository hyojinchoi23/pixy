use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::openai_chatgpt::OpenAIChatGPTOAuth,
        types::{AuthContext, Credential, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{openai_decisions_api, openai_responses_api},
        builtin,
    },
    types::{AnyModel, ModelType},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["OPENAI_API_KEY"];

pub fn openai_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let oauth = LazyOAuth::new(
        "OpenAI (ChatGPT subscription)",
        true,
        Some("Sign in with ChatGPT".into()),
        move || {
            let context = auth_context.clone();
            Box::pin(async move {
                OpenAIChatGPTOAuth::system(context)
                    .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
            })
        },
    );
    let mut options = CreateProviderOptions::new(
        "openai",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "OpenAI API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: Some(Arc::new(oauth)),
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
    options.classifiers = Some(IndexMap::from([(
        "openai-decisions".to_owned(),
        openai_decisions_api(),
    )]));
    builtin(options)
}
