use super::*;
use pixy_ai::{
    auth::{
        context::EnvContext, credential_store::InMemoryCredentialStore,
        resolve::AuthResolutionOverrides,
    },
    models::Models,
    types::{ProviderEnv, SimpleStreamOptions, ThinkingLevel},
};

fn models(env: ProviderEnv) -> Arc<Models> {
    Arc::new(Models::new(
        Arc::new(InMemoryCredentialStore::default()),
        Arc::new(EnvContext::new(
            move |name: &str| env.get(name).cloned(),
            None,
        )),
    ))
}

fn env(values: &[(&str, &str)]) -> ProviderEnv {
    values
        .iter()
        .map(|&(key, value)| (key.into(), value.into()))
        .collect()
}

#[tokio::test]
async fn resolves_anthropic_auth_token_and_api_key_precedence() {
    let providers = models(env(&[
        ("ANTHROPIC_AUTH_TOKEN", "auth-token"),
        ("ANTHROPIC_OAUTH_TOKEN", "oauth-key"),
        ("ANTHROPIC_API_KEY", "api-key"),
    ]));
    let auth = providers
        .get_auth("anthropic", AuthResolutionOverrides::default())
        .await
        .expect("resolver")
        .expect("auth");
    assert_eq!(auth.source.as_deref(), Some("ANTHROPIC_AUTH_TOKEN"));
    assert_eq!(
        auth.auth.headers["Authorization"].as_deref(),
        Some("Bearer auth-token")
    );
    assert!(auth.auth.api_key.is_none());
    let explicit = providers
        .get_auth(
            "anthropic",
            AuthResolutionOverrides {
                api_key: Some("override"),
                ..Default::default()
            },
        )
        .await
        .expect("resolver")
        .expect("auth");
    assert_eq!(explicit.auth.api_key.as_deref(), Some("override"));
    for (variables, expected) in [
        (
            env(&[
                ("ANTHROPIC_OAUTH_TOKEN", "oauth-key"),
                ("ANTHROPIC_API_KEY", "api-key"),
            ]),
            "oauth-key",
        ),
        (env(&[("ANTHROPIC_API_KEY", "api-key")]), "api-key"),
    ] {
        let auth = models(variables)
            .get_auth("anthropic", AuthResolutionOverrides::default())
            .await
            .expect("resolver")
            .expect("auth");
        assert_eq!(auth.auth.api_key.as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn merges_models_auth_and_request_headers_without_oauth_shaping() {
    let model = model(Value::Null);
    for (use_models, explicit, expected) in [
        (false, Some("gateway-token"), "gateway-token"),
        (true, None, "ctx-token"),
        (true, Some("explicit-token"), "explicit-token"),
    ] {
        let (fetch, mut options) = harness();
        options.stream.api_key = None;
        if use_models {
            options.stream.auth = Some(models(env(&[("ANTHROPIC_AUTH_TOKEN", "ctx-token")])));
        }
        if let Some(token) = explicit {
            options
                .stream
                .headers
                .insert("aUthorization".into(), Some(format!("Bearer {token}")));
        }
        let (_, result) = run(&model, context(), options).await;
        assert_eq!(wire(&result)["stopReason"], "stop");
        let request = &fetch.requests()[0];
        assert_eq!(
            request.headers["authorization"],
            format!("Bearer {expected}")
        );
        assert!(!request.headers.contains_key("x-api-key"));
        assert!(!request.headers.contains_key("x-app"));
        assert!(!request.headers.contains_key("anthropic-beta"));
        assert_eq!(request.body["system"][0]["text"], "System prompt.");
    }
}

#[tokio::test]
async fn resolves_oauth_shaped_key_and_normalizes_claude_code_names() {
    let model = model(Value::Null);
    let (fetch, mut options) = harness();
    options.stream.api_key = None;
    options.stream.auth = Some(models(env(&[("ANTHROPIC_OAUTH_TOKEN", "sk-ant-oat-test")])));
    let pairs = [
        ("todowrite", "TodoWrite"),
        ("read", "Read"),
        ("write", "Write"),
        ("edit", "Edit"),
        ("bash", "Bash"),
        ("find", "find"),
        ("customTool", "customTool"),
    ];
    let tools = pairs.iter().map(|&(name, _)| regular_tool(name)).collect();
    let mut events = vec![start("msg", &model.id, json!({}))];
    for (index, &(_, provider_name)) in pairs.iter().enumerate() {
        events.push(block(
            index,
            json!({"type":"tool_use","id":format!("tool_{index}"),"name":provider_name,"input":{}}),
        ));
        events.push(stop_block(index));
    }
    events.extend([message_delta("tool_use", json!({})), end()]);
    fetch.push(sse(events));

    let (_, result) = run(&model, context_with(vec![user("hello")], tools), options).await;
    let request = &fetch.requests()[0];
    assert_eq!(request.headers["authorization"], "Bearer sk-ant-oat-test");
    assert!(!request.headers.contains_key("x-api-key"));
    assert_eq!(request.headers["x-app"], "cli");
    assert_eq!(request.headers["user-agent"], "claude-cli/2.1.322");
    assert_eq!(
        request.headers["anthropic-beta"],
        "claude-code-20250219,oauth-2025-04-20"
    );
    assert_eq!(
        request.body["system"][0]["text"],
        "You are Claude Code, Anthropic's official CLI for Claude."
    );
    assert_eq!(request.body["system"][1]["text"], "System prompt.");
    let result = wire(&result);
    for (index, &(local, provider)) in pairs.iter().enumerate() {
        assert_eq!(request.body["tools"][index]["name"], provider);
        assert_eq!(result["content"][index]["name"], local);
    }
}

#[tokio::test]
async fn respects_default_identity_and_explicit_header_replacement_or_suppression() {
    let model = model(json!({"supportsEagerToolInputStreaming":false}));
    let transcript = context_with(vec![user("hello")], vec![regular_tool("lookup")]);
    for (override_headers, beta, agent) in [
        (vec![], Some("fine-grained-tool-streaming-2025-05-14"), None),
        (
            vec![
                ("Anthropic-Beta", Some("custom-beta")),
                ("User-Agent", Some("custom-client")),
            ],
            Some("custom-beta"),
            Some("custom-client"),
        ),
        (vec![("anthropic-beta", None)], None, None),
    ] {
        let (fetch, mut options) = harness();
        options.stream.headers.extend(
            override_headers
                .into_iter()
                .map(|(name, value)| (name.into(), value.map(str::to_owned))),
        );
        run(&model, transcript.clone(), options).await;
        let request = &fetch.requests()[0];
        assert_eq!(
            request.headers.get("anthropic-beta").map(String::as_str),
            beta
        );
        if let Some(agent) = agent {
            assert_eq!(request.headers["user-agent"], agent);
        } else {
            assert!(
                request.headers["user-agent"]
                    .starts_with(pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX)
            );
        }
    }
}

#[tokio::test]
async fn uses_copilot_bearer_vision_headers_and_adaptive_effort() {
    let (fetch, mut options) = harness();
    options.stream.session_id = Some("session".into());
    let mut model = model(json!({"forceAdaptiveThinking":true,"sendSessionAffinityHeaders":true}));
    model.provider = "github-copilot".into();
    model.reasoning = true;
    model
        .thinking_level_map
        .insert(ThinkingLevel::High, Some("max".into()));
    let transcript = context_with(
        vec![message(
            json!({"role":"user","content":[{"type":"image","mimeType":"image/png","data":"encoded"}]}),
        )],
        vec![],
    );
    let model = Arc::new(model);
    let stream = anthropic_messages::stream_simple(
        model.clone(),
        transcript.clone(),
        SimpleStreamOptions {
            stream: options.stream.clone(),
            reasoning: Some(ThinkingLevel::High),
            ..Default::default()
        },
    )
    .expect("stream");
    assert_eq!(
        wire(&stream.result().await.expect("result"))["stopReason"],
        "stop"
    );
    let request = &fetch.requests()[0];
    assert_eq!(request.headers["authorization"], "Bearer test-key");
    assert_eq!(request.headers["x-initiator"], "user");
    assert_eq!(request.headers["openai-intent"], "conversation-edits");
    assert_eq!(request.headers["copilot-vision-request"], "true");
    assert!(!request.headers.contains_key("x-api-key"));
    assert!(!request.headers.contains_key("anthropic-beta"));
    assert!(!request.headers.contains_key("x-app"));
    assert!(!request.headers.contains_key("x-session-affinity"));
    assert_eq!(request.body["thinking"]["type"], "adaptive");
    assert_eq!(request.body["output_config"]["effort"], "max");
    assert_eq!(
        request.body["messages"][0]["content"][0]["source"]["data"],
        "encoded"
    );

    options.stream.api_key = Some("sk-ant-oat-test".into());
    let (_, result) = run(&model, transcript, options).await;
    assert_eq!(wire(&result)["stopReason"], "stop");
    let request = &fetch.requests()[1];
    assert_eq!(request.headers["authorization"], "Bearer sk-ant-oat-test");
    assert!(!request.headers.contains_key("x-app"));
    assert!(!request.headers.contains_key("anthropic-beta"));
}

const FEDERATION: &[(&str, &str)] = &[
    ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_test"),
    ("ANTHROPIC_ORGANIZATION_ID", "org-test"),
    ("ANTHROPIC_IDENTITY_TOKEN_FILE", "identity.jwt"),
];

#[tokio::test]
async fn resolves_required_and_optional_federation_settings_after_keys() {
    for optional in [false, true] {
        let mut settings = env(FEDERATION);
        if optional {
            settings.extend(env(&[
                ("ANTHROPIC_WORKSPACE_ID", "workspace"),
                ("ANTHROPIC_SERVICE_ACCOUNT_ID", "sa"),
            ]));
        }
        let result = models(settings.clone())
            .get_auth("anthropic", AuthResolutionOverrides::default())
            .await
            .expect("resolver")
            .expect("federation");
        assert_eq!(
            result.source.as_deref(),
            Some("workload identity federation")
        );
        assert_eq!(result.env, Some(settings.clone()));
        assert!(result.auth.api_key.is_none());
        assert!(result.auth.headers.is_empty());

        for (name, _) in FEDERATION {
            let mut incomplete = settings.clone();
            incomplete.shift_remove(*name);
            assert!(
                models(incomplete)
                    .get_auth("anthropic", AuthResolutionOverrides::default())
                    .await
                    .expect("resolver")
                    .is_none()
            );
        }
        for (name, key) in [
            ("ANTHROPIC_AUTH_TOKEN", "auth"),
            ("ANTHROPIC_API_KEY", "api"),
        ] {
            let mut with_key = settings.clone();
            with_key.insert(name.into(), key.into());
            let auth = models(with_key)
                .get_auth("anthropic", AuthResolutionOverrides::default())
                .await
                .expect("resolver")
                .expect("key");
            assert_eq!(auth.source.as_deref(), Some(name));
            assert!(auth.env.is_none());
        }
    }
}

#[tokio::test]
async fn exchanges_and_reuses_federated_tokens_with_scoped_resources() {
    let path = tempfile::env::temp_dir().join(format!(
        "pixy-anthropic-test-{:016x}.jwt",
        rand::random::<u64>()
    ));
    std::fs::write(&path, "header.payload.signature\n").expect("write assertion");
    struct RemoveFile(std::path::PathBuf);
    impl Drop for RemoveFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = RemoveFile(path.clone());
    let mut settings = env(FEDERATION);
    settings.insert(
        "ANTHROPIC_IDENTITY_TOKEN_FILE".into(),
        path.to_string_lossy().into_owned(),
    );
    settings.extend(env(&[
        ("ANTHROPIC_WORKSPACE_ID", "workspace"),
        ("ANTHROPIC_SERVICE_ACCOUNT_ID", "sa"),
    ]));
    let auth = models(settings);
    for base_url in ["https://api.anthropic.com", "https://gateway.example.com"] {
        let (fetch, mut options) = harness();
        options.stream.api_key = None;
        options.stream.auth = Some(auth.clone());
        let mut model = model(Value::Null);
        model.base_url = base_url.into();
        fetch.push(Reply {
            status: 200,
            headers: HttpHeaders::new(),
            text: json!({"access_token":"federated-token","expires_in":3600}).to_string(),
        });
        for _ in 0..3 {
            let (_, result) = run(&model, context(), options.clone()).await;
            assert_eq!(wire(&result)["stopReason"], "stop", "{}", wire(&result));
        }
        let requests = fetch.requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].url, format!("{base_url}/v1/oauth/token"));
        assert_eq!(
            requests[0].body,
            json!({"grant_type":"urn:ietf:params:oauth:grant-type:jwt-bearer",
            "assertion":"header.payload.signature","federation_rule_id":"fdrl_test","organization_id":"org-test",
            "workspace_id":"workspace","service_account_id":"sa"})
        );
        for request in &requests[1..] {
            assert_eq!(request.url, format!("{base_url}/v1/messages?beta=true"));
            assert_eq!(request.headers["authorization"], "Bearer federated-token");
            assert_eq!(request.headers["anthropic-beta"], "oauth-2025-04-20");
        }
    }
}

#[tokio::test]
async fn skips_federation_for_explicit_auth_and_other_providers() {
    let (fetch, mut options) = harness();
    options.stream.env = env(FEDERATION);
    options
        .stream
        .headers
        .insert("authorization".into(), Some("Bearer header-token".into()));
    options.stream.api_key = None;
    let mut model = model(Value::Null);
    let (_, first) = run(&model, context(), options.clone()).await;
    assert_eq!(wire(&first)["stopReason"], "stop");
    let request = &fetch.requests()[0];
    assert!(request.url.ends_with("/v1/messages?beta=true"));
    assert_eq!(request.headers["authorization"], "Bearer header-token");
    options.stream.headers.clear();
    options.stream.api_key = Some("explicit-key".into());
    let (_, second) = run(&model, context(), options.clone()).await;
    assert_eq!(wire(&second)["stopReason"], "stop");
    assert_eq!(fetch.requests()[1].headers["x-api-key"], "explicit-key");
    assert!(!fetch.requests()[1].headers.contains_key("authorization"));
    options.stream.api_key = None;
    model.provider = "gateway".into();
    let (_, missing) = run(&model, context(), options).await;
    assert_eq!(
        wire(&missing)["errorMessage"],
        "No API key for provider: gateway"
    );
    assert_eq!(fetch.requests().len(), 2);
}
