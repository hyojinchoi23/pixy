use std::{path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_core::{
    config::AppConfig,
    core::{
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, ExtensionFactoryFn,
            InlineExtension, LoadExtensionsResult, ResourceLoader, ResourceLoaderReloadOptions,
        },
        session_environment::SessionEnvironment,
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
    },
};
use tempfile::TempDir;

fn noop() -> ExtensionFactoryFn {
    Arc::new(|_| Ok(()))
}

async fn load(extension_factories: Vec<InlineExtension>) -> (TempDir, DefaultResourceLoader) {
    let dir = TempDir::new().unwrap();
    let cwd = dir.path().join("project");
    let agent_dir = dir.path().join("agent");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&agent_dir).unwrap();
    let environment = SessionEnvironment::new(&cwd, dir.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    let settings = Arc::new(Mutex::new(SettingsManager::in_memory(
        &environment,
        Settings::default(),
        SettingsManagerCreateOptions::default(),
    )));
    let mut loader = DefaultResourceLoader::new(
        &environment,
        &cwd,
        &agent_dir,
        settings,
        DefaultResourceLoaderOptions {
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            extension_factories,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    (dir, loader)
}

fn paths(result: &LoadExtensionsResult) -> Vec<PathBuf> {
    result
        .extensions
        .iter()
        .map(|extension| extension.path.clone())
        .collect()
}

#[tokio::test]
async fn displays_bare_factories_as_inline_n() {
    let (_dir, loader) = load(vec![
        InlineExtension::anonymous(noop()),
        InlineExtension::anonymous(noop()),
    ])
    .await;
    assert_eq!(
        paths(loader.get_extensions()),
        [PathBuf::from("<inline:1>"), PathBuf::from("<inline:2>")]
    );
}

#[tokio::test]
async fn displays_named_wrappers_as_inline_name() {
    let (_dir, loader) = load(vec![
        InlineExtension::named("my-provider", noop()),
        InlineExtension::named("my-commands", noop()),
    ])
    .await;
    assert_eq!(
        paths(loader.get_extensions()),
        [
            PathBuf::from("<inline:my-provider>"),
            PathBuf::from("<inline:my-commands>")
        ]
    );
}

#[tokio::test]
async fn preserves_hidden_state_for_named_factories() {
    let mut hidden = InlineExtension::named("built-in", noop());
    hidden.hidden = true;
    let (_dir, loader) = load(vec![hidden]).await;
    assert_eq!(
        paths(loader.get_extensions()),
        [PathBuf::from("<inline:built-in>")]
    );
    assert!(loader.get_extensions().extensions[0].hidden);
}

#[tokio::test]
async fn supports_mixed_bare_and_named_factories() {
    let (_dir, loader) = load(vec![
        InlineExtension::anonymous(noop()),
        InlineExtension::named("named-ext", noop()),
        InlineExtension::anonymous(noop()),
    ])
    .await;
    assert_eq!(
        paths(loader.get_extensions()),
        [
            PathBuf::from("<inline:1>"),
            PathBuf::from("<inline:named-ext>"),
            PathBuf::from("<inline:3>")
        ]
    );
}
