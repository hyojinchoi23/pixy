use std::{fs, path::Path};

use pixy_core::{
    config::{AppConfig, PackageAssets, PackageLayout, find_node_package_dir, get_agent_dir},
    core::session_environment::SessionEnvironment,
};
use pixy_identity::{APP_FALLBACK_CONFIG_DIR, APP_PACKAGE_CONFIG, ENV_PACKAGE_DIR};
use tempfile::TempDir;

#[test]
fn package_config_dir_falls_back_for_absolute_paths_and_parent_components() {
    let absolute = if cfg!(windows) {
        r"C:\config"
    } else {
        "/config"
    };
    for invalid in [absolute, "../outside", "nested/../outside"] {
        let package = serde_json::json!({ APP_PACKAGE_CONFIG: { "configDir": invalid } });
        let config = AppConfig::from_package_json(&package.to_string()).unwrap();
        assert_eq!(
            config.config_dir_name(),
            APP_FALLBACK_CONFIG_DIR,
            "{invalid}"
        );
    }

    let package = serde_json::json!({ APP_PACKAGE_CONFIG: { "configDir": "settings/..local" } });
    let config = AppConfig::from_package_json(&package.to_string()).unwrap();
    assert_eq!(config.config_dir_name(), "settings/..local");
}

#[test]
fn package_assets_resolve_only_the_product_package_dir_override() {
    let home = TempDir::new().unwrap();
    let executable = home.path().join("bin").join("cli");
    let layout = PackageLayout::Executable(&executable);
    let legacy = environment(home.path()).with_env_overrides(&[("PI_PACKAGE_DIR", "~/legacy")]);
    let assets = PackageAssets::new(layout, &legacy).unwrap();
    assert_eq!(assets.package_dir(), home.path().join("bin"));

    let overridden = legacy.with_env_overrides(&[(ENV_PACKAGE_DIR, "~/assets")]);
    let assets = PackageAssets::new(layout, &overridden).unwrap();
    assert_eq!(assets.package_dir(), home.path().join("assets"));
}

#[test]
fn relative_agent_dir_is_looked_up_on_each_call() {
    let current = std::sync::Arc::new(std::sync::Mutex::new(String::from("~/first/../agent")));
    let source = current.clone();
    let home = TempDir::new().unwrap();
    let environment = SessionEnvironment::new(home.path(), home.path(), move |key| {
        (key == "PIXY_CODING_AGENT_DIR").then(|| source.lock().unwrap().clone())
    });
    assert_eq!(
        get_agent_dir(&environment).unwrap(),
        home.path().join("agent")
    );
    *current.lock().unwrap() = "relative".to_owned();
    assert_eq!(get_agent_dir(&environment).unwrap(), Path::new("relative"));
}

fn environment(root: &Path) -> SessionEnvironment {
    SessionEnvironment::new(root, root, |_| None)
}

#[test]
fn skips_binary_metadata_copied_into_dist() {
    let temp = TempDir::new().unwrap();
    let dist = temp.path().join("dist");
    let bundle = dist.join("bundle");
    fs::create_dir_all(&bundle).unwrap();
    fs::write(temp.path().join("package.json"), "{}").unwrap();
    fs::write(dist.join("package.json"), "{}").unwrap();

    assert_eq!(find_node_package_dir(&bundle), temp.path());
}
