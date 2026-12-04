use std::{collections::HashSet, sync::Arc};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::Value;

use crate::{
    auth::{
        helpers::{LazyOAuth, env_api_key_auth},
        oauth::{github_copilot::GitHubCopilotOAuth, load::KnownModel},
        types::{AuthContext, Credential, OAuthAuth, ProviderAuth},
    },
    models::{CreateProviderOptions, Provider, ProviderApis, ProviderClassifier},
    models_generated::{builtin_catalog, provider_catalog},
    providers::{
        api_streams::{
            anthropic_messages_api, openai_completions_api, openai_decisions_api,
            openai_responses_api, typesafe_system_one_api,
        },
        builtin,
    },
    types::{
        AnyModel, ClassifierContext, ClassifierModel, ClassifierOptions, ClassifierResult,
        ModelType,
    },
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["COPILOT_GITHUB_TOKEN"];

pub(super) const PROVIDER_ID: &str = "github-copilot";

pub fn is_copilot_catalog_key(key: &str) -> bool {
    builtin_catalog()
        .ok()
        .and_then(|catalog| catalog.get(PROVIDER_ID))
        .is_some_and(|entry| entry.contains_key(key))
}

struct CopilotV1(Arc<dyn ProviderClassifier>);

impl ProviderClassifier for CopilotV1 {
    fn classify(
        &self,
        model: Arc<ClassifierModel>,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> BoxFuture<'static, ClassifierResult> {
        let mut versioned = (*model).clone();
        versioned.base_url = format!("{}/v1", model.base_url.trim_end_matches('/'));
        self.0.classify(Arc::new(versioned), context, options)
    }
}

fn copilot_v1(classifier: Arc<dyn ProviderClassifier>) -> Arc<dyn ProviderClassifier> {
    Arc::new(CopilotV1(classifier))
}

fn account_model_ids(credential: Option<&Credential>, key: &str) -> Option<HashSet<String>> {
    let Some(Credential::OAuth(credential)) = credential else {
        return None;
    };
    let Value::Array(ids) = credential.extra.get(key)? else {
        return None;
    };
    ids.iter()
        .map(|id| id.as_str().map(str::to_owned))
        .collect::<Option<HashSet<_>>>()
}

fn copilot_oauth(context: Arc<dyn AuthContext>, known: KnownModel) -> Arc<dyn OAuthAuth> {
    Arc::new(LazyOAuth::new("GitHub Copilot", true, None, move || {
        let context = context.clone();
        let known = known.clone();
        Box::pin(async move {
            GitHubCopilotOAuth::system(&*context, known)
                .map(|oauth| Arc::new(oauth) as Arc<dyn OAuthAuth>)
        })
    }))
}

pub(super) fn catalog_oauth(context: Arc<dyn AuthContext>) -> Arc<dyn OAuthAuth> {
    copilot_oauth(context, Arc::new(is_copilot_catalog_key))
}

pub fn github_copilot_provider(auth_context: Arc<dyn AuthContext>) -> Arc<dyn Provider> {
    let mut options = CreateProviderOptions::new(
        PROVIDER_ID,
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "GitHub Copilot token",
                API_KEY_ENV_VARS,
            ))),
            oauth: Some(copilot_oauth(
                auth_context,
                Arc::new(|id| {
                    provider_catalog(PROVIDER_ID)
                        .is_some_and(|catalog| catalog.models.iter().any(|model| model.id == id))
                }),
            )),
        },
    );
    options.name = Some("GitHub Copilot".into());
    options.base_url = Some("https://api.individual.githubcopilot.com".into());
    options.models = provider_catalog(PROVIDER_ID)
        .map(|catalog| catalog.chat_and_classifier())
        .unwrap_or_default();
    options.filter_models = Some(Arc::new(|models, credential| {
        match account_model_ids(credential, "availableModelIds") {
            Some(available) => models
                .into_iter()
                .filter(|model| available.contains(&model.id))
                .collect(),
            None => models,
        }
    }));
    options.filter_all_models = Some(Arc::new(|models: Vec<AnyModel>, credential| {
        let chat = account_model_ids(credential, "availableModelIds");
        let classifiers = account_model_ids(credential, "availableClassifierModelIds");
        models
            .into_iter()
            .filter(|model| {
                let available = if model.model_type() == ModelType::Classifier {
                    &classifiers
                } else {
                    &chat
                };
                available
                    .as_ref()
                    .is_none_or(|available| available.contains(model.id()))
            })
            .collect()
    }));
    options.api = Some(ProviderApis::ByApi(IndexMap::from([
        ("anthropic-messages".to_owned(), anthropic_messages_api()),
        ("openai-completions".to_owned(), openai_completions_api()),
        ("openai-responses".to_owned(), openai_responses_api()),
    ])));
    options.classifiers = Some(IndexMap::from([
        (
            "openai-decisions".to_owned(),
            copilot_v1(openai_decisions_api()),
        ),
        (
            "typesafe-system-one".to_owned(),
            copilot_v1(typesafe_system_one_api()),
        ),
    ]));
    builtin(options)
}
