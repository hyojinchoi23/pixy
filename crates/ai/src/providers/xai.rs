use std::sync::Arc;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::xai::XaiOAuth,
        types::{AuthContext, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_responses_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["XAI_API_KEY"];

pub fn xai_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "xai",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth("xAI API key", API_KEY_ENV_VARS))),
            oauth: Some(Arc::new(LazyOAuth::new(
                "xAI (Grok/X subscription)",
                true,
                Some("Sign in with SuperGrok or X Premium".into()),
                move || {
                    let context = auth_context.clone();
                    Box::pin(async move {
                        XaiOAuth::system(context).map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
    );
    options.name = Some("xAI".into());
    options.base_url = Some("https://api.x.ai/v1".into());
    options.models = provider_models("xai");
    options.api = Some(ProviderApis::Single(openai_responses_api()));
    builtin(options)
}
