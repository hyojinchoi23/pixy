use std::sync::{Arc, LazyLock};

use chrono::DateTime;
use indexmap::IndexMap;
use pixy_ai::{
    auth::types::{AuthError, AuthErrorKind, AuthResultValue},
    types::AnyModel,
};
use serde_json::Value;

use super::{model_config::ConfiguredModel, models_store::ModelsStoreEntry};

const CATALOG_MANIFEST: &str =
    include_str!("../../../../packages/ai/src/providers/data/.manifest.json");

static GENERATED_AT: LazyLock<Option<f64>> = LazyLock::new(|| {
    let manifest: Value = serde_json::from_str(CATALOG_MANIFEST).ok()?;
    DateTime::parse_from_rfc3339(manifest["generatedAt"].as_str()?)
        .ok()
        .map(|date| date.timestamp_millis() as f64)
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CatalogMode {
    Overlay,
    Personalized,
    Gateway,
}

#[derive(Clone, Default)]
pub(crate) struct RestoredCatalog {
    pub models: Vec<Arc<ConfiguredModel>>,
    pub other: Vec<AnyModel>,
}

fn type_key(model: &AnyModel) -> String {
    format!("{:?}\0{}", model.model_type(), model.id())
}

pub(crate) fn restore_catalog(
    id: &str,
    mode: CatalogMode,
    baseline: &[Arc<ConfiguredModel>],
    baseline_other: &[AnyModel],
    stored: ModelsStoreEntry,
) -> AuthResultValue<Option<RestoredCatalog>> {
    if mode == CatalogMode::Overlay
        && GENERATED_AT
            .is_some_and(|local| stored.last_modified.is_none_or(|remote| remote <= local))
    {
        return Ok(None);
    }
    let own: Vec<Value> = stored
        .models
        .into_iter()
        .filter(|model| model.get("provider").and_then(Value::as_str) == Some(id))
        .collect();
    let own = if mode == CatalogMode::Personalized {
        migrate_openrouter_chat_image_api(own)
    } else {
        own
    };
    let dynamic = own
        .iter()
        .filter(|model| is_chat(model))
        .map(|value| {
            serde_json::from_value::<ConfiguredModel>(value.clone())
                .map(Arc::new)
                .map_err(|error| {
                    AuthError::with_cause(
                        AuthErrorKind::Auth,
                        format!("Invalid cached model for {id}"),
                        error,
                    )
                })
        })
        .collect::<AuthResultValue<Vec<_>>>()?;
    let dynamic_other: Vec<AnyModel> = own
        .iter()
        .filter(|model| !is_chat(model))
        .filter_map(|value| AnyModel::from_value(value.clone()))
        .collect();
    if dynamic.is_empty() && dynamic_other.is_empty() && mode != CatalogMode::Gateway {
        return Ok(None);
    }
    if mode != CatalogMode::Overlay {
        return Ok(Some(RestoredCatalog {
            models: dynamic,
            other: dynamic_other,
        }));
    }
    let mut merged: IndexMap<_, _> = baseline
        .iter()
        .cloned()
        .map(|model| (model.id.clone(), model))
        .collect();
    merged.extend(dynamic.into_iter().map(|model| (model.id.clone(), model)));
    let mut other: IndexMap<String, AnyModel> = baseline_other
        .iter()
        .cloned()
        .map(|model| (type_key(&model), model))
        .collect();
    other.extend(
        dynamic_other
            .into_iter()
            .map(|model| (type_key(&model), model)),
    );
    Ok(Some(RestoredCatalog {
        models: merged.into_values().collect(),
        other: other.into_values().collect(),
    }))
}

pub(crate) fn is_chat(value: &Value) -> bool {
    value.get("type").is_none_or(|kind| kind == "chat")
}

pub(crate) fn generated_at() -> Option<f64> {
    *GENERATED_AT
}

pub(crate) fn migrate_openrouter_chat_image_api(models: Vec<Value>) -> Vec<Value> {
    let uses = |models: &[Value], api: &str| {
        models
            .iter()
            .any(|model| model.get("api").and_then(Value::as_str) == Some(api))
    };
    if !uses(&models, "openrouter-images") || uses(&models, "openrouter-chat-images") {
        return models;
    }
    models
        .into_iter()
        .map(|mut model| {
            if model.get("api").and_then(Value::as_str) == Some("openrouter-images") {
                model["api"] = Value::String("openrouter-chat-images".to_owned());
            }
            model
        })
        .collect()
}
