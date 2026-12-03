use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures::stream;
use pixy_ai::{
    auth::types::AuthEvent,
    utils::http::{HttpRequest, HttpResponse, HttpResponseInfo},
};
use serde_json::Value;

pub fn json_response(status: u16, value: Value) -> HttpResponse {
    crate::fetch::response(status, value.to_string())
}

pub fn response_with_headers(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
    HttpResponse {
        info: HttpResponseInfo {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        },
        body: Some(Box::pin(stream::once({
            let body = Bytes::from(body.to_owned());
            async move { Ok(body) }
        }))),
    }
}

pub fn form(request: &HttpRequest) -> HashMap<String, String> {
    url::form_urlencoded::parse(request.body_bytes.as_deref().unwrap_or_default())
        .into_owned()
        .collect()
}

pub fn unix_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
}

pub type PageSlot = Arc<Mutex<Option<tokio::task::JoinHandle<(u16, String)>>>>;

pub type Recorded = Arc<Mutex<Vec<HttpRequest>>>;

pub fn recorded() -> Recorded {
    Arc::default()
}

pub fn events() -> Arc<Mutex<Vec<AuthEvent>>> {
    Arc::default()
}

pub async fn get(url: &str) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client.get(url).send().await.unwrap();
    (
        response.status().as_u16(),
        response.text().await.unwrap_or_default(),
    )
}

pub fn within(value: f64, before: f64, after: f64) -> bool {
    (before..=after).contains(&value)
}
