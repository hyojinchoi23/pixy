use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{openai_completions_api, typesafe_system_one_api},
        builtin,
    },
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["BASETEN_API_KEY"];

pub fn baseten_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("baseten");
    let mut options = CreateProviderOptions::new(
        "baseten",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Baseten API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Baseten".into());
    options.base_url = Some("https://inference.baseten.co/v1".into());
    options.models = catalog
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    options.classifiers = Some(IndexMap::from([(
        "typesafe-system-one".to_owned(),
        typesafe_system_one_api(),
    )]));
    builtin(options)
}
