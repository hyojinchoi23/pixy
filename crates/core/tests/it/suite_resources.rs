use std::{fs, path::Path, sync::Arc};

use parking_lot::Mutex;
use pixy_ai::types::ThinkingLevel;
#[cfg(unix)]
use pixy_core::core::session_manager::SessionManager;
use pixy_core::{
    cli::args::{FlagValue, parse_args},
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        diagnostics::DiagnosticKind,
        package_manager::{DefaultPackageManager, PackageManagerOptions, SharedSettingsManager},
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
            ResourceLoaderReloadOptions,
        },
        session_environment::SessionEnvironment,
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
    },
};
use pixy_identity::EXTENSION_PACKAGE_MANIFEST;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::session_support::{HarnessOptions, create_harness};

struct Fx {
    _dir: TempDir,
    temp: std::path::PathBuf,
    agent: std::path::PathBuf,
    cwd: std::path::PathBuf,
    environment: SessionEnvironment,
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let temp = dir.path().to_owned();
        let agent = temp.join("agent");
        let cwd = temp.join("project");
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let environment = SessionEnvironment::new(&cwd, &temp, |_| None)
            .with_app_config(AppConfig::from_package_json("{}").unwrap());
        Self {
            _dir: dir,
            temp,
            agent,
            cwd,
            environment,
        }
    }

    fn write(&self, path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn memory(&self, settings: Value) -> SharedSettingsManager {
        let Value::Object(map) = settings else {
            panic!("settings must be an object");
        };
        Arc::new(Mutex::new(SettingsManager::in_memory(
            &self.environment,
            Settings::from_iter(map),
            SettingsManagerCreateOptions::default(),
        )))
    }

    fn files(&self) -> SharedSettingsManager {
        Arc::new(Mutex::new(
            SettingsManager::create(
                &self.environment,
                Some(&self.agent),
                SettingsManagerCreateOptions {
                    project_trusted: true,
                },
            )
            .unwrap(),
        ))
    }
}

fn package_with_skill(fx: &Fx, name: &str, description: &str) -> std::path::PathBuf {
    let package = fx.temp.join(format!("fake-package-{name}"));
    fx.write(
        &package.join("package.json"),
        &json!({"name": format!("fake-pkg-{name}"), "version": "1.0.0", (EXTENSION_PACKAGE_MANIFEST): {"skills": [format!("skills/{name}")]}}).to_string(),
    );
    fx.write(
        &package.join("skills").join(name).join("SKILL.md"),
        &format!("---\nname: {name}\ndescription: {description}\n---\nPackage skill content"),
    );
    package
}

fn skill_at(root: &Path, name: &str, description: &str, content: &str) -> std::path::PathBuf {
    let path = root.join("skills").join(name).join("SKILL.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        format!("---\nname: {name}\ndescription: {description}\n---\n{content}"),
    )
    .unwrap();
    path
}

async fn loaded(fx: &Fx) -> DefaultResourceLoader {
    let mut loader = DefaultResourceLoader::new(
        &fx.environment,
        &fx.cwd,
        &fx.agent,
        fx.files(),
        DefaultResourceLoaderOptions::default(),
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    loader
}

fn user_settings_with_package(fx: &Fx, package: &Path) {
    fx.write(
        &fx.agent.join("settings.json"),
        &json!({"packages": [package.to_string_lossy()]}).to_string(),
    );
}

#[tokio::test]
async fn user_auto_discovered_skill_overrides_a_package_skill_with_the_same_name() {
    let fx = Fx::new();
    let package = package_with_skill(&fx, "web-fetch", "Package web-fetch skill");
    let user = skill_at(
        &fx.agent,
        "web-fetch",
        "User web-fetch override",
        "User skill content",
    );
    user_settings_with_package(&fx, &package);

    let loader = loaded(&fx).await;
    let skills = loader.get_skills().skills;
    let skill = skills.iter().find(|s| s.name == "web-fetch").unwrap();
    assert_eq!(skill.file_path, user);
    assert_eq!(skill.description, "User web-fetch override");
}

#[tokio::test]
async fn project_auto_discovered_skill_overrides_a_package_skill_with_the_same_name() {
    let fx = Fx::new();
    let package = package_with_skill(&fx, "web-fetch", "Package web-fetch skill");
    let project = skill_at(
        &fx.cwd.join(CONFIG_DIR_NAME),
        "web-fetch",
        "Project web-fetch override",
        "Project skill content",
    );
    user_settings_with_package(&fx, &package);

    let loader = loaded(&fx).await;
    let skills = loader.get_skills().skills;
    let skill = skills.iter().find(|s| s.name == "web-fetch").unwrap();
    assert_eq!(skill.file_path, project);
    assert_eq!(skill.description, "Project web-fetch override");
}

#[tokio::test]
async fn project_skill_overrides_user_skill_which_overrides_package_skill() {
    let fx = Fx::new();
    let package = package_with_skill(&fx, "web-fetch", "Package web-fetch skill");
    skill_at(
        &fx.agent,
        "web-fetch",
        "User web-fetch override",
        "User skill content",
    );
    let project = skill_at(
        &fx.cwd.join(CONFIG_DIR_NAME),
        "web-fetch",
        "Project web-fetch override",
        "Project skill content",
    );
    user_settings_with_package(&fx, &package);

    let loader = loaded(&fx).await;
    let skills = loader.get_skills().skills;
    let skill = skills.iter().find(|s| s.name == "web-fetch").unwrap();
    assert_eq!(skill.file_path, project);
    assert_eq!(skill.description, "Project web-fetch override");
}

#[tokio::test]
async fn collision_diagnostics_report_the_package_skill_as_loser_when_the_user_skill_wins() {
    let fx = Fx::new();
    let package = package_with_skill(&fx, "web-fetch", "Package web-fetch skill");
    skill_at(
        &fx.agent,
        "web-fetch",
        "User web-fetch override",
        "User skill content",
    );
    user_settings_with_package(&fx, &package);

    let loader = loaded(&fx).await;
    let diagnostics = loader.get_skills().diagnostics;
    let collision = diagnostics
        .iter()
        .find(|d| {
            d.kind == DiagnosticKind::Collision
                && d.collision.as_ref().is_some_and(|c| c.name == "web-fetch")
        })
        .unwrap();
    assert!(
        collision
            .collision
            .as_ref()
            .unwrap()
            .loser_path
            .to_string_lossy()
            .contains("fake-package")
    );
}

fn initial_settings() -> Settings {
    let Value::Object(map) = json!({
        "defaultThinkingLevel": "high",
        "images": {"autoResize": false},
        "compaction": {"enabled": false}
    }) else {
        unreachable!()
    };
    map
}

#[test]
fn in_memory_settings_survive_a_direct_reload() {
    let fx = Fx::new();
    let mut manager = SettingsManager::in_memory(
        &fx.environment,
        initial_settings(),
        SettingsManagerCreateOptions::default(),
    );
    manager.reload();

    assert_eq!(
        manager.get_default_thinking_level(),
        Some(ThinkingLevel::High)
    );
    assert!(!manager.get_image_auto_resize());
    assert!(!manager.get_compaction_enabled());
    assert_eq!(
        Value::Object(manager.get_global_settings()),
        json!({
            "defaultThinkingLevel": "high",
            "images": {"autoResize": false},
            "compaction": {"enabled": false}
        })
    );
}

#[tokio::test]
async fn in_memory_settings_survive_a_default_resource_loader_reload() {
    let fx = Fx::new();
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &fx.environment,
        initial_settings(),
        SettingsManagerCreateOptions::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &fx.environment,
        &fx.temp,
        &fx.agent,
        settings.clone(),
        DefaultResourceLoaderOptions {
            no_extensions: true,
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            no_context_files: true,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();

    let manager = settings.lock();
    assert_eq!(
        manager.get_default_thinking_level(),
        Some(ThinkingLevel::High)
    );
    assert!(!manager.get_image_auto_resize());
    assert!(!manager.get_compaction_enabled());
}

#[test]
fn in_memory_settings_survive_an_unrelated_setter_and_reload() {
    let fx = Fx::new();
    let Value::Object(initial) = json!({
        "images": {"autoResize": false},
        "compaction": {"enabled": false}
    }) else {
        unreachable!()
    };
    let mut manager = SettingsManager::in_memory(
        &fx.environment,
        initial,
        SettingsManagerCreateOptions::default(),
    );
    manager.set_theme("dark");
    manager.reload();

    assert_eq!(manager.get_theme(), Some("dark"));
    assert!(!manager.get_image_auto_resize());
    assert!(!manager.get_compaction_enabled());
    assert_eq!(
        Value::Object(manager.get_global_settings()),
        json!({
            "images": {"autoResize": false},
            "compaction": {"enabled": false},
            "theme": "dark"
        })
    );
}

#[test]
fn project_provider_retry_settings_merge_with_global_ones() {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("settings.json"),
        &json!({"retry": {"provider": {"timeoutMs": 30000, "maxRetryDelayMs": 45000}}}).to_string(),
    );
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        &json!({"retry": {"provider": {"maxRetries": 2}}}).to_string(),
    );
    let manager = SettingsManager::create(
        &fx.environment,
        Some(&fx.agent),
        SettingsManagerCreateOptions {
            project_trusted: true,
        },
    )
    .unwrap();

    let retry = manager.get_provider_retry_settings();
    assert_eq!(retry.timeout_ms, Some(30000.0));
    assert_eq!(retry.max_retries, Some(2.0));
    assert_eq!(retry.max_retry_delay_ms, 45000.0);
}

#[tokio::test]
async fn malformed_package_resource_fields_are_ignored_without_dropping_valid_fields() {
    let fx = Fx::new();
    let package = fx.agent.join("npm/node_modules/bad-package");
    let skill = package.join("skills/bad/SKILL.md");
    let prompt = package.join("prompts/valid.md");
    fx.write(&skill, "---\nname: bad\ndescription: Must not load\n---\n");
    fx.write(&prompt, "Valid prompt\n");
    fx.write(
        &package.join("package.json"),
        &json!({
            "name": "bad-package",
            "version": "1.0.0",
            (EXTENSION_PACKAGE_MANIFEST): {"skills": "./skills", "prompts": ["./prompts"]}
        })
        .to_string(),
    );
    let manager = DefaultPackageManager::new(PackageManagerOptions {
        environment: fx.environment.clone(),
        cwd: fx.temp.clone(),
        agent_dir: fx.agent.clone(),
        settings_manager: fx.memory(json!({"packages": ["npm:bad-package"]})),
        builtin_extensions: Vec::new(),
    });

    let resources = manager.resolve().unwrap();
    assert!(
        !resources
            .skills
            .iter()
            .any(|resource| resource.path == skill)
    );
    assert!(
        resources
            .prompts
            .iter()
            .any(|resource| resource.path == prompt)
    );
}

#[tokio::test]
async fn a_prompt_after_the_end_of_options_delimiter_is_passed_through_to_the_session() {
    for prompt in [
        "- summarize the following points for me",
        "--answer my question briefly",
    ] {
        let parsed = parse_args(&["-ne", "--no-session", "-p", "--", prompt]);
        assert_eq!(parsed.messages, [prompt]);
        assert!(parsed.unknown_flags.is_empty());
        assert!(parsed.diagnostics.is_empty());

        let harness = create_harness(HarnessOptions::default()).await;
        harness.set_responses(vec![crate::suite_support::reply("ok")]);
        crate::suite_support::prompt(&harness, &parsed.messages[0]).await;
        let users: Vec<String> = harness
            .session
            .messages()
            .iter()
            .filter(|message| crate::session_support::role_of(message) == "user")
            .map(crate::session_support::message_text)
            .collect();
        assert_eq!(users, [prompt]);
    }
}

#[test]
fn the_end_of_options_delimiter_stops_option_parsing_but_keeps_file_arguments() {
    let parsed = parse_args(&[
        "--unknown-flag",
        "value",
        "--",
        "--provider",
        "openai",
        "-c",
        "@prompt.md",
    ]);

    assert!(matches!(
        parsed.unknown_flags.get("unknown-flag"),
        Some(FlagValue::String(value)) if value == "value"
    ));
    assert_eq!(parsed.provider, None);
    assert!(!parsed.continue_session);
    assert_eq!(parsed.messages, ["--provider", "openai", "-c"]);
    assert_eq!(parsed.file_args, ["prompt.md"]);
    assert!(parsed.diagnostics.is_empty());
}

#[cfg(unix)]
fn write_session(dir: &Path, id: &str, cwd: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join(format!("{id}.jsonl")),
        format!(
            "{}\n",
            json!({"type": "session", "version": 3, "id": id, "timestamp": "2026-08-03T00:00:00.000Z", "cwd": cwd})
        ),
    )
    .unwrap();
}

#[cfg(unix)]
fn discovery_environment(fx: &Fx) -> SessionEnvironment {
    let agent = fx.agent.to_string_lossy().into_owned();
    let name = fx.environment.app_config().env_agent_dir().to_owned();
    SessionEnvironment::new(&fx.cwd, &fx.temp, move |key| {
        (key == name).then(|| agent.clone())
    })
    .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

#[cfg(unix)]
#[tokio::test]
async fn sessions_are_discovered_through_a_directory_link_with_the_alias_path_kept() {
    let fx = Fx::new();
    let environment = discovery_environment(&fx);
    let sessions_dir = fx.agent.join("sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    let target = fx.temp.join("linked-sessions");
    write_session(&target, "linked", &fx.cwd);
    let alias = sessions_dir.join("--linked--");
    std::os::unix::fs::symlink(&target, &alias).unwrap();

    let sessions = SessionManager::list_all(&environment, None, None, None)
        .await
        .unwrap();

    assert_eq!(
        sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["linked"]
    );
    assert_eq!(sessions[0].path, alias.join("linked.jsonl"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_broken_directory_link_does_not_hide_valid_sessions() {
    let fx = Fx::new();
    let environment = discovery_environment(&fx);
    let sessions_dir = fx.agent.join("sessions");
    write_session(&sessions_dir.join("--regular--"), "regular", &fx.cwd);
    let target = fx.temp.join("removed-sessions");
    fs::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink(&target, sessions_dir.join("--broken--")).unwrap();
    fs::remove_dir_all(&target).unwrap();

    let sessions = SessionManager::list_all(&environment, None, None, None)
        .await
        .unwrap();

    assert_eq!(
        sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["regular"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn links_to_files_are_ignored_during_session_discovery() {
    let fx = Fx::new();
    let environment = discovery_environment(&fx);
    let sessions_dir = fx.agent.join("sessions");
    write_session(&sessions_dir.join("--regular--"), "regular", &fx.cwd);
    let file = fx.temp.join("not-a-directory");
    fs::write(&file, "").unwrap();
    std::os::unix::fs::symlink(&file, sessions_dir.join("--file--")).unwrap();

    let sessions = SessionManager::list_all(&environment, None, None, None)
        .await
        .unwrap();

    assert_eq!(
        sessions.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["regular"]
    );
}
