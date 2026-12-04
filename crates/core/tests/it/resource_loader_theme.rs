use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_core::{
    config::AppConfig,
    core::{
        diagnostics::DiagnosticKind,
        package_manager::SharedSettingsManager,
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, ResourceLoader,
            ResourceLoaderReloadOptions,
        },
        session_environment::SessionEnvironment,
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
    },
    modes::interactive::theme::validate_theme_json,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    agent: PathBuf,
    cwd: PathBuf,
    theme_path: PathBuf,
    theme_json: Value,
    environment: SessionEnvironment,
}

impl Fx {
    fn new(true_color_environment: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let temp = dir.path().to_owned();
        let agent = temp.join("agent");
        let cwd = temp.join("project");
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let dark = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/coding-agent/src/modes/interactive/theme/dark.json");
        let mut theme_json: Value =
            serde_json::from_str(&fs::read_to_string(dark).unwrap()).unwrap();
        theme_json["name"] = json!("capability-test");
        theme_json["colors"]["userMessageBg"] = json!("#3c3544");
        let theme_path = temp.join("capability-test.json");
        fs::write(&theme_path, theme_json.to_string()).unwrap();
        let true_color_environment = true_color_environment.to_owned();
        let environment = SessionEnvironment::new(&cwd, &temp, move |name| {
            (name == pixy_identity::ENV_TRUE_COLOR).then(|| true_color_environment.clone())
        })
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
        Self {
            _dir: dir,
            agent,
            cwd,
            theme_path,
            theme_json,
            environment,
        }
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

    fn loader(&self, settings: SharedSettingsManager, validator: bool) -> DefaultResourceLoader {
        DefaultResourceLoader::new(
            &self.environment,
            &self.cwd,
            &self.agent,
            settings,
            DefaultResourceLoaderOptions {
                additional_theme_paths: vec![self.theme_path.to_string_lossy().into_owned()],
                no_extensions: true,
                no_skills: true,
                no_prompt_templates: true,
                no_context_files: true,
                theme_json_validator: validator.then_some(validate_theme_json),
                ..Default::default()
            },
        )
    }

    fn write_theme(&self) {
        fs::write(&self.theme_path, self.theme_json.to_string()).unwrap();
    }
}

async fn reload(loader: &mut DefaultResourceLoader) {
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
}

fn user_message_bg(loader: &DefaultResourceLoader) -> Option<String> {
    loader
        .get_themes()
        .themes
        .iter()
        .find(|theme| theme.name == "capability-test")
        .map(|theme| theme.bg("userMessageBg", "x").unwrap())
}

#[tokio::test]
async fn uses_the_true_setting_over_a_256_color_environment() {
    let fx = Fx::new("0");
    let mut loader = fx.loader(fx.memory(json!({"terminal": {"trueColor": true}})), false);
    reload(&mut loader).await;
    assert_eq!(
        user_message_bg(&loader).as_deref(),
        Some("\x1b[48;2;60;53;68mx\x1b[49m")
    );
}

#[tokio::test]
async fn uses_the_false_setting_over_a_truecolor_environment() {
    let fx = Fx::new("1");
    let mut loader = fx.loader(fx.memory(json!({"terminal": {"trueColor": false}})), false);
    reload(&mut loader).await;
    assert_eq!(
        user_message_bg(&loader).as_deref(),
        Some("\x1b[48;5;59mx\x1b[49m")
    );
}

#[tokio::test]
async fn returns_to_automatic_detection_after_an_explicit_setting_is_removed() {
    let fx = Fx::new("1");
    let settings_path = fx.agent.join("settings.json");
    fs::write(
        &settings_path,
        json!({"terminal": {"trueColor": false}}).to_string(),
    )
    .unwrap();
    let settings: SharedSettingsManager = Arc::new(Mutex::new(
        SettingsManager::create(
            &fx.environment,
            Some(&fx.agent),
            SettingsManagerCreateOptions {
                project_trusted: false,
            },
        )
        .unwrap(),
    ));
    let mut loader = fx.loader(settings, false);
    reload(&mut loader).await;
    assert_eq!(
        user_message_bg(&loader).as_deref(),
        Some("\x1b[48;5;59mx\x1b[49m")
    );

    fs::write(&settings_path, "{}").unwrap();
    reload(&mut loader).await;
    assert_eq!(
        user_message_bg(&loader).as_deref(),
        Some("\x1b[48;2;60;53;68mx\x1b[49m")
    );
}

#[tokio::test]
async fn applies_strict_validation_on_initial_load_and_reload() {
    let mut fx = Fx::new("1");
    let mut loader = fx.loader(fx.memory(json!({})), true);

    fx.theme_json["unsupported"] = json!(true);
    fx.write_theme();
    reload(&mut loader).await;
    let initial = loader.get_themes().diagnostics;
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].kind, DiagnosticKind::Warning);
    assert_eq!(initial[0].path.as_deref(), Some(fx.theme_path.as_path()));
    assert!(initial[0].message.contains("/unsupported"));

    fx.theme_json.as_object_mut().unwrap().remove("unsupported");
    fx.write_theme();
    reload(&mut loader).await;
    assert!(loader.get_themes().diagnostics.is_empty());
    assert!(
        loader
            .get_themes()
            .themes
            .iter()
            .any(|theme| theme.name == "capability-test")
    );

    fx.theme_json["unsupported"] = json!(true);
    fx.write_theme();
    reload(&mut loader).await;
    assert_eq!(loader.get_themes().diagnostics, initial);
}
