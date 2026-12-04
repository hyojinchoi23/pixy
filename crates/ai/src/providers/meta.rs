use std::sync::Arc;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::meta::MetaOAuth,
        types::{AuthContext, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_responses_api, builtin},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["META_API_KEY"];

pub fn meta_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "meta",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "Meta Model API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: Some(Arc::new(LazyOAuth::new(
                "Meta (Muse subscription)",
                true,
                Some("Sign in with Meta".into()),
                move || {
                    let context = auth_context.clone();
                    Box::pin(async move {
                        MetaOAuth::system(context)
                            .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
    );
    options.name = Some("Meta".into());
    options.base_url = Some("https://api.meta.ai/v1".into());
    options.models = provider_models("meta");
    options.api = Some(ProviderApis::Single(openai_responses_api()));
    builtin(options)
}
