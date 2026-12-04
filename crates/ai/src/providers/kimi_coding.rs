use std::sync::Arc;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::kimi_coding::KimiCodingOAuth,
        types::{AuthContext, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_completions_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["KIMI_API_KEY"];

pub fn kimi_coding_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "kimi-coding",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth("Kimi API key", API_KEY_ENV_VARS))),
            oauth: Some(Arc::new(LazyOAuth::new(
                "Kimi Code (subscription)",
                true,
                Some("Sign in with Kimi Code".into()),
                move || {
                    let context = auth_context.clone();
                    Box::pin(async move {
                        KimiCodingOAuth::system(context)
                            .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
    );
    options.name = Some("Kimi For Coding".into());
    options.base_url = Some("https://api.kimi.com/coding/v1".into());
    options.models = provider_models("kimi-coding");
    options.api = Some(ProviderApis::Single(openai_completions_api()));
    builtin(options)
}
