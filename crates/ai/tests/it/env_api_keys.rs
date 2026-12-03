use pixy_ai::{
    auth::context::EnvContext,
    env_api_keys::{find_env_keys, get_env_api_key},
    types::ProviderEnv,
};

fn lookup(provider: &str, values: &[(&str, &str)]) -> (Option<Vec<&'static str>>, Option<String>) {
    let ctx = EnvContext::new(
        |name: &str| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
        },
        None,
    );
    let overrides = ProviderEnv::new();
    (
        find_env_keys(provider, &ctx, &overrides),
        get_env_api_key(provider, &ctx, &overrides),
    )
}

#[test]
fn ignores_generic_github_tokens_for_copilot() {
    assert_eq!(
        lookup(
            "github-copilot",
            &[("GH_TOKEN", "gh-token"), ("GITHUB_TOKEN", "github-token")]
        ),
        (None, None)
    );
}

#[test]
fn resolves_copilot_github_token() {
    assert_eq!(
        lookup(
            "github-copilot",
            &[
                ("COPILOT_GITHUB_TOKEN", "copilot-token"),
                ("GH_TOKEN", "gh-token"),
                ("GITHUB_TOKEN", "github-token")
            ]
        ),
        (
            Some(vec!["COPILOT_GITHUB_TOKEN"]),
            Some("copilot-token".into())
        ),
    );
}

#[test]
fn resolves_zai_china_coding_plan_key() {
    assert_eq!(
        lookup(
            "zai-coding-cn",
            &[("ZAI_CODING_CN_API_KEY", "zai-coding-cn-token")]
        ),
        (
            Some(vec!["ZAI_CODING_CN_API_KEY"]),
            Some("zai-coding-cn-token".into())
        )
    );
}

#[test]
fn reports_anthropic_auth_token_and_prefers_oauth_for_api_key() {
    assert_eq!(
        lookup(
            "anthropic",
            &[
                ("ANTHROPIC_AUTH_TOKEN", "auth-token"),
                ("ANTHROPIC_OAUTH_TOKEN", "oauth-token"),
                ("ANTHROPIC_API_KEY", "api-key")
            ]
        ),
        (
            Some(vec![
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_OAUTH_TOKEN",
                "ANTHROPIC_API_KEY"
            ]),
            Some("oauth-token".into())
        ),
    );
}

#[test]
fn does_not_use_anthropic_auth_token_as_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_AUTH_TOKEN", "auth-token")]),
        (Some(vec!["ANTHROPIC_AUTH_TOKEN"]), None)
    );
}

#[test]
fn preserves_anthropic_oauth_token_as_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_OAUTH_TOKEN", "oauth-token")]),
        (
            Some(vec!["ANTHROPIC_OAUTH_TOKEN"]),
            Some("oauth-token".into())
        )
    );
}

#[test]
fn falls_back_to_anthropic_api_key() {
    assert_eq!(
        lookup("anthropic", &[("ANTHROPIC_API_KEY", "api-key")])
            .1
            .as_deref(),
        Some("api-key")
    );
}
