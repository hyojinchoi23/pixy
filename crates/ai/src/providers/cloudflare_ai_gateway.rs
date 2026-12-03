use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::types::ProviderAuth,
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{anthropic_messages_api, openai_completions_api, openai_responses_api},
        builtin,
        cloudflare_auth::cloudflare_ai_gateway_auth,
        cloudflare_stream::cloudflare_streams,
    },
};

pub fn cloudflare_ai_gateway_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "cloudflare-ai-gateway",
        ProviderAuth {
            api_key: Some(Arc::new(cloudflare_ai_gateway_auth())),
            oauth: None,
        },
    );
    options.name = Some("Cloudflare AI Gateway".into());
    options.models = provider_catalog("cloudflare-ai-gateway")
        .map(|catalog| catalog.chat())
        .unwrap_or_default();
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        (
            "anthropic-messages".to_owned(),
            cloudflare_streams(anthropic_messages_api()),
        ),
        (
            "openai-completions".to_owned(),
            cloudflare_streams(openai_completions_api()),
        ),
        (
            "openai-responses".to_owned(),
            cloudflare_streams(openai_responses_api()),
        ),
    ])));
    builtin(options)
}
