use pixy_ai::types::CacheRetention;
use serde_json::{Value, json};

use crate::{
    completions_support::{Outcome, builtin, model_value, ok_script, run_stream},
    provider_support::model,
};

fn create_model(extra: Value) -> pixy_ai::types::Model {
    let mut value = model_value(&builtin("openai", "gpt-4o-mini"));
    value["api"] = json!("openai-completions");
    value.as_object_mut().expect("model").remove("compat");
    for (key, item) in extra.as_object().into_iter().flatten() {
        value[key] = item.clone();
    }
    model(value)
}

fn context() -> pixy_ai::types::TranscriptContext {
    pixy_ai::utils::transcript::normalize_context(
        serde_json::from_value(json!({
            "systemPrompt": "sys",
            "messages": [{"role": "user", "content": "hi", "timestamp": 1}],
        }))
        .expect("context"),
    )
}

async fn capture(options: Value, model: &pixy_ai::types::Model) -> Outcome {
    let mut merged = json!({"apiKey": "test-key"});
    for (key, value) in options.as_object().into_iter().flatten() {
        merged[key] = value.clone();
    }
    run_stream(model, context(), merged, ok_script()).await
}

fn key(outcome: &Outcome) -> Option<&Value> {
    outcome.payload.get("prompt_cache_key")
}

fn retention(outcome: &Outcome) -> Option<&Value> {
    outcome.payload.get("prompt_cache_retention")
}

fn proxy(compat: Value) -> pixy_ai::types::Model {
    create_model(json!({"baseUrl": "https://proxy.example.com/v1", "compat": compat}))
}

#[tokio::test]
async fn sets_prompt_cache_key_for_direct_open_ai_requests_when_caching_is_enabled() {
    let outcome = capture(
        json!({"sessionId": "session-123"}),
        &create_model(json!({})),
    )
    .await;
    assert_eq!(key(&outcome), Some(&json!("session-123")));
    assert!(retention(&outcome).is_none());
}

#[tokio::test]
async fn sets_prompt_cache_retention_to_24h_for_direct_open_ai_requests_when_cache_retention_is_long()
 {
    let outcome = capture(
        json!({"cacheRetention": "long", "sessionId": "session-456"}),
        &create_model(json!({})),
    )
    .await;
    assert_eq!(key(&outcome), Some(&json!("session-456")));
    assert_eq!(retention(&outcome), Some(&json!("24h")));
}

#[tokio::test]
async fn clamps_prompt_cache_key_to_open_ai_s_64_character_limit() {
    let outcome = capture(
        json!({"sessionId": "x".repeat(67)}),
        &create_model(json!({})),
    )
    .await;
    assert_eq!(key(&outcome), Some(&json!("x".repeat(64))));
}

#[tokio::test]
async fn omits_prompt_cache_fields_when_cache_retention_is_none() {
    let outcome = capture(
        json!({"cacheRetention": "none", "sessionId": "session-789"}),
        &create_model(json!({})),
    )
    .await;
    assert!(key(&outcome).is_none());
    assert!(retention(&outcome).is_none());
}

#[tokio::test]
async fn omits_prompt_cache_fields_for_non_open_ai_base_urls_without_compatible_long_retention() {
    let outcome = capture(
        json!({"cacheRetention": "long", "sessionId": "session-proxy"}),
        &proxy(json!({"supportsLongCacheRetention": false})),
    )
    .await;
    assert!(key(&outcome).is_none());
    assert!(retention(&outcome).is_none());
}

#[tokio::test]
async fn sends_a_stable_cache_key_through_an_opted_in_proxy_with_retention() {
    let model =
        proxy(json!({"promptCacheKeyMode": "enabled", "supportsLongCacheRetention": false}));
    for cache_retention in [None, Some("short"), Some("long")] {
        let mut options = json!({"sessionId": "session-proxy"});
        if let Some(value) = cache_retention {
            options["cacheRetention"] = json!(value);
        }
        let first = capture(options.clone(), &model).await;
        let repeated = capture(options.clone(), &model).await;
        let mut other_options = options.clone();
        other_options["sessionId"] = json!("other-session");
        let other = capture(other_options, &model).await;
        assert_eq!(
            key(&first),
            Some(&json!("session-proxy")),
            "{cache_retention:?}"
        );
        assert_eq!(key(&repeated), key(&first), "{cache_retention:?}");
        assert_eq!(
            key(&other),
            Some(&json!("other-session")),
            "{cache_retention:?}"
        );
        assert!(retention(&first).is_none(), "{cache_retention:?}");
        assert_eq!(first.header("session_id"), None, "{cache_retention:?}");
    }
}

#[tokio::test]
async fn preserves_default_proxy_behavior_with_mode() {
    for mode in [None, Some("auto")] {
        let model = match mode {
            Some(mode) => proxy(json!({"promptCacheKeyMode": mode})),
            None => create_model(json!({"baseUrl": "https://proxy.example.com/v1"})),
        };
        let short = capture(json!({"sessionId": "session-proxy"}), &model).await;
        let long = capture(
            json!({"cacheRetention": "long", "sessionId": "session-proxy"}),
            &model,
        )
        .await;
        assert!(key(&short).is_none(), "{mode:?}");
        assert_eq!(key(&long), Some(&json!("session-proxy")), "{mode:?}");
        assert_eq!(retention(&long), Some(&json!("24h")), "{mode:?}");
    }
}

#[tokio::test]
async fn selects_cache_keys_from_endpoint_and_compat_even_when_provider_conflicts() {
    use CacheRetention::{Long, None as NoCache, Short};

    for (provider, url, mode, retention, expected) in [
        ("openai", "https://proxy.example/v1", "auto", Short, false),
        ("openai", "https://proxy.example/v1", "auto", Long, true),
        (
            "openrouter",
            "https://proxy.example/api.openai.com/v1",
            "auto",
            Short,
            true,
        ),
        ("custom", "https://API.OPENAI.COM/v1", "auto", Short, false),
        (
            "together",
            "https://api.together.xyz/v1",
            "auto",
            Long,
            false,
        ),
        (
            "together",
            "https://api.together.xyz/v1",
            "enabled",
            Long,
            true,
        ),
        (
            "nvidia",
            "https://api.openai.com/v1",
            "disabled",
            Long,
            false,
        ),
        (
            "openai",
            "https://api.openai.com/v1",
            "enabled",
            NoCache,
            false,
        ),
    ] {
        let model = create_model(json!({
            "provider": provider, "baseUrl": url, "compat": {"promptCacheKeyMode": mode},
        }));
        let outcome = capture(
            json!({"sessionId": "affinity", "cacheRetention": retention}),
            &model,
        )
        .await;
        assert_eq!(
            key(&outcome).and_then(Value::as_str),
            expected.then_some("affinity"),
            "{provider} {url} {mode} {retention:?}"
        );
    }
}

#[tokio::test]
async fn respects_disabled_caching_on_an_opted_in_proxy() {
    let outcome = capture(
        json!({"cacheRetention": "none", "sessionId": "session-proxy", "env": {(pixy_identity::ENV_CACHE_RETENTION): "long"}}),
        &proxy(json!({"promptCacheKeyMode": "enabled"})),
    )
    .await;
    assert!(key(&outcome).is_none());
    assert!(retention(&outcome).is_none());
}

#[tokio::test]
async fn allows_disabling_cache_keys_with_retention() {
    for cache_retention in ["short", "long"] {
        let outcome = capture(
            json!({"cacheRetention": cache_retention, "sessionId": "session-disabled"}),
            &create_model(json!({"compat": {"promptCacheKeyMode": "disabled"}})),
        )
        .await;
        assert!(key(&outcome).is_none(), "{cache_retention}");
        if cache_retention == "long" {
            assert_eq!(retention(&outcome), Some(&json!("24h")));
        } else {
            assert!(retention(&outcome).is_none());
        }
    }
}

#[tokio::test]
async fn lets_a_proxy_disable_cache_keys_independently_of_long_retention() {
    let outcome = capture(
        json!({"cacheRetention": "long", "sessionId": "session-proxy"}),
        &proxy(json!({"promptCacheKeyMode": "disabled", "supportsLongCacheRetention": true})),
    )
    .await;
    assert!(key(&outcome).is_none());
    assert_eq!(retention(&outcome), Some(&json!("24h")));
}

#[tokio::test]
async fn does_not_invent_an_identity_for_an_opted_in_proxy() {
    let outcome = capture(json!({}), &proxy(json!({"promptCacheKeyMode": "enabled"}))).await;
    assert!(key(&outcome).is_none());
}

#[tokio::test]
async fn clamps_proxy_cache_keys_to_64_unicode_characters() {
    let outcome = capture(
        json!({"sessionId": "𐐀".repeat(67)}),
        &proxy(json!({"promptCacheKeyMode": "enabled"})),
    )
    .await;
    assert_eq!(key(&outcome), Some(&json!("𐐀".repeat(64))));
}

#[tokio::test]
async fn uses_pixy_cache_retention_for_direct_open_ai_requests() {
    let outcome = capture(
        json!({"sessionId": "session-env", "env": {(pixy_identity::ENV_CACHE_RETENTION): "long"}}),
        &create_model(json!({})),
    )
    .await;
    assert_eq!(key(&outcome), Some(&json!("session-env")));
    assert_eq!(retention(&outcome), Some(&json!("24h")));
}

#[tokio::test]
async fn sends_known_session_affinity_headers_when_compat_send_session_affinity_headers_is_enabled()
{
    let outcome = capture(
        json!({"sessionId": "session-affinity"}),
        &proxy(json!({"sendSessionAffinityHeaders": true})),
    )
    .await;
    assert_eq!(outcome.header("session_id"), Some("session-affinity"));
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("session-affinity")
    );
    assert_eq!(
        outcome.header("x-session-affinity"),
        Some("session-affinity")
    );
}

#[tokio::test]
async fn sends_fireworks_session_affinity() {
    for id in [
        "accounts/fireworks/models/glm-5p3",
        "accounts/fireworks/routers/glm-5p3-fast",
    ] {
        let outcome = capture(
            json!({"sessionId": "fireworks-session"}),
            &builtin("fireworks", id),
        )
        .await;
        assert_eq!(
            outcome.header("x-session-affinity"),
            Some("fireworks-session"),
            "{id}"
        );
    }
}

#[tokio::test]
async fn sends_baseten_session_affinity_for_built_in_catalog_models() {
    let outcome = capture(
        json!({"sessionId": "baseten-catalog-session"}),
        &builtin("baseten", "zai-org/GLM-5.2"),
    )
    .await;
    assert_eq!(
        outcome.header("x-session-affinity"),
        Some("baseten-catalog-session")
    );
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("baseten-catalog-session")
    );
}

#[tokio::test]
async fn uses_open_ai_no_session_format_when_configured() {
    let outcome = capture(
        json!({"sessionId": "session-nosession"}),
        &create_model(json!({"compat": {
            "sendSessionAffinityHeaders": true, "sessionAffinityFormat": "openai-nosession",
        }})),
    )
    .await;
    assert!(outcome.payload.get("session_id").is_none());
    assert_eq!(key(&outcome), Some(&json!("session-nosession")));
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("session-nosession")
    );
    assert_eq!(
        outcome.header("x-session-affinity"),
        Some("session-nosession")
    );
    assert_eq!(outcome.header("x-session-id"), None);
}

#[tokio::test]
async fn uses_open_router_session_affinity_header_when_configured() {
    let outcome = capture(
        json!({"sessionId": "session-proxy"}),
        &proxy(json!({"sendSessionAffinityHeaders": true, "sessionAffinityFormat": "openrouter"})),
    )
    .await;
    assert!(outcome.payload.get("session_id").is_none());
    assert!(key(&outcome).is_none());
    assert_eq!(outcome.header("x-session-id"), Some("session-proxy"));
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn sends_open_router_session_affinity_header_by_default_for_built_in_open_router_models() {
    let outcome = capture(
        json!({"sessionId": "session-openrouter"}),
        &builtin("openrouter", "auto"),
    )
    .await;
    assert!(outcome.payload.get("session_id").is_none());
    assert!(key(&outcome).is_none());
    assert_eq!(outcome.header("x-session-id"), Some("session-openrouter"));
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn omits_open_router_session_affinity_data_when_disabled() {
    let outcome = capture(
        json!({"sessionId": "session-openrouter"}),
        &create_model(json!({
            "provider": "openrouter", "baseUrl": "https://openrouter.ai/api/v1",
            "compat": {"sendSessionAffinityHeaders": false},
        })),
    )
    .await;
    assert!(outcome.payload.get("session_id").is_none());
    assert!(key(&outcome).is_none());
    assert_eq!(outcome.header("x-session-id"), None);
}

#[tokio::test]
async fn omits_session_affinity_headers_when_cache_retention_is_none() {
    let outcome = capture(
        json!({"cacheRetention": "none", "sessionId": "session-affinity"}),
        &proxy(json!({"sendSessionAffinityHeaders": true})),
    )
    .await;
    assert_eq!(outcome.header("session_id"), None);
    assert_eq!(outcome.header("x-client-request-id"), None);
    assert_eq!(outcome.header("x-session-affinity"), None);
}

#[tokio::test]
async fn lets_explicit_headers_override_generated_session_affinity_headers() {
    let outcome = capture(
        json!({
            "sessionId": "session-affinity",
            "headers": {
                "session_id": "override-session",
                "x-client-request-id": "override-request",
                "x-session-affinity": "override-affinity",
            },
        }),
        &proxy(json!({"sendSessionAffinityHeaders": true})),
    )
    .await;
    assert_eq!(outcome.header("session_id"), Some("override-session"));
    assert_eq!(
        outcome.header("x-client-request-id"),
        Some("override-request")
    );
    assert_eq!(
        outcome.header("x-session-affinity"),
        Some("override-affinity")
    );
}
