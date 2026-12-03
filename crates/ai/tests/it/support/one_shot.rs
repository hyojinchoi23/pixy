use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{future::BoxFuture, stream};
use pixy_ai::{
    types::{
        AnyModel, ClassifierContext, ClassifierModel, ClassifierOptions, ImageModel, ImagesContext,
        ImagesOptions, StreamError, StreamHooks,
    },
    utils::http::{Fetch, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::{Value, json};

use crate::provider_support::{Reply, Script};

fn with_defaults(mut base: Value, props: Value) -> Value {
    for (key, value) in props.as_object().expect("props") {
        base[key] = value.clone();
    }
    base
}

pub fn classifier_model(props: Value) -> Arc<ClassifierModel> {
    Arc::new(
        serde_json::from_value(with_defaults(
            json!({
                "id": "classifier", "name": "Classifier", "api": "pi-decision", "provider": "radius",
                "baseUrl": "https://radius.example/v1", "input": ["text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
                "contextWindow": 32768,
            }),
            props,
        ))
        .expect("classifier model"),
    )
}

pub fn image_model(props: Value) -> Arc<ImageModel> {
    Arc::new(
        serde_json::from_value(with_defaults(
            json!({
                "id": "image", "name": "Image", "api": "pi-image", "provider": "radius",
                "baseUrl": "https://radius.example/v1", "input": ["text"], "output": ["image", "text"],
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            }),
            props,
        ))
        .expect("image model"),
    )
}

pub fn classifier_context(value: Value) -> ClassifierContext {
    serde_json::from_value(value).expect("classifier context")
}

pub fn images_context(value: Value) -> ImagesContext {
    serde_json::from_value(value).expect("images context")
}

pub fn classifier_options(api_key: Option<&str>, fetch: Arc<dyn Fetch>) -> ClassifierOptions {
    let mut options = ClassifierOptions::default();
    options.stream.api_key = api_key.map(str::to_owned);
    options.stream.fetch = Some(fetch);
    options
}

pub fn images_options(api_key: Option<&str>, fetch: Arc<dyn Fetch>) -> ImagesOptions {
    let mut options = ImagesOptions::default();
    options.stream.api_key = api_key.map(str::to_owned);
    options.stream.fetch = Some(fetch);
    options
}

pub fn json_script(body: Value) -> Arc<Script> {
    let text = body.to_string();
    Script::constant(move || {
        Reply::with_status(200, text.clone()).header("content-type", "application/json")
    })
}

pub fn status_script(
    status: u16,
    body: impl Into<String>,
    headers: &[(&str, &str)],
) -> Arc<Script> {
    let body = body.into();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    Script::constant(move || {
        headers.iter().fold(
            Reply::with_status(status, body.clone()),
            |reply, (name, value)| reply.header(name, value),
        )
    })
}

pub struct BrokenBody {
    pub status: u16,
    pub headers: HttpHeaders,
}

impl Fetch for BrokenBody {
    fn fetch<'a>(
        &'a self,
        _request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        let info = HttpResponseInfo {
            status: self.status,
            headers: self.headers.clone(),
        };
        Box::pin(async move {
            Ok(HttpResponse {
                info,
                body: Some(Box::pin(stream::once(async {
                    Err::<Bytes, _>(StreamError::new("body stream failed"))
                }))),
            })
        })
    }
}

#[derive(Default)]
pub struct Observed {
    pub payloads: Mutex<Vec<Value>>,
    pub statuses: Mutex<Vec<(u16, HttpHeaders)>>,
    pub replacement: Option<Value>,
}

impl StreamHooks for Observed {
    fn on_request_payload<'a>(
        &'a self,
        payload: &'a mut Value,
        _model: &'a AnyModel,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.payloads
                .lock()
                .expect("payloads")
                .push(payload.clone());
            if let (Some(extra), Some(target)) = (&self.replacement, payload.as_object_mut()) {
                for (key, value) in extra.as_object().expect("replacement") {
                    target.insert(key.clone(), value.clone());
                }
            }
            Ok(())
        })
    }

    fn on_request_response<'a>(
        &'a self,
        response: &'a HttpResponseInfo,
        _model: &'a AnyModel,
    ) -> BoxFuture<'a, Result<(), StreamError>> {
        Box::pin(async move {
            self.statuses
                .lock()
                .expect("statuses")
                .push((response.status, response.headers.clone()));
            Ok(())
        })
    }
}

pub fn plain_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 9e15 => json!(float as i64),
            _ => Value::Number(number),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(plain_numbers).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, plain_numbers(value)))
                .collect(),
        ),
        other => other,
    }
}
