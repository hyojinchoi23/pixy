use std::sync::Arc;

use indexmap::IndexMap;

use crate::{
    auth::{helpers::env_api_key_auth, types::ProviderAuth},
    models::{CreateProviderOptions, Provider},
    models_generated::provider_catalog,
    providers::{api_streams::typesafe_system_one_api, builtin},
    types::AnyModel,
};

pub(super) const API_KEY_ENV_VARS: &[&str] = &["TYPESAFE_API_KEY"];

pub fn typesafe_provider() -> Arc<dyn Provider> {
    let catalog = provider_catalog("typesafe");
    let mut options = CreateProviderOptions::new(
        "typesafe",
        ProviderAuth {
            api_key: Some(Arc::new(env_api_key_auth(
                "TypeSafe API key",
                API_KEY_ENV_VARS,
            ))),
            oauth: None,
        },
    );
    options.name = Some("TypeSafe".into());
    options.models = catalog
        .map(|catalog| {
            catalog
                .classifier_models
                .iter()
                .cloned()
                .map(AnyModel::Classifier)
                .collect()
        })
        .unwrap_or_default();
    options.classifiers = Some(IndexMap::from([(
        "typesafe-system-one".to_owned(),
        typesafe_system_one_api(),
    )]));
    builtin(options)
}
