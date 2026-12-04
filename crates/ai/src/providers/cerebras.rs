use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["CEREBRAS_API_KEY"];

pub fn cerebras_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("cerebras");
    let mut options = CreateProviderOptions::new(
        "cerebras",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Cerebras API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Cerebras".into());
    options.base_url = Some("https://api.cerebras.ai/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
