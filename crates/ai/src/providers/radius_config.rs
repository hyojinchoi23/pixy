use bytes::Bytes;
use futures::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{
    auth::types::OAuthCredential,
    types::{AnyModel, JsonObject},
    utils::http::{Fetch, HttpHeaders, HttpRequest},
};

pub const DEFAULT_RADIUS_GATEWAY: &str = "https://radius.pi.dev";

#[derive(Clone, Debug, PartialEq)]
pub struct RadiusGatewayConfig {
    pub base_url: String,
    pub models: Vec<JsonObject>,
    pub decision: Option<Vec<JsonObject>>,
    pub images: Option<Vec<JsonObject>>,
}

fn is_plain_object(value: &Value) -> Option<&JsonObject> {
    value.as_object()
}

fn is_text(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_string)
}

fn is_number(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_number)
}

fn is_cost(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

fn is_gateway_classifier_model(value: &Value) -> Option<&JsonObject> {
    let model = is_plain_object(value)?;
    (is_text(model.get("id"))
        && is_text(model.get("name"))
        && model.get("input").is_some_and(Value::is_array)
        && is_cost(model.get("cost"))
        && is_number(model.get("contextWindow")))
    .then_some(model)
}

fn is_gateway_model(value: &Value) -> Option<&JsonObject> {
    let model = is_gateway_classifier_model(value)?;
    (model.get("reasoning").is_some_and(Value::is_boolean) && is_number(model.get("maxTokens")))
        .then_some(model)
}

fn sanitize_modalities(values: &Value) -> Value {
    Value::Array(
        values
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter(|value| matches!(value.as_str(), Some("text" | "image")))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    )
}

fn is_gateway_image_model(value: &Value) -> Option<JsonObject> {
    let model = is_plain_object(value)?;
    let output = model.get("output")?.as_array()?;
    if !(is_text(model.get("id"))
        && is_text(model.get("name"))
        && model.get("input").is_some_and(Value::is_array)
        && output.iter().any(|value| value.as_str() == Some("image"))
        && is_cost(model.get("cost")))
    {
        return None;
    }
    let mut model = model.clone();
    let input = sanitize_modalities(model.get("input")?);
    let output = sanitize_modalities(model.get("output")?);
    model.insert("input".into(), input);
    model.insert("output".into(), output);
    Some(model)
}

pub fn sanitize_radius_gateway_config(config: &Value) -> Option<RadiusGatewayConfig> {
    let config = config.as_object()?;
    let base_url = config.get("baseUrl")?.as_str()?.to_owned();
    let models = config.get("models")?.as_array()?;
    Some(RadiusGatewayConfig {
        base_url,
        models: models
            .iter()
            .filter_map(is_gateway_model)
            .cloned()
            .collect(),
        decision: config
            .get("decision")
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter_map(is_gateway_classifier_model)
                    .cloned()
                    .collect()
            }),
        images: config
            .get("images")
            .and_then(Value::as_array)
            .map(|models| models.iter().filter_map(is_gateway_image_model).collect()),
    })
}

pub fn normalize_radius_gateway_url(value: &str) -> String {
    let has_scheme = value
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        || value
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"));
    let with_scheme = if has_scheme {
        value.to_owned()
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_owned()
}

pub fn get_radius_credential_config(
    credential: Option<&OAuthCredential>,
) -> Option<RadiusGatewayConfig> {
    sanitize_radius_gateway_config(credential?.extra.get("gatewayConfig")?)
}

fn tagged_models(
    models: &[JsonObject],
    provider_id: &str,
    base_url: &str,
    api: &str,
    model_type: Option<&str>,
) -> Vec<AnyModel> {
    models
        .iter()
        .filter_map(|model| {
            let mut model = model.clone();
            if let Some(model_type) = model_type {
                model.insert("type".into(), model_type.into());
            }
            model.insert("api".into(), api.into());
            model.insert("provider".into(), provider_id.into());
            model.insert("baseUrl".into(), base_url.into());
            AnyModel::from_value(Value::Object(model))
        })
        .collect()
}

pub fn get_radius_models_from_config(
    provider_id: &str,
    config: &RadiusGatewayConfig,
) -> Vec<AnyModel> {
    tagged_models(
        &config.models,
        provider_id,
        &config.base_url,
        "pi-messages",
        None,
    )
}

pub fn get_radius_classifier_models_from_config(
    provider_id: &str,
    config: &RadiusGatewayConfig,
) -> Vec<AnyModel> {
    tagged_models(
        config.decision.as_deref().unwrap_or_default(),
        provider_id,
        &config.base_url,
        "pi-decision",
        Some("classifier"),
    )
}

pub fn get_radius_image_models_from_config(
    provider_id: &str,
    config: &RadiusGatewayConfig,
) -> Vec<AnyModel> {
    tagged_models(
        config.images.as_deref().unwrap_or_default(),
        provider_id,
        &config.base_url,
        "pi-image",
        Some("image"),
    )
}

pub fn get_radius_all_models_from_config(
    provider_id: &str,
    config: &RadiusGatewayConfig,
) -> Vec<AnyModel> {
    let mut models = get_radius_models_from_config(provider_id, config);
    models.extend(get_radius_classifier_models_from_config(
        provider_id,
        config,
    ));
    models.extend(get_radius_image_models_from_config(provider_id, config));
    models
}

pub fn get_radius_models(provider_id: &str, credential: Option<&OAuthCredential>) -> Vec<AnyModel> {
    get_radius_credential_config(credential)
        .map(|config| get_radius_models_from_config(provider_id, &config))
        .unwrap_or_default()
}

fn truncate_http_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() > 512 {
        format!("{}…", trimmed.chars().take(512).collect::<String>())
    } else {
        trimmed.to_owned()
    }
}

pub async fn load_radius_gateway_config(
    gateway: &str,
    api_key: Option<&str>,
    signal: &CancellationToken,
    fetch: &dyn Fetch,
) -> Result<RadiusGatewayConfig, String> {
    let mut headers = HttpHeaders::from([("accept".into(), "application/json".into())]);
    if let Some(api_key) = api_key.filter(|key| !key.is_empty()) {
        headers.insert("authorization".into(), format!("Bearer {api_key}"));
    }
    let url = reqwest::Url::parse(gateway)
        .and_then(|url| url.join("/v1/config"))
        .map_err(|error| error.to_string())?;
    let request = HttpRequest {
        method: "GET".into(),
        url: url.to_string(),
        headers,
        body: Value::Null,
        body_bytes: Some(Bytes::new()),
    };
    let work = async {
        let response = fetch.fetch(&request).await.map_err(|error| error.message)?;
        let status = response.info.status;
        let mut body = Vec::new();
        if let Some(mut stream) = response.body {
            while let Some(chunk) = stream.next().await {
                body.extend_from_slice(&chunk.map_err(|error| error.message)?);
            }
        }
        Ok::<_, String>((status, body))
    };
    let (status, body) = tokio::select! {
        biased;
        () = signal.cancelled() => return Err("This operation was aborted".into()),
        outcome = work => outcome?,
    };
    if !(200..300).contains(&status) {
        return Err(format!(
            "Could not load Radius config from {gateway}: {status}: {}",
            truncate_http_body(&String::from_utf8_lossy(&body))
        ));
    }
    serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| sanitize_radius_gateway_config(&value))
        .ok_or_else(|| format!("Invalid Radius config from {gateway}"))
}
