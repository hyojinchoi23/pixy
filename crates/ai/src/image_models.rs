use std::sync::Arc;

use crate::{
    models_generated::{builtin_provider_ids, provider_catalog},
    types::ImageModel,
};

pub fn get_image_model(provider: &str, model_id: &str) -> Option<Arc<ImageModel>> {
    provider_catalog(provider)?
        .image_models
        .iter()
        .find(|model| model.id == model_id)
        .cloned()
}

pub fn get_image_providers() -> Vec<&'static str> {
    builtin_provider_ids()
        .into_iter()
        .filter(|provider| {
            provider_catalog(provider).is_some_and(|catalog| !catalog.image_models.is_empty())
        })
        .collect()
}

pub fn get_image_models(provider: &str) -> Vec<Arc<ImageModel>> {
    provider_catalog(provider)
        .map(|catalog| catalog.image_models.clone())
        .unwrap_or_default()
}
