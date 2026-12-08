use std::{fs, path::Path, sync::Arc};

use pixy_core::{
    core::{output_guard::OutputGuard, session_environment::SessionEnvironment},
    main::entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
    utils::shell::DetachedChildTracker,
};
use pixy_identity::{
    APP_EXECUTABLE, CLI_AUTH_COMMAND, CLI_AUTH_CREDENTIALS_PATH, ENV_OFFLINE, ENV_PACKAGE_DIR,
};
use tempfile::TempDir;

use crate::runtime_support::{FakeProcess, MemorySink};

pub(crate) struct Run {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

pub(crate) fn write_models(root: &Path) {
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    let models = serde_json::json!({"providers": {"mock": {
        "baseUrl": format!("http:{}127.0.0.1:1", "//"),
        "api": "openai-completions",
        "apiKey": "test-key",
        "models": [{"id": "mock-1", "name": "Mock 1", "contextWindow": 128000, "maxTokens": 4096}]
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
}

pub(crate) async fn run(root: &Path, argv: &[&str]) -> Run {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let agent = root.join("agent");
    let environment = SessionEnvironment::new(&project, root, move |name| {
        (name == "PIXY_CODING_AGENT_DIR").then(|| agent.to_string_lossy().into_owned())
    });
    let sink = Arc::new(MemorySink::default());
    let outcome = run_entry(
        EntryRequest {
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            environment,
            package_dir: root.join("package"),
        },
        EntryIo {
            output: OutputGuard::new(sink.clone()),
            process: Arc::new(FakeProcess::default()),
            detached_children: Arc::new(DetachedChildTracker::default()),
            stdin: Box::new(|| Box::pin(async { None })),
            read_line: Box::new(|| Box::pin(async { None })),
            rpc_input: Box::new(|| Box::new(tokio::io::empty())),
        },
    )
    .await;
    let EntryOutcome::Exit(code) = outcome else {
        panic!("handed to the original: {argv:?}");
    };
    Run {
        code,
        stdout: sink.stdout(),
        stderr: sink.stderr(),
    }
}

#[tokio::test]
async fn lists_installs_and_removes_local_packages() {
    let dir = TempDir::new().unwrap();
    let empty = run(dir.path(), &["list"]).await;
    assert_eq!(
        (empty.code, empty.stdout.as_str()),
        (0, "No packages installed.\n")
    );

    let package = dir.path().join("project").join("pkg");
    fs::create_dir_all(&package).unwrap();
    let missing = run(dir.path(), &["install", "./nope"]).await;
    assert_eq!(missing.code, 1);
    assert!(
        missing.stderr.contains("Path does not exist"),
        "{}",
        missing.stderr
    );

    let installed = run(dir.path(), &["install", "./pkg"]).await;
    assert_eq!(installed.code, 0, "{}", installed.stderr);
    assert!(installed.stdout.contains("Installed ./pkg"));
    let listed = run(dir.path(), &["list"]).await;
    assert!(
        listed
            .stdout
            .replace('\\', "/")
            .starts_with("User packages:\n  ../project/pkg"),
        "{}",
        listed.stdout
    );

    let removed = run(dir.path(), &["remove", "./pkg"]).await;
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    let again = run(dir.path(), &["remove", "./pkg"]).await;
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("No matching package found for ./pkg"));
}

#[tokio::test]
async fn reports_remote_package_sources_as_unsupported() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    fs::write(
        dir.path().join("agent/settings.json"),
        r#"{"packages":["npm:@foo/bar"]}"#,
    )
    .unwrap();
    for argv in [
        &["install", "npm:@foo/bar"][..],
        &["remove", "npm:@foo/bar"][..],
        &["update", "--extensions"][..],
    ] {
        let result = run(dir.path(), argv).await;
        assert_eq!(result.code, 1, "{argv:?}");
        assert!(
            result.stderr.contains("not supported yet"),
            "{argv:?}: {}",
            result.stderr
        );
    }
    let combined = run(dir.path(), &["update"]).await;
    assert_eq!(combined.code, 1);
    assert_eq!(combined.stdout, "Model catalogs refreshed\n");
}

#[tokio::test]
async fn validates_package_command_arguments() {
    let dir = TempDir::new().unwrap();
    let unknown = run(dir.path(), &["install", "x", "--bogus"]).await;
    assert_eq!(unknown.code, 1);
    assert!(
        unknown
            .stderr
            .contains("Unknown option --bogus for \"install\".")
    );
    let missing = run(dir.path(), &["install"]).await;
    assert!(missing.stderr.contains("Missing install source."));
    let unknown = run(dir.path(), &["update", "--models", "--bogus"]).await;
    assert_eq!(unknown.code, 1);
    for removed in ["--self", "--all", "--force"] {
        let result = run(dir.path(), &["update", "--models", removed]).await;
        assert_eq!(result.code, unknown.code);
        assert_eq!(result.stderr, unknown.stderr.replace("--bogus", removed));
    }
    let help = run(dir.path(), &["update", "--help"]).await;
    assert_eq!(help.code, 0);
    assert!(
        help.stdout
            .contains("Update installed packages or refresh model catalogs.")
    );
    assert!(!help.stdout.contains("--self"));
    assert!(!help.stdout.contains("--force"));
}

#[tokio::test]
async fn uses_product_update_targets_and_environment_keys_in_the_cli() {
    let dir = TempDir::new().unwrap();
    let help = run(dir.path(), &["--help"]).await;
    assert_eq!(help.code, 0);
    let update = format!("{APP_EXECUTABLE} update [source]");
    for line in [
        format!("  {update:<30} Update extensions or refresh model catalogs"),
        format!("  {ENV_PACKAGE_DIR:<32} - Override package directory (for Nix/Guix store paths)"),
        format!("  {ENV_OFFLINE:<32} - Disable startup network operations when set to 1/true/yes"),
    ] {
        assert!(help.stdout.lines().any(|actual| actual == line), "{line}");
    }
    assert!(!help.stdout.contains(pixy_identity::ENV_SELF_UPDATE_COMMAND));
    assert!(help.stdout.contains(&format!("same as {ENV_OFFLINE}=1")));

    for target in [APP_EXECUTABLE, "self"] {
        let result = run(dir.path(), &["update", target]).await;
        assert_eq!(result.code, 1);
        assert_eq!(
            result.stderr,
            format!("Error: No matching package found for {target}\n")
        );
    }
    let old_target = run(dir.path(), &["update", "pi"]).await;
    assert_eq!(old_target.code, 1);
    assert!(
        old_target
            .stderr
            .contains("No matching package found for pi")
    );
}

#[tokio::test]
async fn refreshes_model_catalogs() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    let result = run(dir.path(), &["update", "--models"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "Model catalogs refreshed\n");
}

#[tokio::test]
async fn updates_both_targets_by_default_and_rejects_conflicting_update_flags() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());

    let result = run(dir.path(), &["update"]).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "Packages are already up to date\nModel catalogs refreshed\n"
    );

    for argv in [
        ["update", "--extensions", "--models"],
        ["update", "--models", "--extensions"],
    ] {
        let result = run(dir.path(), &argv).await;
        assert_eq!(result.code, 1, "{argv:?}: {}", result.stderr);
        assert!(result.stdout.is_empty());
        assert_eq!(
            result.stderr,
            format!(
                "--models cannot be combined with --extensions\nUsage: {APP_EXECUTABLE} update [source] [--extensions|--models] [--extension <source>] [--approve|--no-approve]\n"
            )
        );
    }
}

#[tokio::test]
async fn config_validates_arguments_and_needs_the_screen() {
    let dir = TempDir::new().unwrap();
    let help = run(dir.path(), &["config", "--help"]).await;
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("Open the resource configuration TUI"));
    let bad = run(dir.path(), &["config", "--bogus"]).await;
    assert_eq!(bad.code, 1);
    assert!(
        bad.stderr
            .contains("Unknown option --bogus for \"config\".")
    );
    let screen = run(dir.path(), &["config"]).await;
    assert_eq!(screen.code, 1);
    assert!(screen.stderr.contains("does not support yet"));
}

#[tokio::test]
async fn prints_credentials_and_checks_providers() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    let key = run(dir.path(), &["auth", "print-api-key", "--provider", "mock"]).await;
    assert_eq!(
        (key.code, key.stdout.as_str()),
        (0, "test-key\n"),
        "{}",
        key.stderr
    );
    let check = run(
        dir.path(),
        &["auth", "check", "--provider", "mock", "--json"],
    )
    .await;
    assert_eq!(check.code, 0, "{}{}", check.stdout, check.stderr);
    assert!(
        check.stdout.contains("\"status\":\"ready\""),
        "{}",
        check.stdout
    );
    let missing = run(dir.path(), &["auth", "check", "--provider", "nope"]).await;
    assert_eq!((missing.code, missing.stdout.as_str()), (1, "not_ready\n"));
    let none = run(dir.path(), &["auth", "check"]).await;
    assert_eq!(none.code, 2);
    assert!(none.stderr.contains("Auth checks require --provider"));
    let help = run(dir.path(), &["auth"]).await;
    assert_eq!(help.code, 0);
    assert!(
        help.stdout
            .starts_with(&format!("Usage:\n  {CLI_AUTH_COMMAND} login"))
    );
    assert!(help.stdout.contains(CLI_AUTH_CREDENTIALS_PATH));
}

#[tokio::test]
async fn logs_out_a_stored_credential() {
    let dir = TempDir::new().unwrap();
    write_models(dir.path());
    fs::write(
        dir.path().join("agent").join("auth.json"),
        serde_json::json!({"openai": {"type": "api_key", "key": "sk-test"}}).to_string(),
    )
    .unwrap();
    let out = run(dir.path(), &["auth", "logout", "openai"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.starts_with("Removed stored API key for"),
        "{}",
        out.stdout
    );
    let again = run(dir.path(), &["auth", "logout", "openai"]).await;
    assert!(
        again.stdout.starts_with("No stored credentials for"),
        "{}",
        again.stdout
    );
    let unknown = run(dir.path(), &["auth", "logout", "zzz"]).await;
    assert_eq!(unknown.code, 1);
    let login = run(dir.path(), &["auth", "login", "openai"]).await;
    assert_eq!(login.code, 1);
}

#[tokio::test]
async fn exports_a_session_to_html() {
    let dir = TempDir::new().unwrap();
    let session = dir.path().join("s.jsonl");
    fs::write(
        &session,
        format!(
            "{}\n",
            serde_json::json!({"type":"session","version":3,"id":"abc12345-0000-4000-8000-000000000001","timestamp":"2026-01-01T00:00:00.000Z","cwd":dir.path().join("project")})
        ),
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("project")).unwrap();
    let output = dir.path().join("out.html");
    let done = run(
        dir.path(),
        &[
            "--export",
            session.to_str().unwrap(),
            output.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(done.code, 0, "{}", done.stderr);
    assert_eq!(done.stdout, format!("Exported to: {}\n", output.display()));
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("--accent: #800080;")
    );
    let missing = run(dir.path(), &["--export", "nope.jsonl"]).await;
    assert_eq!(missing.code, 1);
    assert!(missing.stderr.contains("File not found"));
}

#[tokio::test]
async fn lists_models_from_the_agent_dir_flag() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("project").join("agent")).unwrap();
    let models = serde_json::json!({"providers": {"local": {
        "baseUrl": format!("http:{}127.0.0.1:9/v1", "//"),
        "api": "openai-completions",
        "apiKey": "test",
        "models": [{"id": "agent-dir-model"}]
    }}});
    fs::write(
        dir.path().join("project").join("agent").join("models.json"),
        models.to_string(),
    )
    .unwrap();
    let result = run(
        dir.path(),
        &["--list-models", "agent-dir", "--agent-dir", "agent"],
    )
    .await;
    assert_eq!(result.stderr, "");
    assert!(
        result.stdout.contains("agent-dir-model"),
        "{}",
        result.stdout
    );
}

#[tokio::test]
async fn rejects_updating_a_package_that_is_not_installed() {
    let dir = TempDir::new().unwrap();
    let result = run(dir.path(), &["update", "--extension", "./pkg"]).await;
    assert_eq!(result.code, 1);
    assert!(
        result
            .stderr
            .contains("No matching package found for ./pkg"),
        "{}",
        result.stderr
    );

    fs::create_dir_all(dir.path().join("project").join("pkg")).unwrap();
    assert_eq!(run(dir.path(), &["install", "./pkg"]).await.code, 0);
    let updated = run(dir.path(), &["update", "--extension", "./pkg"]).await;
    assert_eq!(updated.code, 0, "{}", updated.stderr);
    assert_eq!(updated.stdout, "./pkg is already up to date\n");
}

#[cfg(unix)]
#[tokio::test]
async fn reports_a_settings_file_that_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("settings.json"), "{}").unwrap();
    fs::create_dir_all(dir.path().join("project").join("pkg")).unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(
        agent.join("settings.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();

    let result = run(dir.path(), &["install", "./pkg"]).await;
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(result.code, 1, "{}{}", result.stdout, result.stderr);
    assert!(!result.stdout.contains("Installed"), "{}", result.stdout);
    assert!(result.stderr.contains("Error:"), "{}", result.stderr);
}
