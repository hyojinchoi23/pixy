use std::sync::Arc;

use base64::Engine;
use pixy_ai::{
    api::{
        azure_openai_responses, google_generative_ai, google_vertex,
        mistral_conversations::{self, MistralOptions},
        openai_codex_responses::{self, OpenAICodexResponsesOptions},
        openai_completions, openai_responses,
    },
    types::{AssistantMessageEventStream, SimpleStreamOptions, StreamError},
    utils::http::Fetch,
};
use serde_json::{Value, json};

use crate::{
    provider_support::{Reply, Script, model, user_context, wire},
    support::local::serve_error,
};

const REJECTED: &str = r#"{"error":{"message":"upstream rejected request"}}"#;

fn rejecting_script() -> Arc<Script> {
    Script::constant(|| {
        Reply::with_status(401, REJECTED).header("content-type", "application/json")
    })
}

fn create_model(api: &str, base_url: &str) -> Arc<pixy_ai::types::Model> {
    Arc::new(model(json!({
        "id": "test-model", "name": "Test Model", "api": api, "provider": "test-provider",
        "baseUrl": base_url, "contextWindow": 10_000, "maxTokens": 1_000,
    })))
}

fn options(fetch: Option<Arc<dyn Fetch>>) -> SimpleStreamOptions {
    let mut options = SimpleStreamOptions::default();
    options.stream.api_key = Some("test-key".into());
    options.stream.max_retries = 0;
    options.stream.fetch = fetch;
    options
}

async fn result(stream: Result<AssistantMessageEventStream, StreamError>) -> Value {
    wire(&stream.expect("stream").result().await.expect("result"))
}

#[tokio::test]
async fn passes_fetch_through_stream_simple_to_the_open_ai_adapters() {
    let script = rejecting_script();
    let fetch = script.clone() as Arc<dyn Fetch>;
    let base = "https://upstream.test/v1";
    result(openai_completions::stream_simple(
        create_model("openai-completions", base),
        user_context("hello"),
        options(Some(fetch.clone())),
    ))
    .await;
    result(openai_responses::stream_simple(
        create_model("openai-responses", base),
        user_context("hello"),
        options(Some(fetch.clone())),
    ))
    .await;
    result(azure_openai_responses::stream_simple(
        create_model("azure-openai-responses", base),
        user_context("hello"),
        options(Some(fetch)),
    ))
    .await;
    assert_eq!(script.requests().len(), 3);
}

#[tokio::test]
async fn passes_fetch_through_stream_simple_to_the_google_adapters() {
    let script = rejecting_script();
    let fetch = script.clone() as Arc<dyn Fetch>;
    let base = "https://upstream.test/v1";
    let google = result(google_generative_ai::stream_simple(
        create_model("google-generative-ai", base),
        user_context("hello"),
        options(Some(fetch.clone())),
    ))
    .await;
    let vertex = result(google_vertex::stream_simple(
        create_model("google-vertex", base),
        user_context("hello"),
        options(Some(fetch)),
    ))
    .await;
    assert!(
        google["errorMessage"]
            .as_str()
            .expect("google error")
            .contains("upstream rejected request")
    );
    assert!(
        vertex["errorMessage"]
            .as_str()
            .expect("vertex error")
            .contains("upstream rejected request")
    );
    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(
            request.url.contains("https://upstream.test/v1"),
            "{}",
            request.url
        );
    }
}

#[tokio::test]
async fn keeps_the_default_http_client_for_google_adapters_when_no_fetch_is_given() {
    let server = serve_error(
        "401 Unauthorized",
        "content-type: application/json\r\n",
        REJECTED,
    )
    .await;
    let google = result(google_generative_ai::stream_simple(
        create_model("google-generative-ai", &server.base_url),
        user_context("hello"),
        options(None),
    ))
    .await;
    let vertex = result(google_vertex::stream_simple(
        create_model("google-vertex", &server.base_url),
        user_context("hello"),
        options(None),
    ))
    .await;
    assert_eq!(server.requests(), 2);
    assert!(
        google["errorMessage"]
            .as_str()
            .expect("google error")
            .contains("upstream rejected request")
    );
    assert!(
        vertex["errorMessage"]
            .as_str()
            .expect("vertex error")
            .contains("upstream rejected request")
    );
}

#[tokio::test]
async fn uses_the_injected_fetch_for_mistral_and_codex_sse_http_requests() {
    let script = rejecting_script();
    let fetch = script.clone() as Arc<dyn Fetch>;
    let base = "https://upstream.test/v1";

    let mut mistral = MistralOptions::default();
    mistral.stream.api_key = Some("test-key".into());
    mistral.stream.fetch = Some(fetch.clone());
    mistral_conversations::stream(
        create_model("mistral-conversations", base),
        user_context("hello"),
        mistral,
    )
    .result()
    .await
    .expect("mistral result");

    let account = base64::engine::general_purpose::STANDARD.encode(
        json!({"https://api.openai.com/auth": {"chatgpt_account_id": "account"}}).to_string(),
    );
    let mut codex = OpenAICodexResponsesOptions::default();
    codex.stream.api_key = Some(format!("header.{account}.signature"));
    codex.stream.fetch = Some(fetch);
    codex.stream.transport = Some("sse".into());
    codex.stream.max_retries = 0;
    openai_codex_responses::stream(
        create_model("openai-codex-responses", base),
        user_context("hello"),
        codex,
    )
    .result()
    .await
    .expect("codex result");

    assert_eq!(script.requests().len(), 2);
}
