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
async fn reports_auth_status_with_credentials_only_when_ready() {
    let dir = TempDir::new().unwrap();
    stored(&dir, r#"{"openai":{"type":"api_key","key":"test-key"}}"#);

    let ready = check(
        &dir,
        &["--provider", "openai", "--credentials", "--no-refresh"],
    )
    .await;
    assert_eq!(ready.code, 0);
    assert_eq!(ready.stderr, "");
    assert_eq!(
        ready.stdout,
        "{\"status\":\"ready\",\"provider\":\"openai\",\"authType\":\"api_key\",\"credentials\":\"test-key\"}\n"
    );

    let missing = run(
        dir.path(),
        &[
            "auth",
            "check",
            "--provider",
            "not-installed",
            "--credentials",
            "--no-refresh",
        ],
    )
    .await;
    assert_eq!(missing.code, 1);
    assert_eq!(missing.stdout, "not_ready\n");
    assert_eq!(missing.stderr, "");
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

mod direct {
    use std::sync::atomic::Ordering;

    use pixy_core::cli::{
        args::parse_args,
        auth_check::{
            AuthCheckStatus, check_provider_auth, create_auth_check_model_runtime,
            get_provider_credential,
        },
        auth_command::{AuthCommand, AuthCommandKind, parse_auth_command},
    };
    use tempfile::TempDir;

    use crate::{
        credential_print::{api_key, args, create_runtime, oauth, replace_codex_refresh},
        support::storage,
    };

    #[tokio::test]
    async fn reads_credentials_without_refreshing_oauth_when_requested() {
        let api = create_runtime(vec![("openai", api_key("test-key"))], true).await;
        assert_eq!(
            get_provider_credential("openai", &api.runtime, &api.credentials, false)
                .await
                .as_deref(),
            Some("test-key")
        );

        let mut fixture =
            create_runtime(vec![("openai-codex", oauth("old-token", 0.0))], true).await;
        let refreshed = replace_codex_refresh(&mut fixture.runtime, "fresh-token");

        assert_eq!(
            get_provider_credential(
                "openai-codex",
                &fixture.runtime,
                &fixture.credentials,
                false
            )
            .await
            .as_deref(),
            Some("old-token")
        );
        assert_eq!(refreshed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn refreshes_oauth_by_default() {
        let mut fixture =
            create_runtime(vec![("openai-codex", oauth("old-token", 0.0))], true).await;
        let refreshed = replace_codex_refresh(&mut fixture.runtime, "fresh-token");

        let result = check_provider_auth(
            &parse_args(&args(&["--provider", "openai-codex"])),
            &fixture.runtime,
            true,
        )
        .await
        .unwrap();
        assert_eq!(result.status, AuthCheckStatus::Ready);
        assert_eq!(refreshed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn accepts_optional_json_output_credential_output_and_no_refresh() {
        assert_eq!(
            parse_auth_command(&args(&["auth", "check", "--provider", "openai"]), "pi"),
            Ok(Some(AuthCommand {
                kind: AuthCommandKind::Check,
                args: args(&["--provider", "openai"]),
                json: false,
                credentials: false,
                no_refresh: false,
                min_expiry_ms: None,
            }))
        );
        assert_eq!(
            parse_auth_command(
                &args(&[
                    "auth",
                    "check",
                    "--json",
                    "--credentials",
                    "--no-refresh",
                    "--provider",
                    "openai"
                ]),
                "pi"
            ),
            Ok(Some(AuthCommand {
                kind: AuthCommandKind::Check,
                args: args(&["--provider", "openai"]),
                json: true,
                credentials: true,
                no_refresh: true,
                min_expiry_ms: None,
            }))
        );
    }

    #[tokio::test]
    async fn creates_an_auth_check_runtime_without_catalog_storage() {
        let dir = TempDir::new().unwrap();
        let environment = pixy_core::core::session_environment::SessionEnvironment::new(
            dir.path(),
            dir.path(),
            |_| None,
        );
        let runtime = create_auth_check_model_runtime(&environment, storage([]))
            .await
            .unwrap();
        assert!(runtime.get_provider("openai").is_some());
    }
}
