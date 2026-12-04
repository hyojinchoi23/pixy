use std::sync::Arc;

use pixy_ai::{
    auth::{
        context::EmptyAuthContext,
        oauth::{kimi_coding::KimiCodingOAuth, openai_chatgpt::OpenAIChatGPTOAuth, xai::XaiOAuth},
        types::{OAuthAuth, OAuthCredential},
    },
    utils::http::{Fetch, HttpRequest},
};
use tokio_util::sync::CancellationToken;

use crate::fetch::{FetchFn, response};

const SECRET: &str = "FAKE-TOKEN-VALUE";

fn stored() -> OAuthCredential {
    OAuthCredential {
        access: "old-access".into(),
        refresh: "old-refresh".into(),
        expires: 0.0,
        extra: [("clientId".to_owned(), serde_json::json!("client"))]
            .into_iter()
            .collect(),
    }
}

fn echoing(status: u16, body: String) -> Arc<dyn Fetch> {
    Arc::new(FetchFn(move |_: &HttpRequest| {
        response(status, body.clone())
    }))
}

fn bodies() -> [String; 2] {
    [
        serde_json::json!({
            "error": "invalid_grant", "error_description": format!("echo {SECRET}"),
            "refresh_token": SECRET, "access_token": SECRET,
        })
        .to_string(),
        format!("plain text {SECRET}"),
    ]
}

#[tokio::test]
async fn token_failures_expose_only_the_status_and_a_safe_error_code() {
    for body in bodies() {
        let fetch = echoing(400, body.clone());
        let providers: Vec<(&str, Arc<dyn OAuthAuth>)> = vec![
            (
                "chatgpt",
                Arc::new(OpenAIChatGPTOAuth::new(
                    Arc::new(EmptyAuthContext),
                    fetch.clone(),
                )),
            ),
            ("xai", Arc::new(XaiOAuth::new(fetch.clone()))),
            (
                "kimi",
                Arc::new(KimiCodingOAuth::new(
                    Arc::new(EmptyAuthContext),
                    fetch.clone(),
                )),
            ),
        ];
        for (name, oauth) in providers {
            let error = oauth
                .refresh(&stored(), &CancellationToken::new())
                .await
                .err()
                .unwrap_or_else(|| panic!("{name} should fail"));
            assert!(!error.message.contains(SECRET), "{name}: {}", error.message);
            assert!(!error.message.contains("echo"), "{name}: {}", error.message);
        }
    }
}
