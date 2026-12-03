use std::{fs, path::Path};

use pixy_core::{
    config::{InstallMethod, InstallRuntime, Installation, detect_install_method, get_agent_dir},
    core::session_environment::SessionEnvironment,
};
use tempfile::TempDir;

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

#[test]
fn self_update_uses_the_inferred_npm_prefix_for_a_global_package() {
    let root = TempDir::new().unwrap();
    let package = root
        .path()
        .join("lib")
        .join("node_modules")
        .join("@scope")
        .join("old");
    fs::create_dir_all(&package).unwrap();
    let environment = SessionEnvironment::new(root.path(), root.path(), |_| None);
    let method = detect_install_method(
        &package.join("dist"),
        Path::new("node"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Npm);
    let installed = Installation {
        method,
        package_dir: &package,
        entrypoint: None,
        environment: &environment,
    };
    let updated = pixy_core::config::SelfUpdatePackageTarget {
        package_name: "@scope/new",
        install_spec: "@scope/new@1.2.3",
    };
    let result = installed
        .get_self_update_command(
            "@scope/old",
            updated,
            None,
            &mut |command, args| {
                assert_eq!(command, "npm");
                assert_eq!(args, ["root", "-g"]);
                Ok(None)
            },
            |_| true,
        )
        .unwrap()
        .unwrap();
    let prefix = root.path().to_str().unwrap();
    assert_eq!(result.install.command, "npm");
    assert_eq!(
        result.install.args,
        [
            "--prefix",
            prefix,
            "install",
            "-g",
            "--ignore-scripts",
            "--min-release-age=0",
            "@scope/new@1.2.3"
        ]
    );
    assert_eq!(
        result.uninstall.unwrap().args,
        ["--prefix", prefix, "uninstall", "-g", "@scope/old"]
    );
}
