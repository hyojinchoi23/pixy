use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::anthropic_messages_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["MINIMAX_CN_API_KEY"];

pub fn minimax_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("minimax-cn");
    let mut options = CreateProviderOptions::new(
        "minimax-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "MiniMax CN API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("MiniMax CN".into());
    options.base_url = Some("https://api.minimaxi.com/anthropic".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(anthropic_messages_api()));
    builtin(options)
}
