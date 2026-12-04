use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::google_generative_ai_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["GEMINI_API_KEY"];

pub fn google_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("google");
    let mut options = CreateProviderOptions::new(
        "google",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Gemini API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Google".into());
    options.base_url = Some("https://generativelanguage.googleapis.com/v1beta".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(google_generative_ai_api()));
    builtin(options)
}
