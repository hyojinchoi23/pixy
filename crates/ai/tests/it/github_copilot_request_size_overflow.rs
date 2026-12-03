use pixy_ai::utils::overflow::is_context_overflow;
use serde_json::json;

use crate::{
    completions_support::run_responses,
    provider_support::{Reply, Script, context, message, model},
};

#[tokio::test]
async fn classifies_http_status_through_the_real_sdk() {
    for (status, nested, overflow) in [(413, true, true), (413, false, true), (400, true, false)] {
        let error = json!({"message": "failed to parse request", "code": ""});
        let body = if nested {
            json!({"error": error})
        } else {
            error
        };
        let script = Script::constant(move || {
            Reply::with_status(status, body.to_string()).header("content-type", "application/json")
        });
        let model = model(json!({
            "id": "copilot-test-model",
            "name": "Copilot test model",
            "api": "openai-responses",
            "provider": "github-copilot",
            "baseUrl": "https://copilot.invalid",
            "reasoning": true,
            "input": ["text", "image"],
            "contextWindow": 1_000_000,
            "maxTokens": 128_000,
        }));
        let outcome = run_responses(
            &model,
            context(
                vec![message(
                    json!({"role": "user", "content": "Continue", "timestamp": 0}),
                )],
                vec![],
            ),
            json!({"apiKey": "test-key", "maxRetries": 0}),
            script.clone(),
        )
        .await;
        assert_eq!(script.requests().len(), 1);
        assert_eq!(outcome.message["provider"], "github-copilot");
        assert_eq!(outcome.message["stopReason"], "error");
        assert_eq!(outcome.message["usage"]["totalTokens"], 0);
        let text = outcome.message["errorMessage"]
            .as_str()
            .expect("error message");
        assert!(text.contains(&format!("({status})")), "{text}");
        assert!(text.contains("failed to parse request"), "{text}");
        let message: pixy_ai::types::AssistantMessage =
            serde_json::from_value(outcome.message.clone()).expect("assistant message");
        assert_eq!(
            is_context_overflow(&message, Some(1_000_000)),
            overflow,
            "{status} {nested}"
        );
    }
}
