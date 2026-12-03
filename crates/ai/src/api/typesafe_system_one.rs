use std::sync::Arc;

use serde_json::{Map, Value};

use super::{
    classifier_shared::endpoint_url,
    system_one_shared::{
        ResolvedSystemOneCompat, SystemOneImageInput, SystemOneTransport, SystemOneWireRequest,
        classify_system_one,
    },
};
use crate::{
    types::{ClassifierContext, ClassifierModel, ClassifierOptions, ClassifierResult},
    utils::{error_body::ProviderFailure, openrouter_cost::is_openrouter_target},
};

const LABEL: &str = "System One API";

struct TypesafeTransport;

impl SystemOneTransport for TypesafeTransport {
    fn api(&self) -> &str {
        "typesafe-system-one"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn detect_compat(&self, model: &ClassifierModel) -> ResolvedSystemOneCompat {
        if is_openrouter_target(&model.provider, &model.base_url) {
            ResolvedSystemOneCompat {
                image_input: SystemOneImageInput::StateImageUrls,
                send_image_opt_in_header: false,
            }
        } else {
            ResolvedSystemOneCompat {
                image_input: SystemOneImageInput::Assets,
                send_image_opt_in_header: true,
            }
        }
    }

    fn url(&self, model: &ClassifierModel) -> Result<String, ProviderFailure> {
        endpoint_url(&model.base_url, "systemone")
    }

    fn payload(&self, model: &ClassifierModel, request: SystemOneWireRequest) -> Value {
        let mut payload = Map::new();
        payload.insert("model".into(), Value::String(model.id.clone()));
        payload.extend(request.into_map());
        Value::Object(payload)
    }

    fn output(&self, body: &Value) -> Result<Map<String, Value>, ProviderFailure> {
        body.as_object().cloned().ok_or_else(|| {
            ProviderFailure::plain(format!("{LABEL} returned an unexpected response"))
        })
    }
}

pub async fn classify(
    model: Arc<ClassifierModel>,
    context: ClassifierContext,
    options: ClassifierOptions,
) -> ClassifierResult {
    classify_system_one(&TypesafeTransport, model, context, options).await
}
