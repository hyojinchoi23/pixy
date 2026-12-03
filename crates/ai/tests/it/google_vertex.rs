use std::sync::Arc;

use pixy_ai::{
    api::google_vertex::{self, GoogleVertexOptions},
    types::{Model, StreamOptions},
    utils::http::{Fetch, HttpRequest},
};
use serde_json::{Value, json};

use crate::provider_support::{Adapter, Script, chunk_response, collect, user_context, wire};

const REAL_KEY: &str = "AIzaSyExampleRealisticLookingApiKey123456";

fn ok_chunk() -> Value {
    json!({
        "responseId": "vertex-response-id",
        "candidates": [{ "content": { "parts": [{ "text": "ok" }] }, "finishReason": "STOP" }],
        "usageMetadata": { "promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2 },
    })
}

fn vertex_model(base_url: &str) -> Model {
    Adapter::Vertex.model("gemini-3-flash-preview", json!({"baseUrl": base_url}))
}

fn default_model() -> Model {
    vertex_model("https://{location}-aiplatform.googleapis.com")
}

async fn request_for(model: Model, options: GoogleVertexOptions) -> (HttpRequest, Value) {
    let fetch = chunk_response([ok_chunk()]);
    let mut options = options;
    options.stream.fetch = Some(fetch.clone() as Arc<dyn Fetch>);
    let stream = google_vertex::stream(Arc::new(model), user_context("hello"), options);
    let message = wire(&collect(stream).await.1);
    let requests = fetch.requests();
    assert_eq!(requests.len(), 1, "{message}");
    (requests[0].clone(), message)
}

fn adc(project_location: bool) -> GoogleVertexOptions {
    GoogleVertexOptions {
        project: project_location.then(|| "test-project".into()),
        location: project_location.then(|| "us-central1".into()),
        access_token: Some("adc-token".into()),
        ..Default::default()
    }
}

const ADC_URL: &str = "https://us-central1-aiplatform.googleapis.com/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse";
const KEY_URL: &str = "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse";

fn assert_adc(request: &HttpRequest) {
    assert_eq!(request.url, ADC_URL);
    assert_eq!(request.headers["authorization"], "Bearer adc-token");
    assert!(!request.headers.contains_key("x-goog-api-key"));
}

#[tokio::test]
async fn falls_back_to_adc_when_the_api_key_is_a_placeholder_marker() {
    let mut options = adc(true);
    options.stream.api_key = Some("<authenticated>".into());
    let (request, message) = request_for(default_model(), options).await;
    assert_adc(&request);
    assert_eq!(message["stopReason"], "stop");
    assert_eq!(message["responseId"], "vertex-response-id");
}

#[tokio::test]
async fn falls_back_to_adc_when_the_api_key_is_the_credentials_marker() {
    let mut options = adc(true);
    options.stream.api_key = Some("gcp-vertex-credentials".into());
    assert_adc(&request_for(default_model(), options).await.0);
}

#[tokio::test]
async fn falls_back_to_adc_when_the_env_api_key_is_a_placeholder_marker() {
    let mut options = adc(true);
    options
        .stream
        .env
        .insert("GOOGLE_CLOUD_API_KEY".into(), "<authenticated>".into());
    assert_adc(&request_for(default_model(), options).await.0);
}

#[tokio::test]
async fn resolves_project_and_location_from_the_session_env() {
    let mut options = adc(false);
    options
        .stream
        .env
        .insert("GCLOUD_PROJECT".into(), "test-project".into());
    options
        .stream
        .env
        .insert("GOOGLE_CLOUD_LOCATION".into(), "us-central1".into());
    assert_adc(&request_for(default_model(), options).await.0);
}

#[tokio::test]
async fn still_uses_the_api_key_client_for_real_api_keys() {
    let mut options = GoogleVertexOptions::default();
    options.stream.api_key = Some(REAL_KEY.into());
    let (request, _) = request_for(default_model(), options).await;
    assert_eq!(request.url, KEY_URL);
    assert_eq!(request.headers["x-goog-api-key"], REAL_KEY);
    assert!(!request.headers.contains_key("authorization"));
}

#[tokio::test]
async fn does_not_forward_generated_vertex_base_url_placeholders() {
    let (request, _) = request_for(default_model(), adc(true)).await;
    assert!(!request.url.contains('{'));
    assert_eq!(request.url, ADC_URL);
    assert!(request.headers["user-agent"].starts_with("pi/"));
}

#[tokio::test]
async fn lets_explicit_headers_override_the_default_user_agent() {
    let mut options = adc(true);
    options.stream.headers =
        serde_json::from_value(json!({"User-Agent":"custom-agent"})).expect("headers");
    let (request, _) = request_for(default_model(), options).await;
    assert_eq!(request.headers["user-agent"], "custom-agent");
}

#[tokio::test]
async fn forwards_a_custom_base_url_to_the_adc_client() {
    let (request, _) = request_for(vertex_model("https://proxy.example.com"), adc(true)).await;
    assert_eq!(
        request.url,
        "https://proxy.example.com/v1/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
    );
}

#[tokio::test]
async fn forwards_a_custom_base_url_to_the_api_key_client() {
    let mut options = GoogleVertexOptions::default();
    options.stream.api_key = Some(REAL_KEY.into());
    let (request, _) = request_for(vertex_model("https://proxy.example.com"), options).await;
    assert_eq!(
        request.url,
        "https://proxy.example.com/v1/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
    );
    assert_eq!(request.headers["x-goog-api-key"], REAL_KEY);
}

#[tokio::test]
async fn does_not_append_the_api_version_when_the_custom_base_url_includes_one() {
    let base = "https://proxy.example.com/v1/projects/test-project/locations/global";
    let (request, _) = request_for(vertex_model(base), adc(true)).await;
    assert_eq!(
        request.url,
        format!(
            "{base}/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
        )
    );
}

#[tokio::test]
async fn uses_regional_hosts_for_global_and_multi_region_locations() {
    for (location, host) in [
        ("global", "aiplatform.googleapis.com"),
        ("us", "aiplatform.us.rep.googleapis.com"),
        ("eu", "aiplatform.eu.rep.googleapis.com"),
        (
            "asia-northeast3",
            "asia-northeast3-aiplatform.googleapis.com",
        ),
    ] {
        let mut options = adc(true);
        options.location = Some(location.into());
        let (request, _) = request_for(default_model(), options).await;
        assert_eq!(
            request.url,
            format!(
                "https://{host}/v1/projects/test-project/locations/{location}/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
            )
        );
    }
}

#[tokio::test]
async fn reports_missing_project_location_and_credentials() {
    for (options, expected) in [
        (
            GoogleVertexOptions {
                location: Some("us-central1".into()),
                ..Default::default()
            },
            "Vertex AI requires a project ID. Set GOOGLE_CLOUD_PROJECT/GCLOUD_PROJECT or pass project in options.",
        ),
        (
            GoogleVertexOptions {
                project: Some("test-project".into()),
                ..Default::default()
            },
            "Vertex AI requires a location. Set GOOGLE_CLOUD_LOCATION or pass location in options.",
        ),
        (
            GoogleVertexOptions {
                project: Some("test-project".into()),
                location: Some("us-central1".into()),
                ..Default::default()
            },
            "Vertex AI requires an API key or an access token: Application Default Credentials are not supported.",
        ),
    ] {
        let fetch = Script::constant(|| panic!("no request expected"));
        let mut options = options;
        options.stream = StreamOptions {
            fetch: Some(fetch as Arc<dyn Fetch>),
            ..Default::default()
        };
        let stream = google_vertex::stream(Arc::new(default_model()), user_context("hi"), options);
        let message = wire(&collect(stream).await.1);
        assert_eq!(message["stopReason"], "error");
        assert_eq!(message["errorMessage"], expected);
    }
}
