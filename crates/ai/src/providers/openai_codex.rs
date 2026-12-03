use std::sync::Arc;

use crate::{
    auth::{
        helpers::LazyOAuth,
        oauth::openai_codex::OpenAICodexOAuth,
        types::{AuthContext, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_models,
    providers::{api_streams::openai_codex_responses_api, builtin},
};

pub fn openai_codex_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let oauth = LazyOAuth::new("OpenAI (ChatGPT Plus/Pro)", true, None, move || {
        let context = auth_context.clone();
        Box::pin(async move {
            OpenAICodexOAuth::system(context).map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
        })
    });
    let mut options = CreateProviderOptions::new(
        "openai-codex",
        ProviderAuth {
            api_key: None,
            oauth: Some(Arc::new(oauth)),
        },
    );
    options.name = Some("OpenAI Codex".into());
    options.base_url = Some("https://chatgpt.com/backend-api".into());
    options.models = provider_models("openai-codex");
    options.api = Some(ProviderApis::Single(openai_codex_responses_api()));
    builtin(options)
}
