use std::{fs, path::Path, sync::Arc};

use pixy_ai::auth::types::{AuthError, AuthErrorKind};
use pixy_core::{
    core::{
        model_runtime::CatalogErrorScope, output_guard::OutputGuard,
        session_environment::SessionEnvironment, trust_manager::ProjectTrustStore,
    },
    main::console::Console,
    package_manager_cli::report_catalog_refresh_errors,
};
use pixy_identity::{APP_EXECUTABLE, CLI_AUTH_COMMAND, ENV_OFFLINE};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    management_commands::{Run, run},
    runtime_support::MemorySink,
};

struct Fixture {
    _dir: TempDir,
    root: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(root.join("agent")).unwrap();
        fs::create_dir_all(root.join("project")).unwrap();
        fs::create_dir_all(root.join("local-package")).unwrap();
        Self { _dir: dir, root }
    }

    fn agent(&self) -> std::path::PathBuf {
        self.root.join("agent")
    }

    fn project(&self) -> std::path::PathBuf {
        self.root.join("project")
    }

    fn package(&self) -> std::path::PathBuf {
        self.root.join("local-package")
    }

    fn write(&self, path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
    }

    fn project_packages(&self, packages: Value) {
        self.write(
            &self.project().join(".pixy").join("settings.json"),
            &json!({ "packages": packages }),
        );
    }

    fn trust(&self, trusted: bool) {
        let environment = SessionEnvironment::new(self.project(), &self.root, |_| None);
        ProjectTrustStore::new(&environment, &self.agent())
            .set(&self.project(), Some(trusted))
            .unwrap();
    }

    async fn run(&self, argv: &[&str]) -> Run {
        run(&self.root, argv).await
    }

    fn settings(&self, path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }
}

fn stored_package(settings: &Value) -> String {
    let packages = settings["packages"].as_array().expect("packages");
    assert_eq!(packages.len(), 1, "{settings}");
    packages[0].as_str().expect("package source").to_owned()
}

#[tokio::test]
async fn persists_global_relative_local_package_paths_relative_to_settings_json() {
    let fx = Fixture::new();
    let relative_package = fx.project().join("packages").join("local-package");
    fs::create_dir_all(&relative_package).unwrap();

    let result = fx.run(&["install", "./packages/local-package"]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    let stored = stored_package(&fx.settings(&fx.agent().join("settings.json")));
    assert_eq!(
        fs::canonicalize(fx.agent().join(stored)).unwrap(),
        fs::canonicalize(relative_package).unwrap()
    );
}

#[tokio::test]
async fn removes_local_packages_using_a_path_with_a_trailing_slash() {
    let fx = Fixture::new();
    let source = format!("{}/", fx.package().display());

    assert_eq!(fx.run(&["install", &source]).await.code, 0);
    let settings_path = fx.agent().join("settings.json");
    stored_package(&fx.settings(&settings_path));

    let removed = fx.run(&["remove", &source]).await;
    assert_eq!(removed.code, 0, "{}", removed.stderr);
    let settings = fx.settings(&settings_path);
    assert!(
        settings["packages"]
            .as_array()
            .is_none_or(|packages| packages.is_empty()),
        "{settings}"
    );
}

async fn list_shows_project_packages(fx: &Fixture, argv: &[&str]) -> bool {
    let result = fx.run(argv).await;
    assert_eq!(result.code, 0, "{}", result.stderr);
    let shown = result.stdout.contains("Project packages:");
    if shown {
        assert!(
            result.stdout.contains("npm:@project/pkg"),
            "{}",
            result.stdout
        );
        assert!(!result.stdout.contains("No packages installed."));
    } else {
        assert!(
            result.stdout.contains("No packages installed."),
            "{}",
            result.stdout
        );
    }
    shown
}

#[tokio::test]
async fn skips_untrusted_project_package_settings() {
    let fx = Fixture::new();
    fx.project_packages(json!(["npm:@project/pkg"]));
    assert!(!list_shows_project_packages(&fx, &["list"]).await);
}

#[tokio::test]
async fn uses_remembered_project_trust_for_list() {
    let fx = Fixture::new();
    fx.project_packages(json!(["npm:@project/pkg"]));
    fx.trust(true);
    assert!(list_shows_project_packages(&fx, &["list"]).await);
}

#[tokio::test]
async fn overrides_remembered_trust_for_list_with_no_approve() {
    let fx = Fixture::new();
    fx.project_packages(json!(["npm:@project/pkg"]));
    fx.trust(true);
    assert!(!list_shows_project_packages(&fx, &["list", "--no-approve"]).await);
}

#[tokio::test]
async fn approves_project_trust_for_list_with_approve() {
    let fx = Fixture::new();
    fx.project_packages(json!(["npm:@project/pkg"]));
    assert!(list_shows_project_packages(&fx, &["list", "--approve"]).await);
}

#[tokio::test]
async fn uses_default_project_trust_for_list() {
    let fx = Fixture::new();
    fx.write(
        &fx.agent().join("settings.json"),
        &json!({ "defaultProjectTrust": "always" }),
    );
    fx.project_packages(json!(["npm:@project/pkg"]));
    assert!(list_shows_project_packages(&fx, &["list"]).await);
}

#[tokio::test]
async fn uses_project_trust_extensions_for_package_commands() {
    let fx = Fixture::new();
    fx.project_packages(json!(["npm:@project/pkg"]));
    let extensions = fx.agent().join("extensions");
    fs::create_dir_all(&extensions).unwrap();
    fs::write(
        extensions.join("trust.ts"),
        "export default function(pixy: any) {\n  pixy.on(\"project_trust\", () => ({ trusted: \"yes\" }));\n}",
    )
    .unwrap();
    assert!(list_shows_project_packages(&fx, &["list"]).await);
}

#[tokio::test]
async fn lets_trust_json_override_default_project_trust() {
    let fx = Fixture::new();
    fx.write(
        &fx.agent().join("settings.json"),
        &json!({ "defaultProjectTrust": "always" }),
    );
    fx.project_packages(json!(["npm:@project/pkg"]));
    fx.trust(false);
    assert!(!list_shows_project_packages(&fx, &["list"]).await);
}

#[tokio::test]
async fn blocks_local_package_changes_when_project_is_untrusted() {
    let fx = Fixture::new();
    fx.write(
        &fx.project().join(".pixy").join("settings.json"),
        &json!({}),
    );

    let result = fx.run(&["install", "-l", "./local-package"]).await;

    assert!(
        result
            .stderr
            .contains("Project is not trusted. Use --approve to modify local package config."),
        "{}",
        result.stderr
    );
    assert_eq!(result.code, 1);
}

#[tokio::test]
async fn allows_local_package_install_to_initialize_fresh_project_settings() {
    let fx = Fixture::new();
    let package = fx.package().to_string_lossy().into_owned();

    let result = fx.run(&["install", "-l", &package]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    let config = fx.project().join(".pixy");
    let stored = stored_package(&fx.settings(&config.join("settings.json")));
    assert_eq!(
        fs::canonicalize(config.join(stored)).unwrap(),
        fs::canonicalize(fx.package()).unwrap()
    );
}

#[tokio::test]
async fn shows_install_subcommand_help() {
    let fx = Fixture::new();
    let result = fx.run(&["install", "--help"]).await;
    assert_eq!(result.code, 0);
    assert!(result.stdout.contains("Usage:"), "{}", result.stdout);
    assert!(
        result.stdout.contains("pixy install <source> [-l]"),
        "{}",
        result.stdout
    );
    assert_eq!(result.stderr, "");
}

fn console() -> (Arc<MemorySink>, Console) {
    let sink = Arc::new(MemorySink::default());
    let environment = SessionEnvironment::new("/work", "/home", |_| None);
    let console = Console::new(OutputGuard::new(sink.clone()), &environment);
    (sink, console)
}

#[test]
fn warns_about_a_stale_provider_login_during_update_models_and_keeps_the_refresh_successful() {
    let (sink, console) = console();
    let result = report_catalog_refresh_errors(
        &console,
        APP_EXECUTABLE,
        vec![(
            CatalogErrorScope::Provider("radius".to_owned()),
            AuthError::new(
                AuthErrorKind::OAuth,
                "OAuth refresh failed for radius: invalid_grant",
            ),
        )],
    );
    assert_eq!(result, Ok(()));
    let warnings = sink.stderr();
    assert!(
        warnings.contains(
            "skipped model catalog for radius: OAuth refresh failed for radius: invalid_grant"
        ),
        "{warnings}"
    );
    assert!(
        warnings.contains(&format!("{CLI_AUTH_COMMAND} login radius")),
        "{warnings}"
    );
}

#[test]
fn reports_a_global_catalog_refresh_failure_with_the_models_label() {
    let (sink, console) = console();
    let error = report_catalog_refresh_errors(
        &console,
        APP_EXECUTABLE,
        vec![(
            CatalogErrorScope::Global,
            AuthError::new(AuthErrorKind::Io, "catalog unavailable"),
        )],
    )
    .unwrap_err();
    assert_eq!(
        error,
        "Could not refresh model catalogs: models: catalog unavailable"
    );
    assert_eq!(sink.stderr(), "");
}

#[test]
fn fails_update_models_when_a_catalog_refresh_fails_for_a_reason_other_than_a_stale_login() {
    let (_sink, console) = console();
    let error = report_catalog_refresh_errors(
        &console,
        "pi",
        vec![
            (
                CatalogErrorScope::Provider("radius".to_owned()),
                AuthError::new(AuthErrorKind::OAuth, "OAuth refresh failed for radius"),
            ),
            (
                CatalogErrorScope::Provider("openrouter".to_owned()),
                AuthError::new(
                    AuthErrorKind::ModelSource,
                    "OpenRouter model list request failed: 500",
                ),
            ),
        ],
    )
    .unwrap_err();
    assert!(error.contains(
        "Could not refresh model catalogs: openrouter: OpenRouter model list request failed: 500"
    ));
    assert!(!error.contains("radius"));
}

#[tokio::test]
async fn rejects_update_models_combined_with_another_update_target() {
    let fx = Fixture::new();
    let result = fx
        .run(&["update", "--models", "--extension", "./pkg"])
        .await;
    assert_eq!(
        result.stderr.lines().next(),
        Some("--models cannot be combined with --extension")
    );
    assert_eq!(result.code, 1);
}

#[tokio::test]
async fn shows_a_friendly_error_for_unknown_install_options() {
    let fx = Fixture::new();
    let result = fx.run(&["install", "--unknown"]).await;
    assert!(
        result
            .stderr
            .contains("Unknown option --unknown for \"install\"."),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(
            "Use \"pixy --help\" or \"pixy install <source> [-l] [--approve|--no-approve]\"."
        ),
        "{}",
        result.stderr
    );
    assert_eq!(result.code, 1);
}

#[tokio::test]
async fn shows_a_friendly_error_for_missing_install_source() {
    let fx = Fixture::new();
    let result = fx.run(&["install"]).await;
    assert!(
        result.stderr.contains("Missing install source."),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("Usage: pixy install <source> [-l]"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("at "));
    assert_eq!(result.code, 1);
}

#[tokio::test]
async fn suggests_the_configured_source_when_update_input_omits_the_npm_prefix() {
    let fx = Fixture::new();
    let settings_path = fx.agent().join("settings.json");
    fx.write(&settings_path, &json!({ "packages": ["npm:pi-formatter"] }));

    let result = fx.run(&["update", "pi-formatter"]).await;

    assert!(
        result.stderr.contains("Did you mean npm:pi-formatter?"),
        "{}",
        result.stderr
    );
    assert!(!result.stdout.contains("Updated pi-formatter"));
    assert_eq!(result.code, 1);
    let settings = fx.settings(&settings_path);
    assert!(
        settings["packages"]
            .as_array()
            .unwrap()
            .contains(&json!("npm:pi-formatter"))
    );
}

#[tokio::test]
async fn does_not_report_packages_as_up_to_date_in_offline_mode() {
    let fx = Fixture::new();
    let installed = fx
        .agent()
        .join("npm")
        .join("node_modules")
        .join("fake-package");
    fx.write(
        &installed.join("package.json"),
        &json!({ "name": "fake-package", "version": "1.2.0" }),
    );
    fx.write(
        &fx.agent().join("settings.json"),
        &json!({ "packages": ["npm:fake-package"] }),
    );

    let result = run_offline(&fx.root, &["update", "--extensions"]).await;

    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .contains("Skipped package updates (offline mode)"),
        "{}",
        result.stdout
    );
    assert!(!result.stdout.contains("up to date"));
}

async fn run_offline(root: &Path, argv: &[&str]) -> Run {
    use pixy_core::{
        main::entry::{EntryIo, EntryOutcome, EntryRequest, run_entry},
        utils::shell::DetachedChildTracker,
    };

    let agent = root.join("agent");
    let environment = SessionEnvironment::new(root.join("project"), root, move |name| match name {
        "PIXY_CODING_AGENT_DIR" => Some(agent.to_string_lossy().into_owned()),
        ENV_OFFLINE => Some("1".to_owned()),
        _ => None,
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
            process: Arc::new(crate::runtime_support::FakeProcess::default()),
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
