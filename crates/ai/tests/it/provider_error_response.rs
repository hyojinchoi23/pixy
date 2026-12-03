use std::sync::Arc;

use pixy_ai::{
    api::{
        anthropic_messages::{self, AnthropicOptions},
        azure_openai_responses::{self, AzureOpenAIResponsesOptions},
        google_generative_ai::{self, GoogleOptions},
        openai_completions::{self, OpenAICompletionsOptions},
        openai_responses::{self, OpenAIResponsesOptions},
    },
    types::{AssistantMessageEventStream, StreamHooks, StreamOptions},
};
use serde_json::{Value, json};

use crate::{
    provider_support::{Capture, model, user_context, wire},
    support::local::serve_error,
};

fn test_model(api: &str, base_url: &str) -> Arc<pixy_ai::types::Model> {
    Arc::new(model(json!({
        "id": "test-model", "name": "Test Model", "api": api, "provider": "test",
        "baseUrl": base_url, "contextWindow": 1000, "maxTokens": 100,
    })))
}

fn configure(options: &mut StreamOptions, capture: &Arc<Capture>) {
    options.api_key = Some("test-key".into());
    options.max_retries = 1;
    options.hooks = Some(capture.clone() as Arc<dyn StreamHooks>);
}

fn start(api: &str, base_url: &str, capture: &Arc<Capture>) -> AssistantMessageEventStream {
    let model = test_model(api, base_url);
    let context = user_context("hi");
    match api {
        "openai-completions" => {
            let mut options = OpenAICompletionsOptions::default();
            configure(&mut options.stream, capture);
            openai_completions::stream(model, context, options)
        }
        "openai-responses" => {
            let mut options = OpenAIResponsesOptions::default();
            configure(&mut options.stream, capture);
            openai_responses::stream(model, context, options)
        }
        "azure-openai-responses" => {
            let mut options = AzureOpenAIResponsesOptions::default();
            configure(&mut options.stream, capture);
            azure_openai_responses::stream(model, context, options)
        }
        "anthropic-messages" => {
            let mut options = AnthropicOptions::default();
            configure(&mut options.stream, capture);
            anthropic_messages::stream(model, context, options)
        }
        _ => {
            let mut options = GoogleOptions::default();
            configure(&mut options.stream, capture);
            google_generative_ai::stream(model, context, options)
        }
    }
}

async fn reports_each_failed_attempt(api: &str, headers: bool) {
    let server = serve_error(
        "429 Too Many Requests",
        "content-type: application/json\r\nretry-after: 0\r\nx-request-id: req-1\r\n",
        r#"{"error":{"message":"rate limited","type":"rate_limit_error","code":429}}"#,
    )
    .await;
    let capture = Arc::new(Capture::default());
    let result = start(api, &server.base_url, &capture)
        .result()
        .await
        .expect("result");
    let result: Value = wire(&result);
    assert_eq!(result["stopReason"], "error", "{api}");
    assert_eq!(server.requests(), 2, "{api}");
    let responses = capture.responses.lock().expect("responses");
    assert_eq!(
        responses
            .iter()
            .map(|response| response.status)
            .collect::<Vec<_>>(),
        [429, 429],
        "{api}"
    );
    if headers {
        assert_eq!(responses[0].headers["retry-after"], "0", "{api}");
        assert_eq!(responses[0].headers["x-request-id"], "req-1", "{api}");
    } else {
        assert!(responses[0].headers.is_empty(), "{api}");
    }
}

#[tokio::test]
async fn openai_completions_reports_each_failed_attempt_to_on_response() {
    reports_each_failed_attempt("openai-completions", true).await;
}

#[tokio::test]
async fn openai_responses_reports_each_failed_attempt_to_on_response() {
    reports_each_failed_attempt("openai-responses", true).await;
}

#[tokio::test]
async fn google_generative_ai_reports_each_failed_attempt_to_on_response() {
    reports_each_failed_attempt("google-generative-ai", false).await;
}
