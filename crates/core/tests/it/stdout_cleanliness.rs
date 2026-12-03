use std::fs;

use tempfile::TempDir;

use crate::management_commands::run;

#[tokio::test]
async fn prints_plain_help_to_stdout_when_stdout_is_redirected() {
    let dir = TempDir::new().unwrap();
    let project_config = dir.path().join("project").join(".pixy");
    fs::create_dir_all(&project_config).unwrap();
    fs::create_dir_all(dir.path().join("agent")).unwrap();
    fs::write(
        project_config.join("settings.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "packages": ["npm:fake-package"],
            "npmCommand": ["node", "fake-npm.mjs"],
        }))
        .unwrap(),
    )
    .unwrap();

    let result = run(dir.path(), &["--help"]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(result.stdout.contains("Usage:"), "{}", result.stdout);
    assert!(!result.stderr.contains("Usage:"), "{}", result.stderr);
    assert!(!result.stderr.contains("changed 1 package in 471ms"));
    assert!(!result.stderr.contains("found 0 vulnerabilities"));
}
