use pixy_ai::{
    types::ProviderEnv,
    utils::node_http_proxy::{
        UNSUPPORTED_PROXY_PROTOCOL_MESSAGE, resolve_http_proxy_url_for_target,
    },
};

fn process(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let entries: Vec<(String, String)> = entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    move |name| {
        entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }
}

fn resolve(
    target: &str,
    scoped: Option<&ProviderEnv>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    resolve_http_proxy_url_for_target(target, scoped, env)
        .expect("resolve")
        .map(|url| url.to_string())
}

#[test]
fn respects_no_proxy_exclusions() {
    let env = process(&[
        ("HTTPS_PROXY", "http://proxy.example:8080"),
        ("NO_PROXY", "bedrock-runtime.us-east-1.amazonaws.com"),
    ]);
    assert_eq!(
        resolve(
            "https://bedrock-runtime.us-east-1.amazonaws.com",
            None,
            &env
        ),
        None
    );
}

#[test]
fn resolves_http_and_https_proxy_urls() {
    let env = process(&[("HTTPS_PROXY", "http://proxy.example:8080")]);
    assert_eq!(
        resolve(
            "https://bedrock-runtime.us-east-1.amazonaws.com",
            None,
            &env
        )
        .as_deref(),
        Some("http://proxy.example:8080/")
    );
}

#[test]
fn prefers_scoped_proxy_env_aliases_before_process_env_aliases() {
    let env = process(&[("https_proxy", "http://process-proxy.example:8080")]);
    let scoped = ProviderEnv::from([(
        "HTTPS_PROXY".to_owned(),
        "http://scoped-proxy.example:8080".to_owned(),
    )]);
    assert_eq!(
        resolve(
            "https://bedrock-runtime.us-east-1.amazonaws.com",
            Some(&scoped),
            &env
        )
        .as_deref(),
        Some("http://scoped-proxy.example:8080/")
    );
}

#[test]
fn rejects_socks_and_pac_proxy_urls_explicitly() {
    let env = process(&[("HTTPS_PROXY", "socks5://proxy.example:1080")]);
    let error = resolve_http_proxy_url_for_target(
        "https://bedrock-runtime.us-east-1.amazonaws.com",
        None,
        &env,
    )
    .expect_err("socks rejected");
    assert!(error.message.contains(UNSUPPORTED_PROXY_PROTOCOL_MESSAGE));
}

#[test]
fn redacts_userinfo_in_invalid_proxy_url_errors() {
    for (proxy, redacted) in [
        (
            "http://test-user:test-password@proxy.example:bad",
            "http://***:***@proxy.example:bad",
        ),
        (
            "test-user@proxy.example:bad",
            "https://***@proxy.example:bad",
        ),
        (
            "http:////test-user:test@password@proxy.example:bad/path",
            "http:////***:***@proxy.example:bad/path",
        ),
        (
            "http://proxy.example:bad/path@item",
            "http://proxy.example:bad/path@item",
        ),
    ] {
        let entries = [("HTTPS_PROXY", proxy)];
        let env = process(&entries);
        let error = resolve_http_proxy_url_for_target("https://example.com", None, &env)
            .expect_err("invalid proxy URL");
        assert_eq!(
            error.message,
            format!("Invalid proxy URL \"{redacted}\": invalid port number")
        );
    }
}

#[test]
fn handles_subdomain_wildcards_ipv6_and_ports_in_no_proxy() {
    let env = process(&[
        ("HTTPS_PROXY", "http://proxy.example:8080"),
        (
            "NO_PROXY",
            "example.com, .wildcard.org, *.star.net, ::1, [2001:db8::1], 127.0.0.1:8080",
        ),
    ]);
    for target in [
        "https://example.com",
        "https://api.example.com",
        "https://wildcard.org",
        "https://api.wildcard.org",
        "https://star.net",
        "https://api.star.net",
        "https://[::1]:80",
        "https://[2001:db8::1]",
        "https://127.0.0.1:8080",
    ] {
        assert_eq!(resolve(target, None, &env), None, "{target}");
    }
    for target in ["https://notexample.com", "https://127.0.0.1:3000"] {
        assert_eq!(
            resolve(target, None, &env).as_deref(),
            Some("http://proxy.example:8080/"),
            "{target}"
        );
    }
}
