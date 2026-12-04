use serde_json::json;

use crate::providers::compat_schema::{
    ResolvedCompat, SessionAffinityFormat, completions_prompt_cache_key_enabled,
};

use super::model;

#[test]
fn resolves_completions_defaults_for_provider_ids_and_endpoint_aliases() {
    let proxy = "https://proxy.example/v1";
    for (targets, expected) in [
        (
            &[
                ("deepseek", proxy),
                ("custom", "https://API.DEEPSEEK.COM/v1"),
            ][..],
            ("deepseek", "max_tokens", [false, false, true, true, true]),
        ),
        (
            &[("ant-ling", proxy)][..],
            (
                "deepseek",
                "max_tokens",
                [false, false, false, false, false],
            ),
        ),
        (
            &[
                ("zai-coding-cn", proxy),
                ("custom", "https://open.bigmodel.cn/v1"),
            ][..],
            ("zai", "max_tokens", [false, false, false, false, true]),
        ),
        (
            &[
                ("together", proxy),
                ("custom", "https://api.together.xyz/v1"),
            ][..],
            (
                "together",
                "max_tokens",
                [false, false, false, false, false],
            ),
        ),
        (
            &[
                ("moonshotai-cn", proxy),
                ("custom", "https://api.moonshot.ai/v1"),
            ][..],
            ("openai", "max_tokens", [false, false, false, false, true]),
        ),
        (
            &[
                ("nvidia", proxy),
                ("custom", "https://proxy.example/integrate.api.nvidia.com"),
                ("cloudflare-ai-gateway", proxy),
            ][..],
            ("openai", "max_tokens", [false, false, false, false, false]),
        ),
        (
            &[
                ("custom", "https://INTEGRATE.API.NVIDIA.COM/v1"),
                ("opencode-go", proxy),
            ][..],
            (
                "openai",
                "max_completion_tokens",
                [true, false, true, false, true],
            ),
        ),
        (
            &[
                ("cerebras", proxy),
                ("opencode", proxy),
                ("custom", "https://opencode.ai/zen/v1"),
            ][..],
            (
                "openai",
                "max_completion_tokens",
                [false, false, true, false, true],
            ),
        ),
        (
            &[("xai", proxy)][..],
            (
                "openai",
                "max_completion_tokens",
                [false, false, false, false, true],
            ),
        ),
        (
            &[("cloudflare-workers-ai", proxy)][..],
            (
                "openai",
                "max_completion_tokens",
                [false, false, true, false, false],
            ),
        ),
        (
            &[
                ("openai", proxy),
                ("custom", "https://proxy.example/api.openai.com/v1"),
            ][..],
            (
                "openai",
                "max_completion_tokens",
                [true, true, true, false, true],
            ),
        ),
        (
            &[("custom", "https://llm.chutes.ai/v1")][..],
            ("openai", "max_tokens", [false, false, true, false, true]),
        ),
        (
            &[("zai", "https://api.together.ai/openrouter.ai/deepseek.com")][..],
            ("deepseek", "max_tokens", [false, false, false, true, false]),
        ),
    ] {
        for (provider, base_url) in targets {
            let model = model(json!({"provider": provider, "baseUrl": base_url}));
            let compat = ResolvedCompat::for_model(&model);
            assert_eq!(
                (
                    compat.thinking_format,
                    compat.max_tokens_field,
                    [
                        compat.supports_store,
                        compat.supports_developer_role,
                        compat.supports_reasoning_effort,
                        compat.requires_reasoning_content_on_assistant_messages,
                        compat.supports_long_cache_retention,
                    ],
                ),
                expected,
                "{provider} {base_url}"
            );
        }
    }
}

#[test]
fn resolves_openrouter_cache_control_and_session_affinity_independently() {
    use SessionAffinityFormat::{OpenAi, OpenRouter, WithoutSessionId};

    for (provider, base_url, id, overrides, expected) in [
        (
            "openrouter",
            "https://proxy.example/v1",
            "anthropic/claude",
            json!(null),
            ("openrouter", true, OpenRouter, true),
        ),
        (
            "openrouter",
            "https://proxy.example/v1",
            "other/claude",
            json!(null),
            ("openrouter", false, OpenRouter, true),
        ),
        (
            "custom",
            "https://openrouter.ai/v1",
            "anthropic/claude",
            json!(null),
            ("openrouter", false, OpenRouter, true),
        ),
        (
            "custom",
            "https://proxy.example/v1/openrouter.ai",
            "anthropic/claude",
            json!(null),
            ("openrouter", false, OpenRouter, true),
        ),
        (
            "together",
            "https://openrouter.ai/v1",
            "anthropic/claude",
            json!(null),
            ("together", false, OpenRouter, true),
        ),
        (
            "openrouter",
            "https://api.z.ai/v1",
            "anthropic/claude",
            json!({
                "thinkingFormat": "ant-ling",
                "cacheControlFormat": "custom",
                "sessionAffinityFormat": "openai-nosession",
                "sendSessionAffinityHeaders": false,
            }),
            ("deepseek", false, WithoutSessionId, false),
        ),
        (
            "custom",
            "https://proxy.example/v1",
            "other/claude",
            json!({"cacheControlFormat": "anthropic", "sendSessionAffinityHeaders": true}),
            ("openai", true, OpenAi, true),
        ),
    ] {
        let model = model(json!({
            "provider": provider, "baseUrl": base_url, "id": id, "compat": overrides,
        }));
        let compat = ResolvedCompat::for_model(&model);
        assert_eq!(
            (
                compat.thinking_format,
                compat.anthropic_cache_control,
                compat.session_affinity_format,
                compat.send_session_affinity_headers
            ),
            expected,
            "{provider} {base_url} {id}"
        );
    }
}

#[test]
fn resolves_completions_cache_key_mode_from_model_and_active_retention() {
    let proxy = "https://proxy.example/v1";
    let openai_fragment = "https://proxy.example/api.openai.com/v1";
    for (provider, url, mode, long, expected) in [
        ("openai", proxy, None, false, false),
        ("openai", proxy, None, true, true),
        ("custom", proxy, Some("enabled"), false, true),
        ("custom", openai_fragment, Some("auto"), false, true),
        ("custom", openai_fragment, Some("disabled"), true, false),
    ] {
        let model = model(json!({
            "provider": provider, "baseUrl": url, "compat": {"promptCacheKeyMode": mode},
        }));
        assert_eq!(
            completions_prompt_cache_key_enabled(&model, long),
            expected,
            "{provider} {url} {mode:?} {long}"
        );
    }
}
