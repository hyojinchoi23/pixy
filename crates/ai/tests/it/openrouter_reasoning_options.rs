use serde_json::{Value, json};

use crate::{
    completions_support::{completions_model, ok_script, run_simple},
    provider_support::{context, message},
};

fn hello() -> pixy_ai::types::TranscriptContext {
    context(
        vec![message(
            json!({"role": "user", "content": "Hello", "timestamp": 0}),
        )],
        vec![],
    )
}

fn mandatory_map() -> Value {
    json!({
        "off": null, "minimal": null, "low": "low", "medium": null,
        "high": "high", "xhigh": null, "max": "max",
    })
}

fn open_router_model(thinking_level_map: Option<Value>) -> pixy_ai::types::Model {
    let mut props = json!({
        "id": "stealth/ox-alpha",
        "name": "Ox Alpha",
        "provider": "openrouter",
        "baseUrl": "https://example.invalid/v1",
        "reasoning": true,
        "maxTokens": 4096,
        "compat": {"thinkingFormat": "openrouter"},
    });
    if let Some(map) = thinking_level_map {
        props["thinkingLevelMap"] = map;
    }
    completions_model(props)
}

async fn capture(model: &pixy_ai::types::Model, reasoning: Option<&str>) -> Value {
    let extra = reasoning.map_or_else(|| json!({}), |level| json!({"reasoning": level}));
    run_simple(model, hello(), extra, ok_script()).await.payload
}

#[tokio::test]
async fn omits_reasoning_when_a_background_call_does_not_request_it() {
    let payload = capture(&open_router_model(Some(mandatory_map())), None).await;
    assert!(payload.get("reasoning").is_none(), "{payload}");
}

#[tokio::test]
async fn still_sends_an_explicitly_selected_supported_effort() {
    let payload = capture(&open_router_model(Some(mandatory_map())), Some("low")).await;
    assert_eq!(payload["reasoning"]["effort"], "low");
}

#[tokio::test]
async fn continues_to_explicitly_disable_reasoning_for_optional_models() {
    let payload = capture(&open_router_model(None), None).await;
    assert_eq!(payload["reasoning"]["effort"], "none");
}
