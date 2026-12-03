use std::sync::Arc;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{api_streams::openai_completions_api, builtin},
};

pub fn qwen_token_plan_individual_cn_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("qwen-token-plan-individual-cn");
    let mut options = CreateProviderOptions::new(
        "qwen-token-plan-individual-cn",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Qwen Token Plan Individual CN API key",
                &[
                    "QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY",
                    "QWEN_TOKEN_PLAN_CN_API_KEY",
                ],
            ))),
            oauth: None,
        },
    );
    options.name = Some("Qwen Token Plan Individual CN".into());
    options.base_url = Some("https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1".into());
    options.models = catalog.map(|catalog| catalog.chat()).unwrap_or_default();
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
