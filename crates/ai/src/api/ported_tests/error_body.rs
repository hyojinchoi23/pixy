use crate::utils::error_body::{
    MAX_PROVIDER_ERROR_BODY_CHARS, ProviderFailure, truncate_error_text,
};

fn failure(message: &str, status: u16, body: &str) -> ProviderFailure {
    ProviderFailure {
        message: message.to_owned(),
        status: Some(status),
        headers: None,
        body: body.to_owned(),
        retryable_shape: false,
    }
}

const WAF: &str = r#"{"error":"blocked by gateway WAF"}"#;

#[test]
fn surfaces_status_and_body_without_a_prefix() {
    let formatted = failure("403 status code (no body)", 403, WAF).format(None);
    assert!(formatted.contains("403"));
    assert!(formatted.contains("blocked by gateway WAF"));
    assert_ne!(formatted, "403 status code (no body)");
}

#[test]
fn applies_a_provider_prefix_with_status_and_body() {
    assert_eq!(
        failure("403 status code (no body)", 403, WAF).format(Some("OpenAI API error")),
        format!("OpenAI API error (403): {WAF}")
    );
}

#[test]
fn preserves_the_message_with_prefix_status_when_it_already_carries_the_body() {
    let body = r#"{"error":{"message":"Permission denied"}}"#;
    assert_eq!(
        failure(body, 403, body).format(Some("OpenAI API error")),
        format!("OpenAI API error (403): {body}")
    );
}

#[test]
fn returns_the_bare_message_for_a_non_error_value() {
    assert_eq!(
        ProviderFailure::plain(r#"{"reason":"boom"}"#).format(None),
        r#"{"reason":"boom"}"#
    );
}

#[test]
fn truncates_the_body_at_the_cap() {
    let long_body = "x".repeat(MAX_PROVIDER_ERROR_BODY_CHARS + 50);
    let formatted = failure("failed", 500, &long_body).format(None);
    assert!(formatted.contains("... [truncated 50 chars]"));
    assert!(formatted.len() < long_body.len());
}

#[test]
fn sets_message_carries_body_when_the_message_already_contains_the_extracted_body() {
    let formatted = failure("500: upstream exploded", 500, "upstream exploded").format(None);
    assert_eq!(formatted, "500: upstream exploded");
}

#[test]
fn keeps_an_excerpt_that_does_not_hold_the_whole_body_alive() {
    let body = "<html>".repeat(1_000_000);
    let kept = truncate_error_text(&body, MAX_PROVIDER_ERROR_BODY_CHARS);
    assert!(kept.starts_with("<html><html>"));
    assert!(kept.ends_with(&format!(
        "[truncated {} chars]",
        6_000_000 - MAX_PROVIDER_ERROR_BODY_CHARS
    )));
    assert!(kept.len() < 5_000);
}
