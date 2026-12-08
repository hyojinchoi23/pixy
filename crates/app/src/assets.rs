use std::path::Path;
use std::path::PathBuf;

use pixy_core::{
    config::{AppConfig, PackageAssets, PackageLayout},
    core::session_environment::SessionEnvironment,
};
use pixy_identity::ENV_PACKAGE_DIR;

fn missing_assets() -> String {
    format!(
        "cannot find the package files; place the package assets next to the executable or set {ENV_PACKAGE_DIR} to the asset directory"
    )
}

fn development_package_dir(parent: &Path, debug_assertions: bool) -> Result<PathBuf, String> {
    if !debug_assertions {
        return Err(missing_assets());
    }
    parent
        .ancestors()
        .map(|ancestor| ancestor.join("packages/coding-agent"))
        .find(|dir| dir.join("package.json").is_file())
        .ok_or_else(missing_assets)
}

pub fn load(environment: &SessionEnvironment) -> Result<(PathBuf, AppConfig), String> {
    let executable;
    let node_dir;
    let layout = if environment.product_env().package_dir().is_some() {
        PackageLayout::Executable(Path::new(""))
    } else {
        executable = environment
            .executable_path()
            .and_then(|path| path.canonicalize())
            .map_err(|_| missing_assets())?;
        let parent = executable.parent().ok_or_else(missing_assets)?;
        if parent.join("package.json").is_file() {
            PackageLayout::Executable(&executable)
        } else {
            node_dir = development_package_dir(parent, cfg!(debug_assertions))?;
            PackageLayout::Node(&node_dir)
        }
    };
    let assets = PackageAssets::new(layout, environment).map_err(|error| error.to_string())?;
    let package_json = std::fs::read_to_string(environment.cwd().join(assets.package_json_path()))
        .map_err(|error| format!("cannot read package.json: {error}"))?;
    let app_config = AppConfig::from_package_json(&package_json)
        .map_err(|error| format!("cannot read package.json: {error}"))?;
    Ok((environment.cwd().join(assets.package_dir()), app_config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_assets_next_to_the_injected_executable() {
        let root = tempfile::tempdir().unwrap();
        let package_dir = root.path().canonicalize().unwrap();
        let executable = package_dir.join("pixy.exe");
        std::fs::write(&executable, "").unwrap();
        std::fs::write(
            package_dir.join("package.json"),
            r#"{"name":"injected-assets"}"#,
        )
        .unwrap();
        #[cfg(unix)]
        let executable = {
            let links = package_dir.join("links");
            std::fs::create_dir(&links).unwrap();
            let link = links.join("pixy");
            std::os::unix::fs::symlink(&executable, &link).unwrap();
            link
        };

        let environment = SessionEnvironment::new(root.path(), root.path(), |_| None)
            .with_executable_path(Ok(executable));
        let (loaded_dir, config) = load(&environment).unwrap();

        assert_eq!(loaded_dir, package_dir);
        assert_eq!(config.package_name(), "injected-assets");
    }

    #[test]
    fn package_dir_override_takes_precedence_over_executable_lookup_failure() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            r#"{"name":"override-assets"}"#,
        )
        .unwrap();
        let environment = SessionEnvironment::new(root.path(), root.path(), |_| None)
            .with_executable_path(Err(std::io::Error::other("executable lookup failed")));
        assert_eq!(load(&environment).err(), Some(missing_assets()));

        let environment = environment.with_env_overrides(&[(ENV_PACKAGE_DIR, ".")]);
        let (_, config) = load(&environment).unwrap();
        assert_eq!(config.package_name(), "override-assets");
    }

    #[test]
    fn searches_ancestors_only_for_debug_builds() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("packages/coding-agent");
        let binary_dir = root.path().join("target/debug");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&binary_dir).unwrap();
        std::fs::write(source.join("package.json"), "{}").unwrap();

        assert_eq!(development_package_dir(&binary_dir, true), Ok(source));
        assert_eq!(
            development_package_dir(&binary_dir, false),
            Err(missing_assets())
        );
    }
}
