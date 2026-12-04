use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["ZAI_CODING_CN_API_KEY"];

pub fn zai_coding_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("zai-coding-cn");
    let mut options = CreateProviderOptions::new(
        "zai-coding-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Z.AI Coding CN API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("Z.AI Coding CN".into());
    options.base_url = Some("https://open.bigmodel.cn/api/coding/paas/v4".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
