use std::{net::TcpListener, sync::Arc};

use pixy_ai::{
    api::openai_completions::{self, OpenAICompletionsOptions},
    types::StopReason,
};
use serde_json::json;

use crate::{
    completions_support::{completions_model, hello},
    provider_support::collect,
};

#[tokio::test]
async fn surfaces_the_reason_from_a_real_connection_failure() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let model = completions_model(json!({"baseUrl": format!("http://127.0.0.1:{port}/v1")}));
    let mut options = OpenAICompletionsOptions::default();
    options.stream.api_key = Some("test".into());
    options.stream.max_retries = 0;
    let stream = openai_completions::stream(Arc::new(model), hello(), options);
    let (_, result) = collect(stream).await;
    let message = result.read(|message| (message.stop_reason, message.error_message.clone()));
    assert_eq!(message.0, StopReason::Error);
    let text = message.1.expect("error message");
    assert!(text.starts_with("Connection error.: "), "{text}");
    assert!(text.len() > "Connection error.: ".len(), "{text}");
}
