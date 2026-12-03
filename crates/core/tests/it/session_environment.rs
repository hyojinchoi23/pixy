use std::fs;

use pixy_core::{
    cli::agent_dir_arg::apply_agent_dir_arg,
    config::{
        APP_NAME, AppConfig, CONFIG_DIR_NAME, ENV_AGENT_DIR, ENV_SESSION_DIR, get_agent_dir,
        get_models_path,
    },
    core::{session_environment::SessionEnvironment, settings_manager::SettingsManager},
    main::{AppMode, StartupMode, resolve_startup_mode},
};
use tempfile::TempDir;

#[test]
fn two_sessions_use_their_own_paths_environment_settings_and_terminals() {
    let dirs = TempDir::new().unwrap();
    let mut first =
        SessionEnvironment::new(dirs.path().join("a"), dirs.path().join("home-a"), |key| {
            (key == "VISUAL").then(|| "vi".to_owned())
        })
        .with_tty(true, true);
    let second =
        SessionEnvironment::new(dirs.path().join("b"), dirs.path().join("home-b"), |key| {
            (key == "EDITOR").then(|| "emacs".to_owned())
        })
        .with_tty(true, false);

    apply_agent_dir_arg(&["--agent-dir", "agent-a"], &mut first).unwrap();
    assert_eq!(get_agent_dir(&first).unwrap(), first.cwd().join("agent-a"));
    assert_eq!(
        get_agent_dir(&second).unwrap(),
        second.home_dir().join(".pixy").join("agent")
    );
    assert_eq!(second.env(ENV_AGENT_DIR), None);
    assert_eq!(
        get_models_path(&first).unwrap(),
        first.cwd().join("agent-a").join("models.json")
    );
    assert_eq!(
        resolve_startup_mode(&["hello"], &first).unwrap(),
        StartupMode::Run(AppMode::Interactive)
    );
    assert_eq!(
        resolve_startup_mode(&["hello"], &second).unwrap(),
        StartupMode::Run(AppMode::Print)
    );

    let mut first_settings = SettingsManager::create(&first, None, Default::default()).unwrap();
    let mut second_settings = SettingsManager::create(&second, None, Default::default()).unwrap();
    first_settings
        .set_project_packages(vec!["npm:first".into()])
        .unwrap();
    second_settings
        .set_project_packages(vec!["npm:second".into()])
        .unwrap();
    first_settings.set_theme("light");
    second_settings.set_theme("dark");
    first_settings.reload();
    second_settings.reload();

    assert_eq!(first_settings.get_theme(), Some("light"));
    assert_eq!(second_settings.get_theme(), Some("dark"));
    assert_eq!(first_settings.get_external_editor_command(), "vi");
    assert_eq!(second_settings.get_external_editor_command(), "emacs");
    assert_eq!(
        first_settings.get_packages(),
        [serde_json::json!("npm:first")]
    );
    assert_eq!(
        second_settings.get_packages(),
        [serde_json::json!("npm:second")]
    );
    assert!(first.cwd().join(".pixy").join("settings.json").is_file());
    assert!(second.cwd().join(".pixy").join("settings.json").is_file());
}

#[test]
fn pixy_uses_pi_config_name_title_directory_and_environment_prefix() {
    let built_in = AppConfig::default();
    let manifest =
        AppConfig::from_package_json(r#"{"piConfig":{"name":"pixy","configDir":".pixy"}}"#)
            .unwrap();
    for config in [built_in, manifest] {
        assert_eq!(config.app_name(), APP_NAME);
        assert_eq!(config.app_title(), "pixy");
        assert_eq!(config.config_dir_name(), CONFIG_DIR_NAME);
        assert_eq!(config.env_agent_dir(), ENV_AGENT_DIR);
        assert_eq!(config.env_session_dir(), ENV_SESSION_DIR);
    }
}

#[test]
fn malformed_settings_are_never_overwritten() {
    let dirs = TempDir::new().unwrap();
    let environment = SessionEnvironment::new(dirs.path(), dirs.path(), |_| None);
    let path = dirs.path().join("settings.json");
    let mut settings =
        SettingsManager::create(&environment, Some(dirs.path()), Default::default()).unwrap();

    fs::write(&path, "{ invalid json").unwrap();
    settings.set_theme("dark");
    assert_eq!(settings.get_theme(), Some("dark"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{ invalid json");
    let errors = settings.drain_errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].path.as_deref(), Some(path.as_path()));

    fs::write(&path, r#"{"futureKey":[1]}"#).unwrap();
    settings.set_shell_command_prefix(Some("prefix"));
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        saved,
        serde_json::json!({"futureKey": [1], "theme": "dark", "shellCommandPrefix": "prefix"})
    );
}

#[test]
fn lists_the_whole_snapshot_with_the_agent_dir_override_applied() {
    let environment = SessionEnvironment::new("/work", "/home", |_| None)
        .with_env_snapshot([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("PI_CODING_AGENT_DIR".to_owned(), "/old".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "test-key".to_owned()),
        ])
        .with_agent_dir("/agent");
    let mut vars = environment.env_snapshot().unwrap();
    vars.sort();
    let agent_dir_name = environment.app_config().env_agent_dir().to_owned();
    let mut expected = vec![
        ("GITHUB_TOKEN".to_owned(), "test-key".to_owned()),
        ("PATH".to_owned(), "/bin".to_owned()),
        (agent_dir_name.clone(), "/agent".to_owned()),
    ];
    if agent_dir_name != "PI_CODING_AGENT_DIR" {
        expected.push(("PI_CODING_AGENT_DIR".to_owned(), "/old".to_owned()));
    }
    expected.sort();
    assert_eq!(vars, expected);
    assert!(
        SessionEnvironment::new("/work", "/home", |_| None)
            .env_snapshot()
            .is_none()
    );
}
