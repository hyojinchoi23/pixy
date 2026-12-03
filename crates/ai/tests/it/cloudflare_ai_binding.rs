use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture, stream};
use pixy_ai::{
    api::{
        cloudflare_ai_binding::{
            AiBinding, CLOUDFLARE_GATEWAY_BINDING_AUTH_SENTINEL, create_ai_binding_fetch,
        },
        openai_completions::{OpenAICompletionsOptions, stream as stream_openai_completions},
    },
    types::StreamError,
    utils::{
        http::{HttpBody, HttpHeaders, HttpRequest, HttpResponse, HttpResponseInfo},
        transcript::normalize_context,
    },
};
use serde_json::json;

use crate::{
    provider_support::wire,
    support::models::{api_model, chat_context},
};

const BINDING_PREFIX: &str = "https://workers-binding.ai/ai-gateway/gateways/my-gateway";

struct FakeBinding {
    requests: Mutex<Vec<HttpRequest>>,
    status: u16,
    headers: HttpHeaders,
    body: &'static str,
    fetch: bool,
}

impl FakeBinding {
    fn new(status: u16, headers: &[(&str, &str)], body: &'static str) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
            status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body,
            fetch: true,
        })
    }

    fn without_fetch() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
            status: 200,
            headers: HttpHeaders::new(),
            body: "",
            fetch: false,
        })
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl AiBinding for FakeBinding {
    fn exposes_fetch(&self) -> bool {
        self.fetch
    }

    fn fetch<'a>(
        &'a self,
        request: &'a HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, StreamError>> {
        self.requests
            .lock()
            .expect("requests")
            .push(request.clone());
        let body = Box::pin(stream::iter([Ok(Bytes::from(self.body))])) as HttpBody;
        Box::pin(async move {
            Ok(HttpResponse {
                info: HttpResponseInfo {
                    status: self.status,
                    headers: self.headers.clone(),
                },
                body: Some(body),
            })
        })
    }
}

#[tokio::test]
async fn passes_requests_to_the_binding_untouched() {
    let binding = FakeBinding::new(
        200,
        &[
            ("content-type", "text/event-stream"),
            ("cf-aig-log-id", "log-1"),
        ],
        "data: {}\n\n",
    );
    let fetch = create_ai_binding_fetch(binding.clone()).expect("fetch");
    let body = json!({"model": "claude", "messages": [{"role": "user", "content": "hi"}]});
    let request = HttpRequest {
        method: "POST".into(),
        url: format!("{BINDING_PREFIX}/anthropic/v1/messages?beta=true"),
        headers: HttpHeaders::from([
            ("content-type".into(), "application/json".into()),
            (
                "cf-aig-authorization".into(),
                format!("Bearer {CLOUDFLARE_GATEWAY_BINDING_AUTH_SENTINEL}"),
            ),
            ("anthropic-version".into(), "2023-06-01".into()),
        ]),
        body: body.clone(),
        body_bytes: Some(Bytes::from(body.to_string())),
    };

    let response = fetch.fetch(&request).await.expect("response");

    let seen = binding.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].url,
        format!("{BINDING_PREFIX}/anthropic/v1/messages?beta=true")
    );
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].headers, request.headers);
    assert_eq!(seen[0].body_bytes, request.body_bytes);
    assert_eq!(response.info.status, 200);
    assert_eq!(response.info.headers["cf-aig-log-id"], "log-1");
    let mut text = Vec::new();
    let mut stream = response.body.expect("body");
    while let Some(chunk) = stream.next().await {
        text.extend_from_slice(&chunk.expect("chunk"));
    }
    assert_eq!(String::from_utf8(text).expect("utf8"), "data: {}\n\n");
}

#[test]
fn rejects_a_binding_with_no_fetch_at_construction_not_on_first_request() {
    let error = create_ai_binding_fetch(FakeBinding::without_fetch())
        .err()
        .expect("error");

    assert!(error.message.contains("does not expose fetch()"));
}

#[tokio::test]
async fn keeps_sdk_placeholder_auth_off_the_wire_when_paired_with_null_auth_headers() {
    let binding = FakeBinding::new(
        400,
        &[("content-type", "application/json")],
        r#"{"error":{"type":"bad_request","message":"stubbed"}}"#,
    );
    let mut model = (*api_model("openai-completions", "openai", "test-model")).clone();
    model.base_url = format!("{BINDING_PREFIX}/openai");
    let mut options = OpenAICompletionsOptions::default();
    options.stream.headers.insert(
        "cf-aig-authorization".into(),
        Some(format!("Bearer {CLOUDFLARE_GATEWAY_BINDING_AUTH_SENTINEL}")),
    );
    options.stream.headers.insert("Authorization".into(), None);
    options.stream.headers.insert("x-api-key".into(), None);
    options.stream.fetch = Some(create_ai_binding_fetch(binding.clone()).expect("fetch"));
    options.stream.max_retries = 0;

    let result =
        stream_openai_completions(Arc::new(model), normalize_context(chat_context()), options)
            .result()
            .await
            .expect("result");

    assert_eq!(wire(&result)["stopReason"], "error");
    let requests = binding.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url,
        format!("{BINDING_PREFIX}/openai/chat/completions")
    );
    let names: Vec<_> = requests[0]
        .headers
        .keys()
        .map(|name| name.to_lowercase())
        .collect();
    assert!(!names.contains(&"authorization".to_owned()));
    assert!(!names.contains(&"x-api-key".to_owned()));
    assert_eq!(
        requests[0].headers["cf-aig-authorization"],
        format!("Bearer {CLOUDFLARE_GATEWAY_BINDING_AUTH_SENTINEL}")
    );
}
