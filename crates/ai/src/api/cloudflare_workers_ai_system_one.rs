use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{
    classifier_shared::endpoint_url,
    system_one_shared::{
        ResolvedSystemOneCompat, SystemOneImageInput, SystemOneTransport, SystemOneWireRequest,
        classify_system_one,
    },
};
use crate::{
    types::{ClassifierContext, ClassifierModel, ClassifierOptions, ClassifierResult},
    utils::error_body::ProviderFailure,
};

const LABEL: &str = "Cloudflare Workers AI";

fn unexpected() -> ProviderFailure {
    ProviderFailure::plain(format!("{LABEL} returned an unexpected response"))
}

fn error_message(errors: Option<&Value>) -> String {
    let messages: Vec<&str> = errors
        .and_then(Value::as_array)
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error.get("message").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    if messages.is_empty() {
        format!("{LABEL} request failed")
    } else {
        format!("{LABEL} error: {}", messages.join("; "))
    }
}

struct WorkersAiTransport;

impl SystemOneTransport for WorkersAiTransport {
    fn api(&self) -> &str {
        "cloudflare-workers-ai-system-one"
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn detect_compat(&self, model: &ClassifierModel) -> ResolvedSystemOneCompat {
        ResolvedSystemOneCompat {
            image_input: if model.id.starts_with("@cf/cloudflare/clef") {
                SystemOneImageInput::Images
            } else {
                SystemOneImageInput::Assets
            },
            send_image_opt_in_header: false,
        }
    }

    fn url(&self, model: &ClassifierModel) -> Result<String, ProviderFailure> {
        endpoint_url(&model.base_url, "run")
    }

    fn payload(&self, model: &ClassifierModel, request: SystemOneWireRequest) -> Value {
        json!({ "model": model.id, "input": Value::Object(request.into_map()) })
    }

    fn output(&self, body: &Value) -> Result<Map<String, Value>, ProviderFailure> {
        let body = body.as_object().ok_or_else(unexpected)?;
        if body.get("success") == Some(&Value::Bool(false)) {
            return Err(ProviderFailure::plain(error_message(body.get("errors"))));
        }
        let result = body
            .get("result")
            .and_then(Value::as_object)
            .ok_or_else(unexpected)?;
        if result.contains_key("answers") {
            return Ok(result.clone());
        }
        if result.get("state").and_then(Value::as_str) != Some("Completed") {
            let state = match result.get("state") {
                None => "undefined".to_owned(),
                Some(Value::String(state)) => state.clone(),
                Some(other) => other.to_string(),
            };
            return Err(ProviderFailure::plain(format!(
                "{LABEL} run did not complete (state: {state})"
            )));
        }
        result
            .get("result")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(unexpected)
    }
}

pub async fn classify(
    model: Arc<ClassifierModel>,
    context: ClassifierContext,
    options: ClassifierOptions,
) -> ClassifierResult {
    classify_system_one(&WorkersAiTransport, model, context, options).await
}
