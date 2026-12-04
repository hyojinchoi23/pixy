use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider, ProviderApis},
    models_generated::provider_catalog,
    providers::{
        api_streams::{
            anthropic_messages_api, google_generative_ai_api, openai_completions_api,
            openai_responses_api, typesafe_system_one_api,
        },
        builtin,
        opencode_headers::with_open_code_session_header,
    },
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["OPENCODE_API_KEY"];

pub fn opencode_provider() -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "opencode",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "OpenCode API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("OpenCode Zen".into());
    options.models = provider_catalog("opencode")
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        (
            "anthropic-messages".to_owned(),
            with_open_code_session_header(anthropic_messages_api()),
        ),
        (
            "google-generative-ai".to_owned(),
            with_open_code_session_header(google_generative_ai_api()),
        ),
        (
            "openai-completions".to_owned(),
            with_open_code_session_header(openai_completions_api()),
        ),
        (
            "openai-responses".to_owned(),
            with_open_code_session_header(openai_responses_api()),
        ),
    ])));
    options.classifiers = Some(IndexMap::from([(
        "typesafe-system-one".to_owned(),
        typesafe_system_one_api(),
    )]));
    builtin(options)
}
