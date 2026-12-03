use std::fs;

use tempfile::TempDir;

use crate::management_commands::{Run, run};

fn agent_dir(dir: &TempDir) -> std::path::PathBuf {
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    agent
}

async fn check(dir: &TempDir, args: &[&str]) -> Run {
    let mut argv = vec!["auth", "check", "--json"];
    argv.extend(args);
    run(dir.path(), &argv).await
}

fn stored(dir: &TempDir, text: &str) {
    fs::write(agent_dir(dir).join("auth.json"), text).unwrap();
}

#[tokio::test]
async fn reports_a_configured_provider_as_ready() {
    let dir = TempDir::new().unwrap();
    stored(&dir, r#"{"openai":{"type":"api_key","key":"test-key"}}"#);
    let result = check(&dir, &["--provider", "openai"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "{\"status\":\"ready\",\"provider\":\"openai\",\"authType\":\"api_key\"}\n"
    );
}

#[tokio::test]
async fn resolves_the_provider_from_model() {
    let dir = TempDir::new().unwrap();
    stored(&dir, r#"{"openai":{"type":"api_key","key":"test-key"}}"#);
    let by_model = check(&dir, &["--model", "openai/gpt-5.5"]).await;
    assert_eq!(by_model.code, 0, "{}{}", by_model.stdout, by_model.stderr);
    assert_eq!(
        by_model.stdout,
        "{\"status\":\"ready\",\"provider\":\"openai\",\"authType\":\"api_key\"}\n"
    );
    let both = check(&dir, &["--provider", "openai", "--model", "gpt-5.5"]).await;
    assert!(
        both.stdout.contains("\"status\":\"ready\""),
        "{}",
        both.stdout
    );
}

#[tokio::test]
async fn reports_an_unknown_provider_as_not_ready() {
    let dir = TempDir::new().unwrap();
    let result = check(&dir, &["--provider", "not-installed"]).await;
    assert_eq!(result.code, 1);
    assert_eq!(
        result.stdout,
        "{\"status\":\"not_ready\",\"provider\":\"not-installed\",\"reason\":\"provider_not_found\"}\n"
    );
}

#[tokio::test]
async fn does_not_treat_an_unresolved_stored_environment_reference_as_configured() {
    let dir = TempDir::new().unwrap();
    stored(
        &dir,
        r#"{"openai":{"type":"api_key","key":"$MISSING_AUTH_CHECK_KEY"}}"#,
    );
    let result = check(&dir, &["--provider", "openai", "--no-refresh"]).await;
    assert_eq!(result.code, 1);
    assert_eq!(
        result.stdout,
        "{\"status\":\"not_ready\",\"provider\":\"openai\",\"reason\":\"credentials_not_configured\"}\n"
    );
}

#[tokio::test]
async fn reports_malformed_auth_state_as_invalid() {
    let dir = TempDir::new().unwrap();
    stored(&dir, "{invalid-json");
    let result = check(&dir, &["--provider", "openai", "--no-refresh"]).await;
    assert_eq!(result.code, 2);
    assert_eq!(
        result.stdout,
        "{\"status\":\"invalid\",\"provider\":\"openai\",\"reason\":\"invalid_state\"}\n"
    );
}

#[tokio::test]
async fn does_not_create_an_auth_file_when_it_does_not_refresh() {
    let dir = TempDir::new().unwrap();
    let result = check(&dir, &["--provider", "openai", "--no-refresh"]).await;
    assert_eq!(result.code, 1);
    assert!(
        result.stdout.contains("credentials_not_configured"),
        "{}",
        result.stdout
    );
    assert!(!dir.path().join("agent").join("auth.json").exists());
}
