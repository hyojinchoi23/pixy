use serde_json::{Value, json};

use crate::utils::identity::{
    ClientAttribution, ClientIdentity, UserAgentMode, UserAgentName, get_identity_headers_for,
    get_open_code_session_headers_for, merge_client_identity,
};

fn pi() -> ClientAttribution {
    ClientAttribution {
        name: "pi".into(),
        url: "https://pi.dev".into(),
        categories: vec!["cli-agent".into()],
    }
}

fn acme(categories: &[&str]) -> ClientAttribution {
    ClientAttribution {
        name: "acme".into(),
        url: "https://acme.example".into(),
        categories: categories.iter().map(|value| (*value).into()).collect(),
    }
}

fn headers(provider: &str, base_url: &str, identity: &ClientIdentity) -> Value {
    let mut headers = serde_json::to_value(get_identity_headers_for(provider, base_url, identity))
        .expect("headers");
    headers
        .as_object_mut()
        .expect("object")
        .remove("user-agent");
    headers
}

fn default_user_agent(version: &str) -> String {
    format!(
        "pi/{version} ({}; rust; {})",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn user_agent(identity: &ClientIdentity) -> String {
    get_identity_headers_for("openai", "https://api.openai.com/v1", identity)
        .get("user-agent")
        .cloned()
        .flatten()
        .expect("user agent")
}

fn with_attribution(attribution: ClientAttribution) -> ClientIdentity {
    ClientIdentity {
        attribution: Some(attribution),
        ..Default::default()
    }
}

#[test]
fn keeps_the_version_constant_in_sync_with_package_json() {
    assert_eq!(
        user_agent(&ClientIdentity::default()),
        default_user_agent("1.7.0")
    );
}

#[test]
fn formats_user_agents() {
    assert_eq!(
        user_agent(&ClientIdentity::default()),
        default_user_agent("1.7.0")
    );
    assert_eq!(
        user_agent(&ClientIdentity {
            version: Some("9.9.9".into()),
            ..Default::default()
        }),
        default_user_agent("9.9.9")
    );
    assert_eq!(
        user_agent(&ClientIdentity {
            user_agent: Some(UserAgentMode::Named(UserAgentName::Short)),
            version: Some("9.9.9".into()),
            ..Default::default()
        }),
        "pi"
    );
    assert_eq!(
        user_agent(&ClientIdentity {
            user_agent: Some(UserAgentMode::Custom {
                custom: "acme/1.0".into()
            }),
            ..Default::default()
        }),
        "acme/1.0"
    );
}

#[test]
fn merges_identities_field_by_field() {
    let merged = merge_client_identity(
        &ClientIdentity {
            attribution: Some(pi()),
            user_agent: Some(UserAgentMode::Named(UserAgentName::Short)),
            ..Default::default()
        },
        &ClientIdentity {
            version: Some("1.0.0".into()),
            ..Default::default()
        },
    );
    assert_eq!(merged.attribution.expect("attribution").name, "pi");
    assert!(matches!(
        merged.user_agent,
        Some(UserAgentMode::Named(UserAgentName::Short))
    ));
    assert_eq!(merged.version.as_deref(), Some("1.0.0"));

    let empty = merge_client_identity(&ClientIdentity::default(), &ClientIdentity::default());
    assert!(empty.attribution.is_none() && empty.user_agent.is_none() && empty.version.is_none());
}

#[test]
fn sends_no_attribution_unless_enabled() {
    let identity = ClientIdentity::default();
    assert_eq!(
        headers("openrouter", "https://openrouter.ai/api/v1", &identity),
        json!({})
    );
    assert_eq!(user_agent(&identity), default_user_agent("1.7.0"));
}

#[test]
fn attributes_open_router_requests() {
    let url = "https://openrouter.ai/api/v1";
    assert_eq!(
        headers("openrouter", url, &with_attribution(pi())),
        json!({
            "http-referer": "https://pi.dev",
            "x-openrouter-title": "pi",
            "x-openrouter-categories": "cli-agent",
        })
    );
    assert_eq!(
        headers(
            "openrouter",
            url,
            &with_attribution(acme(&["cli-agent", "cloud-agent"]))
        ),
        json!({
            "http-referer": "https://acme.example",
            "x-openrouter-title": "acme",
            "x-openrouter-categories": "cli-agent,cloud-agent",
        })
    );
    assert_eq!(
        headers("openrouter", url, &with_attribution(acme(&[]))),
        json!({"http-referer": "https://acme.example", "x-openrouter-title": "acme"})
    );
    let custom = headers("custom", "not-a-url-openrouter.ai", &with_attribution(pi()));
    assert_eq!(custom["x-openrouter-title"], "pi");
}

#[test]
fn attributes_nvidia_nim_requests_with_a_capitalized_name_and_open_code_requests_with_the_name() {
    assert_eq!(
        headers("nvidia", "https://example.test/v1", &with_attribution(pi())),
        json!({"x-billing-invoke-origin": "Pi"})
    );
    assert_eq!(
        headers(
            "custom-nim",
            "https://integrate.api.nvidia.com/v1",
            &with_attribution(acme(&[]))
        ),
        json!({"x-billing-invoke-origin": "Acme"})
    );
    assert_eq!(
        headers(
            "opencode",
            "https://opencode.ai/zen/v1",
            &with_attribution(pi())
        ),
        json!({"x-opencode-client": "pi"})
    );
    assert_eq!(
        headers(
            "custom",
            "https://opencode.ai/zen/v1",
            &with_attribution(acme(&[]))
        ),
        json!({"x-opencode-client": "acme"})
    );
}

#[test]
fn does_not_attribute_nvidia_models_routed_through_gateways_to_nvidia() {
    let openrouter = headers(
        "openrouter",
        "https://openrouter.ai/api/v1",
        &with_attribution(pi()),
    );
    assert!(openrouter.get("x-billing-invoke-origin").is_none());
    assert_eq!(
        headers(
            "vercel-ai-gateway",
            "https://ai-gateway.vercel.sh/v1",
            &with_attribution(pi())
        ),
        json!({})
    );
}

#[test]
fn sends_the_open_code_session_header_to_custom_providers_pointing_at_open_code() {
    let headers = |provider: &str, session: Option<&str>| {
        serde_json::to_value(get_open_code_session_headers_for(
            provider,
            "https://opencode.ai/zen/v1",
            session,
        ))
        .expect("headers")
    };
    assert_eq!(
        headers("custom-opencode", Some("session-1")),
        json!({"x-opencode-session": "session-1"})
    );
    assert_eq!(headers("custom-opencode", None), json!({}));
}
