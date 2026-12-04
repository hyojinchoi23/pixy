use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{anthropic_messages_api, typesafe_system_one_api},
        builtin,
    },
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["AI_GATEWAY_API_KEY"];

pub fn vercel_ai_gateway_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("vercel-ai-gateway");
    let mut options = CreateProviderOptions::new(
        "vercel-ai-gateway",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Vercel AI Gateway API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Vercel AI Gateway".into());
    options.base_url = Some("https://ai-gateway.vercel.sh".into());
    options.models = catalog
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.api = Some(ProviderApis::Single(anthropic_messages_api()));
    options.classifiers = Some(IndexMap::from([(
        "typesafe-system-one".to_owned(),
        typesafe_system_one_api(),
    )]));
    builtin(options)
}
