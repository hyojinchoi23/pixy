use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures::StreamExt;
use indexmap::IndexMap;
use serde_json::Value;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::openrouter::OpenRouterOAuth,
        types::{
            AuthContext, AuthError, AuthErrorKind, AuthResultValue, Credential, OAuthAuth,
            ProviderAuth,
        },
    },
    models::{CreateProviderOptions, Provider, ProviderApis, RefreshModelsContext},
    models_generated::provider_catalog,
    providers::{
        api_streams::{
            anthropic_messages_api, openai_completions_api, openrouter_chat_images_api,
            openrouter_images_api, typesafe_system_one_api,
        },
        builtin,
        openrouter_api::{OpenRouterModel, open_router_cost},
    },
    types::{AnyModel, Model},
    utils::http::{Fetch, HttpHeaders, HttpRequest},
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["OPENROUTER_API_KEY"];

const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
const OPENROUTER_USER_MODELS_TIMEOUT: Duration = Duration::from_secs(15);

fn source_error(message: impl Into<String>) -> AuthError {
    AuthError::new(AuthErrorKind::ModelSource, message)
}

pub async fn personalize_openrouter_catalog(
    catalog: Vec<AnyModel>,
    context: &RefreshModelsContext,
    fetch: &dyn Fetch,
) -> AuthResultValue<Vec<AnyModel>> {
    let key = match &context.credential {
        Some(Credential::OAuth(credential)) => Some(credential.access.clone()),
        Some(Credential::ApiKey(credential)) => credential.key.clone(),
        None => None,
    };
    let Some(key) = key.filter(|key| !key.is_empty()) else {
        return Ok(catalog);
    };
    let base_url = context.base_url.as_deref().unwrap_or(OPENROUTER_BASE_URL);
    let request = HttpRequest {
        method: "GET".into(),
        url: format!("{}/models/user", base_url.trim_end_matches('/')),
        headers: HttpHeaders::from([
            ("accept".into(), "application/json".into()),
            ("authorization".into(), format!("Bearer {key}")),
        ]),
        body: Value::Null,
        body_bytes: Some(Bytes::new()),
    };
    let work = async {
        let response = fetch
            .fetch(&request)
            .await
            .map_err(|error| source_error(error.message))?;
        let status = response.info.status;
        if matches!(status, 401 | 403 | 404) {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(source_error(format!(
                "OpenRouter model list request failed: {status}"
            )));
        }
        let mut body = Vec::new();
        if let Some(mut stream) = response.body {
            while let Some(chunk) = stream.next().await {
                body.extend_from_slice(&chunk.map_err(|error| source_error(error.message))?);
            }
        }
        Ok(Some(body))
    };
    let body = tokio::select! {
        biased;
        () = context.signal.cancelled() => return Err(AuthError::cancelled()),
        outcome = tokio::time::timeout(OPENROUTER_USER_MODELS_TIMEOUT, work) => {
            outcome.map_err(|_| source_error("OpenRouter model list request timed out"))??
        }
    };
    let Some(body) = body else {
        return Ok(catalog);
    };
    let invalid = || source_error("Invalid OpenRouter model list response");
    let parsed: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    let Some(Value::Array(entries)) = parsed.get("data") else {
        return Err(invalid());
    };
    let mut allowed: IndexMap<String, OpenRouterModel> = IndexMap::new();
    for entry in entries {
        if let Ok(model) = serde_json::from_value::<OpenRouterModel>(entry.clone()) {
            allowed.insert(model.id.clone(), model);
        }
    }
    Ok(catalog
        .into_iter()
        .filter_map(|model| {
            let AnyModel::Chat(chat) = &model else {
                return Some(model);
            };
            let entry = allowed.get(&chat.id)?;
            let positive = |value: Option<i64>| value.filter(|value| *value != 0);
            let mut personalized: Model = (**chat).clone();
            personalized.context_window = positive(
                entry
                    .top_provider
                    .as_ref()
                    .and_then(|provider| provider.context_length),
            )
            .or(positive(entry.context_length))
            .unwrap_or(chat.context_window);
            personalized.max_tokens = positive(
                entry
                    .top_provider
                    .as_ref()
                    .and_then(|provider| provider.max_completion_tokens),
            )
            .unwrap_or(chat.max_tokens);
            if let Some(pricing) = &entry.pricing {
                personalized.cost = open_router_cost(Some(pricing));
            }
            Some(AnyModel::Chat(Arc::new(personalized)))
        })
        .collect())
}

pub fn openrouter_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        "openrouter",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "OpenRouter API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: Some(Arc::new(LazyOAuth::new(
                "OpenRouter OAuth",
                false,
                Some("Sign in with OpenRouter".into()),
                move || {
                    let context = auth_context.clone();
                    Box::pin(async move {
                        OpenRouterOAuth::system(context)
                            .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
                    })
                },
            ))),
        },
    );
    options.name = Some("OpenRouter".into());
    options.base_url = Some(OPENROUTER_BASE_URL.into());
    options.models = provider_catalog("openrouter")
        .map(|catalog| catalog.all())
        .unwrap_or_default();
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        ("anthropic-messages".to_owned(), anthropic_messages_api()),
        ("openai-completions".to_owned(), openai_completions_api()),
    ])));
    options.images = Some(IndexMap::from([
        (
            "openrouter-chat-images".to_owned(),
            openrouter_chat_images_api(),
        ),
        ("openrouter-images".to_owned(), openrouter_images_api()),
    ]));
    options.classifiers = Some(IndexMap::from([(
        "typesafe-system-one".to_owned(),
        typesafe_system_one_api(),
    )]));
    builtin(options)
}
