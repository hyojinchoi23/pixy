use indexmap::IndexMap;
use pixy_ai::{
    auth::types::{AuthError, AuthErrorKind},
    types::{AssistantMessage, ProviderHeaders},
    utils::{
        diagnostics::{
            AssistantMessageDiagnostic, append_assistant_message_diagnostic,
            create_assistant_message_diagnostic, thrown_value_diagnostic_error,
        },
        headers::{headers_to_record, provider_headers_to_record},
        models_error::with_cause_detail,
        oauth_page::{oauth_error_html, oauth_success_html},
        sanitize_unicode::sanitize_surrogates,
        string_enum::{StringEnumOptions, string_enum},
        version::PIXY_AI_VERSION,
    },
};
use serde_json::json;

fn headers(entries: &[(&str, Option<&str>)]) -> ProviderHeaders {
    entries
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
        .collect()
}

#[test]
fn provider_headers_merge_case_insensitively_and_drop_null_values() {
    let first = headers(&[("Authorization", Some("a")), ("X-Keep", Some("1"))]);
    let second = headers(&[("authorization", Some("b")), ("x-keep", None)]);
    let merged = provider_headers_to_record(&[Some(&first), None, Some(&second)]).expect("merged");
    assert_eq!(
        merged,
        IndexMap::from([("authorization".to_owned(), "b".to_owned())])
    );
    assert!(provider_headers_to_record(&[None, None]).is_none());
    let cleared = headers(&[("x", None)]);
    assert!(provider_headers_to_record(&[Some(&cleared)]).is_none());
}

#[test]
fn headers_to_record_lowercases_and_joins_repeated_values() {
    let mut map = reqwest::header::HeaderMap::new();
    map.append("X-Thing", "a".parse().expect("value"));
    map.append("x-thing", "b".parse().expect("value"));
    map.insert("Content-Type", "text/plain".parse().expect("value"));
    let record = headers_to_record(&map);
    assert_eq!(record.get("x-thing").map(String::as_str), Some("a, b"));
    assert_eq!(
        record.get("content-type").map(String::as_str),
        Some("text/plain")
    );
}

#[test]
fn cause_detail_is_appended_unless_the_message_already_has_it() {
    assert_eq!(with_cause_detail("failed".into(), None), "failed");
    assert_eq!(with_cause_detail("failed".into(), Some("  ")), "failed");
    assert_eq!(
        with_cause_detail("failed".into(), Some(" why ")),
        "failed: why"
    );
    assert_eq!(
        with_cause_detail("failed: why".into(), Some("why")),
        "failed: why"
    );
    let error = AuthError::with_cause(
        AuthErrorKind::OAuth,
        "OAuth refresh failed for p1",
        std::io::Error::other("boom"),
    );
    assert_eq!(error.message, "OAuth refresh failed for p1: boom");
}

#[test]
fn sanitize_surrogates_removes_only_unpaired_halves() {
    let paired: Vec<u16> = "Hello 🙈 World".encode_utf16().collect();
    assert_eq!(sanitize_surrogates(&paired), "Hello 🙈 World");
    let mut high: Vec<u16> = "Text ".encode_utf16().collect();
    high.push(0xD83D);
    high.extend(" here".encode_utf16());
    assert_eq!(sanitize_surrogates(&high), "Text  here");
    let mut low: Vec<u16> = "a".encode_utf16().collect();
    low.push(0xDE48);
    low.extend("b".encode_utf16());
    assert_eq!(sanitize_surrogates(&low), "ab");
    let reversed = [0xDE48u16, 0xD83D, 0x61];
    assert_eq!(sanitize_surrogates(&reversed), "a");
}

#[test]
fn string_enum_builds_the_provider_safe_schema() {
    assert_eq!(
        string_enum(&["add", "sub"], StringEnumOptions::default()),
        json!({"type": "string", "enum": ["add", "sub"]})
    );
    assert_eq!(
        string_enum(
            &["add", "sub"],
            StringEnumOptions {
                description: Some("The operation".into()),
                default: Some("add".into()),
            }
        ),
        json!({"type": "string", "enum": ["add", "sub"], "description": "The operation", "default": "add"})
    );
}

#[test]
fn oauth_pages_escape_their_text() {
    let success = oauth_success_html("Signed in <b>now</b>");
    assert!(success.contains("<h1>Authentication successful</h1>"));
    assert!(success.contains("<p>Signed in &lt;b&gt;now&lt;/b&gt;</p>"));
    assert!(!success.contains("class=\"details\">"));
    let failure = oauth_error_html("Failed", Some("it's \"bad\" & worse"));
    assert!(failure.contains("<title>Authentication failed</title>"));
    assert!(failure.contains("<div class=\"details\">it&#39;s &quot;bad&quot; &amp; worse</div>"));
}

#[test]
fn diagnostics_are_appended_to_the_message_metadata() {
    let mut message: AssistantMessage = serde_json::from_value(json!({
        "role": "assistant", "content": [], "api": "x", "provider": "p", "model": "m",
        "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                  "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
        "stopReason": "stop", "timestamp": 1
    }))
    .expect("message");
    let error = std::io::Error::other("boom");
    let diagnostic = create_assistant_message_diagnostic("retry", &error, None);
    assert_eq!(diagnostic.kind, "retry");
    assert_eq!(diagnostic.error.as_ref().expect("error").message, "boom");
    append_assistant_message_diagnostic(&mut message, diagnostic.clone());
    append_assistant_message_diagnostic(&mut message, diagnostic);
    let list = message
        .metadata
        .get("diagnostics")
        .and_then(|value| value.as_array())
        .expect("list");
    assert_eq!(list.len(), 2);
    let parsed: AssistantMessageDiagnostic =
        serde_json::from_value(list[0].clone()).expect("diagnostic");
    assert_eq!(parsed.kind, "retry");
    assert_eq!(
        thrown_value_diagnostic_error("x").name.as_deref(),
        Some("ThrownValue")
    );
}

#[test]
fn package_version_is_exposed() {
    assert_eq!(PIXY_AI_VERSION, pixy_identity::APP_VERSION);
}
