use std::sync::{Arc, LazyLock};

use chrono::DateTime;
use indexmap::IndexMap;
use pixy_ai::auth::types::{AuthError, AuthErrorKind, AuthResultValue};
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

pub(super) fn restore_catalog(
    id: &str,
    baseline: &[Arc<ConfiguredModel>],
    stored: ModelsStoreEntry,
) -> AuthResultValue<Option<Vec<Arc<ConfiguredModel>>>> {
    let personalized = id == "openrouter";
    if !personalized
        && GENERATED_AT
            .is_some_and(|local| stored.last_modified.is_none_or(|remote| remote <= local))
    {
        return Ok(None);
    }
    let dynamic = stored
        .models
        .into_iter()
        .filter(|model| model.get("provider").and_then(Value::as_str) == Some(id))
        .filter(is_chat)
        .map(|value| {
            serde_json::from_value::<ConfiguredModel>(value)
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
    if dynamic.is_empty() {
        return Ok(None);
    }
    if personalized {
        return Ok(Some(dynamic));
    }
    let mut merged: IndexMap<_, _> = baseline
        .iter()
        .cloned()
        .map(|model| (model.id.clone(), model))
        .collect();
    merged.extend(dynamic.into_iter().map(|model| (model.id.clone(), model)));
    Ok(Some(merged.into_values().collect()))
}

pub(super) fn is_chat(value: &Value) -> bool {
    value.get("type").is_none_or(|kind| kind == "chat")
}
