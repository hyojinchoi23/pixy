use std::sync::Arc;

use crate::{
    auth::{context::EmptyAuthContext, types::AuthContext},
    models::{CreateModelsOptions, Models, Provider, create_models},
    models_generated::{ProviderCatalog, builtin_provider_ids, model_data_generated_at},
    types::{AnyModel, ClassifierModel, ImageModel, Model},
};

use super::registration::{BUILTIN_PROVIDERS, BuiltinProviderRegistration, builtin_provider};

fn provider_catalog(provider: &str) -> Option<&'static ProviderCatalog> {
    builtin_provider(provider)?.catalog()
}

pub fn get_builtin_model(provider: &str, model_id: &str) -> Option<Arc<Model>> {
    provider_catalog(provider)?
        .models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_image_model(provider: &str, model_id: &str) -> Option<Arc<ImageModel>> {
    provider_catalog(provider)?
        .image_models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_classifier_model(
    provider: &str,
    model_id: &str,
) -> Option<Arc<ClassifierModel>> {
    provider_catalog(provider)?
        .classifier_models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_builtin_providers() -> Vec<&'static str> {
    builtin_provider_ids()
        .into_iter()
        .filter_map(builtin_provider)
        .map(BuiltinProviderRegistration::id)
        .collect()
}

pub fn get_builtin_model_data_generated_at() -> Option<i64> {
    model_data_generated_at()
}

pub fn get_builtin_models(provider: &str) -> Vec<Arc<Model>> {
    provider_catalog(provider)
        .map(|catalog| catalog.models.clone())
        .unwrap_or_default()
}

pub fn get_builtin_image_models(provider: &str) -> Vec<Arc<ImageModel>> {
    provider_catalog(provider)
        .map(|catalog| catalog.image_models.clone())
        .unwrap_or_default()
}

pub fn get_builtin_classifier_models(provider: &str) -> Vec<Arc<ClassifierModel>> {
    provider_catalog(provider)
        .map(|catalog| catalog.classifier_models.clone())
        .unwrap_or_default()
}

pub fn get_all_builtin_models(provider: &str) -> Vec<AnyModel> {
    provider_catalog(provider)
        .map(|catalog| catalog.all())
        .unwrap_or_default()
}

pub fn builtin_providers(auth_context: Arc<dyn AuthContext>) -> Vec<Arc<dyn Provider>> {
    BUILTIN_PROVIDERS
        .iter()
        .map(|registration| registration.create(auth_context.clone()))
        .collect()
}

pub fn builtin_models(mut options: CreateModelsOptions) -> Models {
    let auth_context = options
        .auth_context
        .get_or_insert_with(|| Arc::new(EmptyAuthContext))
        .clone();
    let mut models = create_models(options);
    for provider in builtin_providers(auth_context) {
        models.set_provider(provider);
    }
    models
}
