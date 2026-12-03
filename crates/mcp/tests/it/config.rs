use pixy_mcp::config::{
    McpServerConfigOptions, McpServerConfigResult, is_mcp_server_override,
    validate_mcp_server_config,
};
use serde_json::{Value, json};

fn validate(name: &str, raw: &Value) -> McpServerConfigResult {
    validate_mcp_server_config(name, raw, &McpServerConfigOptions::default())
}

fn error_of(result: &McpServerConfigResult) -> String {
    match result {
        McpServerConfigResult::Invalid { error } => error.clone(),
        _ => String::new(),
    }
}

fn kind_of(result: &McpServerConfigResult) -> &'static str {
    match result {
        McpServerConfigResult::Stdio { .. } => "stdio",
        McpServerConfigResult::Http { .. } => "http",
        McpServerConfigResult::Invalid { .. } => "invalid",
    }
}

fn config_json(result: &McpServerConfigResult) -> Value {
    match result {
        McpServerConfigResult::Stdio { config } => serde_json::to_value(config).expect("config"),
        McpServerConfigResult::Http { config } => serde_json::to_value(config).expect("config"),
        McpServerConfigResult::Invalid { error } => panic!("invalid: {error}"),
    }
}

#[test]
fn accepts_stdio_and_http_entries_and_keeps_them_as_given() {
    let stdio = json!({"command": "npx", "args": ["-y", "server"], "env": {"A": "1"}, "cwd": "sub", "enabled": false});
    let result = validate("files", &stdio);
    assert_eq!(kind_of(&result), "stdio");
    assert_eq!(config_json(&result), stdio);
    assert_eq!(
        kind_of(&validate(
            "files",
            &json!({"type": "stdio", "command": "x"})
        )),
        "stdio"
    );

    let http = json!({
        "url": "https://example.com/mcp",
        "headers": {"Authorization": "Bearer token"},
        "oauth": {"clientId": "id", "callbackPort": 8080, "scope": "read"},
        "timeout": 30,
        "description": "Docs",
        "protocol": "2026-07-28",
    });
    let result = validate("docs", &http);
    assert_eq!(kind_of(&result), "http");
    assert_eq!(config_json(&result), http);
    for kind in ["http", "streamable-http"] {
        let entry = json!({"type": kind, "url": "http://localhost:3000/mcp"});
        assert_eq!(kind_of(&validate("docs", &entry)), "http");
    }
}

#[test]
fn picks_the_transport_from_type_url_and_command() {
    assert_eq!(
        kind_of(&validate(
            "s",
            &json!({"url": "https://a.example", "command": "x"})
        )),
        "http"
    );
    assert_eq!(
        kind_of(&validate(
            "s",
            &json!({"type": "stdio", "url": "https://a.example", "command": "x"})
        )),
        "stdio"
    );
    assert_eq!(
        error_of(&validate("s", &json!({"type": "http", "command": "x"}))),
        "server \"s\" needs either \"command\" (stdio) or \"url\" (streamable HTTP)"
    );
    assert_eq!(
        error_of(&validate(
            "s",
            &json!({"type": "sse", "url": "https://a.example/sse"})
        )),
        "server \"s\": legacy SSE transport is not supported; use the streamable HTTP URL"
    );
}

#[test]
fn reports_invalid_names_and_fields() {
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "bad name",
            json!({"command": "x"}),
            "invalid server name \"bad name\" (use letters, digits, \"_\" and \"-\")",
        ),
        ("s", json!("npx"), "server \"s\" must be an object"),
        ("s", json!([]), "server \"s\" must be an object"),
        (
            "s",
            json!({"command": "x", "enabled": "yes"}),
            "server \"s\": enabled must be a boolean",
        ),
        (
            "s",
            json!({"command": "x", "description": 1}),
            "server \"s\": description must be a string",
        ),
        (
            "s",
            json!({"command": "x", "timeout": 0}),
            "server \"s\": timeout must be a positive number of seconds",
        ),
        (
            "s",
            json!({"command": "x", "protocol": "legacy"}),
            "server \"s\": protocol must be \"auto\" or \"2026-07-28\"",
        ),
        (
            "s",
            json!({"command": "x", "args": "a b"}),
            "server \"s\": args must be an array of strings",
        ),
        (
            "s",
            json!({"command": "x", "env": {"A": 1}}),
            "server \"s\": env must map names to strings",
        ),
        (
            "s",
            json!({"command": "x", "cwd": 1}),
            "server \"s\": cwd must be a string",
        ),
        (
            "s",
            json!({"url": "file:///x"}),
            "server \"s\": url must be an http or https URL",
        ),
        (
            "s",
            json!({"url": "not a url"}),
            "server \"s\": url must be an http or https URL",
        ),
        (
            "s",
            json!({"url": "https://a.example", "headers": {"A": 1}}),
            "server \"s\": headers must map names to strings",
        ),
        (
            "s",
            json!({}),
            "server \"s\" needs either \"command\" (stdio) or \"url\" (streamable HTTP)",
        ),
    ];
    for (name, raw, error) in cases {
        assert_eq!(error_of(&validate(name, &raw)), error, "{raw}");
    }
}

#[test]
fn checks_oauth_settings() {
    let oauth = |settings: Value| {
        error_of(&validate(
            "s",
            &json!({"url": "https://a.example", "oauth": settings}),
        ))
    };
    assert_eq!(oauth(json!("x")), "server \"s\": oauth must be an object");
    assert_eq!(
        oauth(json!({"clientId": 1})),
        "server \"s\": oauth.clientId must be a string"
    );
    assert_eq!(
        oauth(json!({"clientSecret": 1})),
        "server \"s\": oauth.clientSecret must be a string"
    );
    assert_eq!(
        oauth(json!({"callbackPort": 70000})),
        "server \"s\": oauth.callbackPort must be a port number"
    );
    for url in [
        "https://localhost/callback",
        "http://example.com/callback",
        "http://localhost/callback?x=1",
    ] {
        assert!(
            oauth(json!({"callbackUrl": url})).contains("oauth.callbackUrl must be an http URI"),
            "{url}"
        );
    }
    assert_eq!(
        oauth(json!({"callbackUrl": "http://[::1]:8080/cb", "callbackPort": 8080})),
        ""
    );
    assert_eq!(
        oauth(json!({"callbackUrl": "http://localhost:8080/cb", "callbackPort": 9090})),
        "server \"s\": oauth.callbackUrl and oauth.callbackPort name different ports"
    );
    assert_eq!(
        oauth(json!({"scope": 1})),
        "server \"s\": oauth.scope must be a string"
    );
    assert_eq!(
        oauth(json!({"clientName": " "})),
        "server \"s\": oauth.clientName must be a non-empty string"
    );
    assert_eq!(
        oauth(json!({"clientRegistration": "x"})),
        "server \"s\": oauth.clientRegistration must be \"auto\", \"dcr\", or \"cimd\""
    );
    assert_eq!(
        oauth(json!({"clientRegistration": "dcr", "clientName": "app"})),
        ""
    );
    assert!(
        oauth(json!({"authServerMetadataUrl": "http://auth.example/.well-known/x"}))
            .contains("oauth.authServerMetadataUrl must be an https URL")
    );
    assert_eq!(
        oauth(json!({"authServerMetadataUrl": "http://127.0.0.1/.well-known/x"})),
        ""
    );
}

#[test]
fn allows_cimd_only_with_the_applications_check_of_the_callback() {
    let entry = |oauth: Value| json!({"url": "https://a.example", "oauth": oauth});
    assert_eq!(
        error_of(&validate(
            "s",
            &entry(json!({"clientRegistration": "cimd"}))
        )),
        "server \"s\": oauth.clientRegistration \"cimd\" is not supported: there are no Client ID Metadata Documents"
    );
    let checked = std::sync::Mutex::new(Vec::<Option<String>>::new());
    let check = |callback_url: Option<&str>| {
        checked
            .lock()
            .expect("checked")
            .push(callback_url.map(str::to_owned));
        callback_url
            .filter(|url| url.ends_with("/other"))
            .map(|_| "the documents do not list it".to_owned())
    };
    let options = McpServerConfigOptions {
        check_metadata_document_callback: Some(&check),
    };
    let validate_with = |raw: Value| validate_mcp_server_config("s", &raw, &options);
    assert_eq!(
        kind_of(&validate_with(entry(json!({"clientRegistration": "cimd"})))),
        "http"
    );
    assert_eq!(
        error_of(&validate_with(entry(
            json!({"clientRegistration": "cimd", "callbackUrl": "http://localhost/other"})
        ))),
        "server \"s\": the documents do not list it"
    );
    assert_eq!(
        *checked.lock().expect("checked"),
        vec![None, Some("http://localhost/other".to_owned())]
    );
    assert_eq!(
        error_of(&validate_with(entry(
            json!({"clientRegistration": "cimd", "clientId": "id"})
        ))),
        "server \"s\": oauth.clientRegistration \"cimd\" cannot be combined with oauth.clientId or oauth.clientName"
    );
}

fn validate_app_config(name: &str, raw: &Value) -> String {
    let result = validate(name, raw);
    let (kind, extra) = match &result {
        McpServerConfigResult::Invalid { error } => return error.clone(),
        McpServerConfigResult::Stdio { config } => ("stdio", &config.extra),
        McpServerConfigResult::Http { config } => ("http", &config.extra),
    };
    let shared = extra.get("shared");
    if shared.is_some_and(|shared| !shared.is_boolean()) {
        return format!("server \"{name}\": shared must be a boolean");
    }
    if kind == "http" && extra.contains_key("runOn") {
        return format!("server \"{name}\": runOn is for stdio");
    }
    format!(
        "{kind} shared={}",
        shared.map_or_else(|| "undefined".to_owned(), Value::to_string)
    )
}

#[test]
fn keeps_unknown_fields_for_the_caller_after_the_shared_fields_are_valid() {
    assert_eq!(
        validate_app_config(
            "s",
            &json!({"command": "x", "shared": true, "runOn": "host"})
        ),
        "stdio shared=true"
    );
    assert_eq!(
        validate_app_config("s", &json!({"url": "https://a.example", "runOn": "host"})),
        "server \"s\": runOn is for stdio"
    );
    assert_eq!(
        validate_app_config("s", &json!({"command": "x", "shared": 1})),
        "server \"s\": shared must be a boolean"
    );
    assert_eq!(
        validate_app_config("s", &json!({"command": "x", "shared": 1, "enabled": "no"})),
        "server \"s\": enabled must be a boolean"
    );
}

#[test]
fn is_true_for_entries_without_command_url_or_type() {
    let entry = |value: Value| value.as_object().cloned().expect("object");
    assert!(is_mcp_server_override(&entry(json!({"enabled": false}))));
    assert!(is_mcp_server_override(&entry(json!({}))));
    assert!(!is_mcp_server_override(&entry(json!({"command": "x"}))));
    assert!(!is_mcp_server_override(&entry(
        json!({"url": "https://a.example"})
    )));
    assert!(!is_mcp_server_override(&entry(
        json!({"type": "stdio", "enabled": false})
    )));
}
