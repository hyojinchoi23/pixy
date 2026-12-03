use std::fs;

use tempfile::TempDir;

use crate::management_commands::{Run, run, write_models};

fn setup(credentials: serde_json::Value) -> TempDir {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    fs::write(
        dir.path().join("agent").join("auth.json"),
        credentials.to_string(),
    )
    .unwrap();
    dir
}

fn stored(dir: &TempDir) -> serde_json::Value {
    let text = fs::read_to_string(dir.path().join("agent").join("auth.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn oauth() -> serde_json::Value {
    serde_json::json!({"type": "oauth", "access": "access", "refresh": "refresh", "expires": 4_102_444_800_000_i64})
}

async fn logout(dir: &TempDir, args: &[&str]) -> Run {
    let mut argv = vec!["auth", "logout"];
    argv.extend(args);
    run(dir.path(), &argv).await
}

#[tokio::test]
async fn requires_exactly_one_provider() {
    let dir = setup(serde_json::json!({}));
    for args in [&[][..], &["--api-key"][..], &["radius", "extra"][..]] {
        let result = logout(&dir, args).await;
        assert_eq!(result.code, 1);
        assert_eq!(result.stderr, "Usage: pixy auth logout <provider>\n");
    }
}

#[tokio::test]
async fn removes_a_stored_account_login() {
    let dir = setup(serde_json::json!({"radius": oauth()}));
    let result = logout(&dir, &["radius"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "Logged out of Radius.\n");
    assert!(stored(&dir).get("radius").is_none());
}

#[tokio::test]
async fn removes_a_stored_api_key_by_provider_name_and_keeps_other_credentials() {
    let dir = setup(
        serde_json::json!({"openai": {"type": "api_key", "key": "sk-test"}, "radius": oauth()}),
    );
    let result = logout(&dir, &["OpenAI"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "Removed stored API key for OpenAI. Environment variables and models.json config are unchanged.\n"
    );
    let remaining = stored(&dir);
    assert!(remaining.get("openai").is_none());
    assert_eq!(remaining["radius"]["type"], "oauth");
}

#[tokio::test]
async fn succeeds_when_nothing_is_stored_so_it_can_be_repeated() {
    let dir = setup(serde_json::json!({}));
    let result = logout(&dir, &["radius"]).await;
    assert_eq!(result.code, 0);
    assert_eq!(
        result.stdout,
        "No stored credentials for Radius. Environment variables and models.json config are unchanged.\n"
    );
}

#[tokio::test]
async fn removes_credentials_of_providers_that_are_not_loaded_matched_by_id() {
    let dir = setup(serde_json::json!({"extension-provider": oauth()}));
    let result = logout(&dir, &["extension-provider"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "Logged out of extension-provider.\n");
    assert!(stored(&dir).get("extension-provider").is_none());
}

#[tokio::test]
async fn rejects_an_unknown_provider_and_lists_the_stored_credentials() {
    let dir = setup(serde_json::json!({"radius": oauth()}));
    let result = logout(&dir, &["nope"]).await;
    assert_eq!(result.code, 1);
    assert_eq!(
        result.stderr,
        "Unknown provider \"nope\".\nStored credentials: radius\n"
    );
}
