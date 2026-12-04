use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::mistral_conversations_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["MISTRAL_API_KEY"];

pub fn mistral_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("mistral");
    let mut options = CreateProviderOptions::new(
        "mistral",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Mistral API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Mistral".into());
    options.base_url = Some("https://api.mistral.ai".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(mistral_conversations_api()));
    builtin(options)
}
