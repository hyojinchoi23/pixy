use std::sync::Arc;

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::types::{ClassifierModel, ImageModel, JsonObject, Model, ModelType};

fn flatten_model_catalog<T: DeserializeOwned>(
    groups: &JsonObject,
    model_type: ModelType,
) -> Vec<Arc<T>> {
    let expected = match model_type {
        ModelType::Chat => "chat",
        ModelType::Image => "image",
        ModelType::Classifier => "classifier",
    };
    let mut by_id: IndexMap<String, Arc<T>> = IndexMap::new();
    for models in groups.values().filter_map(Value::as_object) {
        for model in models.values() {
            if model.get("type").and_then(Value::as_str) != Some(expected) {
                continue;
            }
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            if let Ok(parsed) = serde_json::from_value::<T>(model.clone()) {
                by_id.insert(id.into(), Arc::new(parsed));
            }
        }
    }
    by_id.into_values().collect()
}

pub fn flatten_chat_model_catalog(groups: &JsonObject) -> Vec<Arc<Model>> {
    flatten_model_catalog(groups, ModelType::Chat)
}

pub fn flatten_image_model_catalog(groups: &JsonObject) -> Vec<Arc<ImageModel>> {
    flatten_model_catalog(groups, ModelType::Image)
}

pub fn flatten_classifier_model_catalog(groups: &JsonObject) -> Vec<Arc<ClassifierModel>> {
    flatten_model_catalog(groups, ModelType::Classifier)
}
