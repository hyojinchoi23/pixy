use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{anthropic_messages_api, openai_completions_api},
        builtin,
    },
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["FIREWORKS_API_KEY"];

pub fn fireworks_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("fireworks");
    let mut options = CreateProviderOptions::new(
        "fireworks",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Fireworks API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Fireworks".into());
    options.base_url = Some("https://api.fireworks.ai/inference".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        ("anthropic-messages".to_owned(), anthropic_messages_api()),
        ("openai-completions".to_owned(), openai_completions_api()),
    ])));
    builtin(options)
}
