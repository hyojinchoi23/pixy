use serde_json::json;

use crate::completions_support::{completions_model, hello, ok_script, run_stream};

#[tokio::test]
async fn applies_the_identity_below_model_and_request_headers() {
    let model = completions_model(json!({
        "provider": "openrouter",
        "baseUrl": "https://openrouter.ai/api/v1",
        "headers": {"X-OpenRouter-Title": "model-title"},
    }));
    let outcome = run_stream(
        &model,
        hello(),
        json!({
            "identity": {
                "attribution": {"name": "pi", "url": "https://pi.dev", "categories": ["cli-agent"]},
                "userAgent": "short",
            },
            "headers": {"HTTP-Referer": null},
        }),
        ok_script(),
    )
    .await;

    assert_eq!(outcome.header("user-agent"), Some("pi"));
    assert_eq!(outcome.header("x-openrouter-title"), Some("model-title"));
    assert_eq!(outcome.header("http-referer"), None);
}

#[tokio::test]
async fn keeps_impersonating_model_headers_over_the_identity_user_agent() {
    let model = completions_model(json!({
        "provider": "github-copilot",
        "baseUrl": "https://api.githubcopilot.com",
        "headers": {"User-Agent": "GitHubCopilotChat/0.35.0"},
    }));
    let outcome = run_stream(
        &model,
        hello(),
        json!({"identity": {"userAgent": {"custom": "acme"}}}),
        ok_script(),
    )
    .await;

    assert_eq!(
        outcome.header("user-agent"),
        Some("GitHubCopilotChat/0.35.0")
    );
}
