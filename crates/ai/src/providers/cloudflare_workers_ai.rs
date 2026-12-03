use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::types::ProviderAuth,
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{cloudflare_workers_ai_system_one_api, openai_completions_api},
        builtin,
        cloudflare_auth::cloudflare_workers_ai_auth,
        cloudflare_stream::{cloudflare_classifier, cloudflare_streams},
    },
};

pub fn cloudflare_workers_ai_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "cloudflare-workers-ai",
        ProviderAuth {
            api_key: Some(Arc::new(cloudflare_workers_ai_auth())),
            oauth: None,
        },
    );
    options.name = Some("Cloudflare Workers AI".into());
    options.models = provider_catalog("cloudflare-workers-ai")
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.api = Some(ProviderApis::Single(cloudflare_streams(
        openai_completions_api(),
    )));
    options.classifiers = Some(IndexMap::from([(
        "cloudflare-workers-ai-system-one".to_owned(),
        cloudflare_classifier(cloudflare_workers_ai_system_one_api()),
    )]));
    builtin(options)
}
