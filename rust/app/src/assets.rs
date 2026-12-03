use std::path::Path;
use std::path::PathBuf;

use pixy_core::{
    config::{AppConfig, PackageAssets, PackageLayout},
    core::session_environment::SessionEnvironment,
};

const MISSING_ASSETS: &str = "cannot find the package files; place the package assets next to the executable or set PI_PACKAGE_DIR to the asset directory";

fn development_package_dir(parent: &Path, debug_assertions: bool) -> Result<PathBuf, &'static str> {
    if !debug_assertions {
        return Err(MISSING_ASSETS);
    }
    parent
        .ancestors()
        .map(|ancestor| ancestor.join("packages/coding-agent"))
        .find(|dir| dir.join("package.json").is_file())
        .ok_or(MISSING_ASSETS)
}

pub fn load(environment: &SessionEnvironment) -> Result<(PathBuf, AppConfig), String> {
    let executable;
    let node_dir;
    let layout = if environment
        .env("PI_PACKAGE_DIR")
        .is_some_and(|dir| !dir.is_empty())
    {
        PackageLayout::Executable(Path::new(""))
    } else {
        executable = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|_| MISSING_ASSETS)?;
        let parent = executable.parent().ok_or(MISSING_ASSETS)?;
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
    fn searches_ancestors_only_for_debug_builds() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("packages/coding-agent");
        let binary_dir = root.path().join("rust/app/target/debug");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&binary_dir).unwrap();
        std::fs::write(source.join("package.json"), "{}").unwrap();

        assert_eq!(development_package_dir(&binary_dir, true), Ok(source));
        assert_eq!(
            development_package_dir(&binary_dir, false),
            Err(MISSING_ASSETS)
        );
    }
}
