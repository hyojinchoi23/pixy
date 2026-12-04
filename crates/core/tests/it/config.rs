use std::{
    fs, io,
    path::{Path, PathBuf},
};

use pixy_core::{
    config::{
        AppConfig, InstallChange, InstallMethod, InstallRuntime, Installation, PackageAssets,
        PackageLayout, SelfUpdateCommand, SelfUpdatePackageTarget, detect_install_change,
        detect_install_method, find_node_package_dir, get_agent_dir,
        get_configured_self_update_argv, make_configured_self_update_command,
    },
    core::session_environment::SessionEnvironment,
};
use pixy_identity::{
    APP_FALLBACK_CONFIG_DIR, APP_PACKAGE_CONFIG, ENV_PACKAGE_DIR, ENV_SELF_UPDATE_COMMAND,
};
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

const PACKAGE: &str = "@earendil-works/pi-coding-agent";
const OLD_PACKAGE: &str = "@mariozechner/pi-coding-agent";

fn environment(root: &Path) -> SessionEnvironment {
    SessionEnvironment::new(root, root, |_| None)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn no_output(_: &str, _: &[String]) -> io::Result<Option<String>> {
    Ok(None)
}

fn target(
    package_name: &'static str,
    install_spec: &'static str,
) -> SelfUpdatePackageTarget<'static> {
    SelfUpdatePackageTarget {
        package_name,
        install_spec,
    }
}

fn npm_prefix_install(template: &str) -> (TempDir, PathBuf, PathBuf) {
    let temp = tempfile::Builder::new().prefix(template).tempdir().unwrap();
    let prefix = temp.path().to_path_buf();
    let package = prefix
        .join("lib")
        .join("node_modules")
        .join("@earendil-works")
        .join("pi-coding-agent");
    fs::create_dir_all(&package).unwrap();
    (temp, prefix, package)
}

type ReadCommand<'a> = dyn FnMut(&str, &[String]) -> io::Result<Option<String>> + 'a;

fn update_command(
    installation: Installation<'_>,
    installed: &str,
    target: SelfUpdatePackageTarget<'_>,
    npm_command: Option<&[String]>,
    read: &mut ReadCommand<'_>,
    writable: bool,
) -> Option<SelfUpdateCommand> {
    installation
        .get_self_update_command(installed, target, npm_command, read, |_| writable)
        .unwrap()
}

fn assert_command(
    command: &SelfUpdateCommand,
    install: (&str, &[&str]),
    uninstall: Option<(&str, &[&str])>,
    display: &str,
) {
    assert_eq!(command.install.command, install.0);
    assert_eq!(command.install.args, strings(install.1));
    assert_eq!(
        command.install.display,
        format!("{} {}", install.0, install.1.join(" "))
    );
    match (&command.uninstall, uninstall) {
        (Some(step), Some((name, args))) => {
            assert_eq!(step.command, name);
            assert_eq!(step.args, strings(args));
            assert_eq!(step.display, format!("{name} {}", args.join(" ")));
        }
        (None, None) => {}
        (found, expected) => panic!("uninstall step mismatch: {found:?} vs {expected:?}"),
    }
    assert_eq!(command.display, display);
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

#[test]
fn detects_pnpm_from_windows_pnpm_install_paths() {
    let module = Path::new(
        "C:\\Users\\Admin\\Documents\\pnpm-repository\\global\\5\\.pnpm\\@earendil-works+pi-coding-agent@0.67.68\\node_modules\\@earendil-works\\pi-coding-agent\\dist\\cli.js",
    );
    let method = detect_install_method(module, Path::new("node"), InstallRuntime::Other);
    assert_eq!(method, InstallMethod::Pnpm);

    let temp = TempDir::new().unwrap();
    let environment = environment(temp.path());
    let instruction = Installation {
        method,
        package_dir: module,
        entrypoint: None,
        environment: &environment,
    }
    .get_update_instruction(PACKAGE, &mut no_output, |_| true)
    .unwrap();
    let bin_dir = if cfg!(windows) {
        " --config.global-bin-dir=C:\\Users\\Admin\\Documents\\pnpm-repository"
    } else {
        ""
    };
    assert_eq!(
        instruction,
        format!(
            "Run: pnpm install -g --ignore-scripts --config.minimumReleaseAge=0{bin_dir} {PACKAGE}"
        )
    );
}

#[test]
fn does_not_self_update_unknown_wrapper_installs() {
    let temp = TempDir::new().unwrap();
    let environment = environment(temp.path());
    let method = detect_install_method(
        Path::new("/usr/local/bin"),
        Path::new("/usr/local/bin/node"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Unknown);
    let installation = Installation {
        method,
        package_dir: temp.path(),
        entrypoint: None,
        environment: &environment,
    };

    assert!(
        installation
            .get_self_update_command(PACKAGE, PACKAGE.into(), None, &mut no_output, |_| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        installation
            .get_update_instruction(PACKAGE, &mut no_output, |_| true)
            .unwrap(),
        format!(
            "Update {PACKAGE} using the package manager, wrapper, or source checkout that provides this installation."
        )
    );
}

#[test]
fn does_not_name_pnpm_for_unmanaged_installs_under_pnpm_home() {
    let temp = TempDir::new().unwrap();
    let package = temp
        .path()
        .join(".local/share/pnpm/global-nub/5/node_modules/@earendil-works/pi-coding-agent");
    fs::create_dir_all(&package).unwrap();
    let environment = environment(temp.path());
    let method = detect_install_method(
        &package.join("dist"),
        &package.join("dist").join("cli.js"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Pnpm);
    let installation = Installation {
        method,
        package_dir: &package,
        entrypoint: Some(&package.join("dist").join("cli.js")),
        environment: &environment,
    };

    assert!(
        installation
            .get_self_update_command(PACKAGE, PACKAGE.into(), None, &mut no_output, |_| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        installation
            .get_self_update_unavailable_instruction(
                PACKAGE,
                PACKAGE.into(),
                None,
                &mut no_output,
                |_| true
            )
            .unwrap(),
        format!(
            "Update {PACKAGE} using the package manager, wrapper, or source checkout that provides this installation."
        )
    );
}

fn npm_update(
    package: &Path,
    environment: &SessionEnvironment,
    installed: &str,
    spec: SelfUpdatePackageTarget<'_>,
    npm_command: Option<&[String]>,
) -> Option<SelfUpdateCommand> {
    update_command(
        Installation {
            method: InstallMethod::Npm,
            package_dir: package,
            entrypoint: Some(&package.join("dist").join("cli.js")),
            environment,
        },
        installed,
        spec,
        npm_command,
        &mut no_output,
        true,
    )
}

#[test]
fn self_updates_npm_installs_from_custom_prefixes() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);
    let method = detect_install_method(
        &package.join("dist"),
        &package.join("dist").join("cli.js"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Npm);

    let command = npm_update(&package, &environment, PACKAGE, PACKAGE.into(), None).unwrap();

    let prefix = prefix.to_str().unwrap();
    assert_command(
        &command,
        (
            "npm",
            &[
                "--prefix",
                prefix,
                "install",
                "-g",
                "--ignore-scripts",
                "--min-release-age=0",
                PACKAGE,
            ],
        ),
        None,
        &format!("npm --prefix {prefix} install -g --ignore-scripts --min-release-age=0 {PACKAGE}"),
    );
}

#[test]
fn self_updates_exact_npm_versions_without_uninstalling_the_current_package() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);
    let spec = "@earendil-works/pi-coding-agent@1.2.3";

    let command = npm_update(&package, &environment, PACKAGE, target(PACKAGE, spec), None).unwrap();

    let prefix = prefix.to_str().unwrap();
    assert_command(
        &command,
        (
            "npm",
            &[
                "--prefix",
                prefix,
                "install",
                "-g",
                "--ignore-scripts",
                "--min-release-age=0",
                spec,
            ],
        ),
        None,
        &format!("npm --prefix {prefix} install -g --ignore-scripts --min-release-age=0 {spec}"),
    );
}

#[test]
fn self_updates_renamed_packages_from_the_current_install_prefix() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);

    let command = npm_update(
        &package,
        &environment,
        OLD_PACKAGE,
        target("@new-scope/pi", "@new-scope/pi"),
        None,
    )
    .unwrap();

    let prefix = prefix.to_str().unwrap();
    assert_command(
        &command,
        (
            "npm",
            &[
                "--prefix",
                prefix,
                "install",
                "-g",
                "--ignore-scripts",
                "--min-release-age=0",
                "@new-scope/pi",
            ],
        ),
        Some(("npm", &["--prefix", prefix, "uninstall", "-g", OLD_PACKAGE])),
        &format!(
            "npm --prefix {prefix} uninstall -g {OLD_PACKAGE} && npm --prefix {prefix} install -g --ignore-scripts --min-release-age=0 @new-scope/pi"
        ),
    );
}

#[test]
fn self_update_respects_configured_npm_command() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);
    let prefix_text = prefix.to_str().unwrap().to_owned();
    let configured = strings(&["npm", "--prefix", &prefix_text]);
    let mut read = |command: &str, args: &[String]| -> io::Result<Option<String>> {
        assert_eq!(command, "npm");
        assert_eq!(args, strings(&["--prefix", &prefix_text, "root", "-g"]));
        Ok(Some(
            prefix
                .join("lib")
                .join("node_modules")
                .to_string_lossy()
                .into_owned(),
        ))
    };

    let command = update_command(
        Installation {
            method: InstallMethod::Npm,
            package_dir: &package,
            entrypoint: Some(&package.join("dist").join("cli.js")),
            environment: &environment,
        },
        PACKAGE,
        PACKAGE.into(),
        Some(&configured),
        &mut read,
        true,
    )
    .unwrap();

    assert_command(
        &command,
        (
            "npm",
            &[
                "--prefix",
                &prefix_text,
                "install",
                "-g",
                "--ignore-scripts",
                "--min-release-age=0",
                PACKAGE,
            ],
        ),
        None,
        &format!(
            "npm --prefix {prefix_text} install -g --ignore-scripts --min-release-age=0 {PACKAGE}"
        ),
    );
}

#[test]
fn self_update_treats_empty_npm_command_as_unset() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);

    let command = npm_update(&package, &environment, PACKAGE, PACKAGE.into(), Some(&[])).unwrap();

    assert_eq!(
        command.install.args,
        strings(&[
            "--prefix",
            prefix.to_str().unwrap(),
            "install",
            "-g",
            "--ignore-scripts",
            "--min-release-age=0",
            PACKAGE
        ])
    );
}

#[test]
fn quotes_npm_self_update_display_paths() {
    let (_temp, prefix, package) = npm_prefix_install("pi prefix ");
    let environment = environment(&prefix);

    let command = npm_update(&package, &environment, PACKAGE, PACKAGE.into(), None).unwrap();

    assert_eq!(
        command.display,
        format!(
            "npm --prefix \"{}\" install -g --ignore-scripts --min-release-age=0 {PACKAGE}",
            prefix.display()
        )
    );
}

#[test]
fn does_not_infer_windows_npm_custom_prefixes_from_package_paths() {
    let package = "C:\\Users\\Admin\\npm prefix\\node_modules\\@earendil-works\\pi-coding-agent";
    let module = format!("{package}\\dist");
    let method =
        detect_install_method(Path::new(&module), Path::new("node"), InstallRuntime::Other);
    assert_eq!(method, InstallMethod::Npm);
    let temp = TempDir::new().unwrap();
    let environment = environment(temp.path());

    let instruction = Installation {
        method,
        package_dir: Path::new(package),
        entrypoint: None,
        environment: &environment,
    }
    .get_update_instruction(PACKAGE, &mut no_output, |_| true)
    .unwrap();

    assert_eq!(
        instruction,
        format!("Run: npm install -g --ignore-scripts --min-release-age=0 {PACKAGE}")
    );
}

fn bun_global_install() -> (TempDir, PathBuf, PathBuf, PathBuf) {
    let temp = tempfile::Builder::new()
        .prefix("pi-bun-")
        .tempdir()
        .unwrap();
    let prefix = temp.path().join(".bun");
    let bin = prefix.join("bin");
    let package = prefix.join("install/global/node_modules/@earendil-works/pi-coding-agent");
    fs::create_dir_all(&package).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let home = temp.path().to_path_buf();
    (temp, home, bin, package)
}

fn bun_update(installed: &str, spec: SelfUpdatePackageTarget<'_>) -> SelfUpdateCommand {
    let (_temp, home, bin, package) = bun_global_install();
    let environment = environment(&home);
    let method = detect_install_method(
        &package.join("dist"),
        &package.join("dist").join("cli.js"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Bun);
    let bin_text = bin.to_string_lossy().into_owned();
    let mut read = move |command: &str, args: &[String]| -> io::Result<Option<String>> {
        Ok((command == "bun" && args == strings(&["pm", "bin", "-g"])).then(|| bin_text.clone()))
    };
    update_command(
        Installation {
            method,
            package_dir: &package,
            entrypoint: Some(&package.join("dist").join("cli.js")),
            environment: &environment,
        },
        installed,
        spec,
        None,
        &mut read,
        true,
    )
    .unwrap()
}

#[test]
fn self_updates_bun_global_installs_from_bun_pm_bin() {
    let command = bun_update(PACKAGE, PACKAGE.into());

    assert_command(
        &command,
        (
            "bun",
            &[
                "install",
                "-g",
                "--ignore-scripts",
                "--minimum-release-age=0",
                PACKAGE,
            ],
        ),
        None,
        &format!("bun install -g --ignore-scripts --minimum-release-age=0 {PACKAGE}"),
    );
}

#[test]
fn self_updates_renamed_bun_global_installs_by_removing_the_old_package_first() {
    let command = bun_update(OLD_PACKAGE, target("@new-scope/pi", "@new-scope/pi"));

    assert_command(
        &command,
        (
            "bun",
            &[
                "install",
                "-g",
                "--ignore-scripts",
                "--minimum-release-age=0",
                "@new-scope/pi",
            ],
        ),
        Some(("bun", &["uninstall", "-g", OLD_PACKAGE])),
        &format!(
            "bun uninstall -g {OLD_PACKAGE} && bun install -g --ignore-scripts --minimum-release-age=0 @new-scope/pi"
        ),
    );
}

#[test]
fn self_updates_renamed_pnpm_global_installs_by_removing_the_old_package_first() {
    let temp = tempfile::Builder::new()
        .prefix("pi-pnpm-")
        .tempdir()
        .unwrap();
    let root = temp.path().join("pnpm/global/5/node_modules");
    let package = root.join("@mariozechner/pi-coding-agent");
    fs::create_dir_all(&package).unwrap();
    let module = root.join(
        ".pnpm/@mariozechner+pi-coding-agent@0.0.0/node_modules/@mariozechner/pi-coding-agent/dist",
    );
    let method = detect_install_method(&module, &module.join("cli.js"), InstallRuntime::Other);
    assert_eq!(method, InstallMethod::Pnpm);
    let environment = environment(temp.path());
    let root_text = root.to_string_lossy().into_owned();
    let mut read = move |command: &str, args: &[String]| -> io::Result<Option<String>> {
        Ok((command == "pnpm" && args == strings(&["root", "-g"])).then(|| root_text.clone()))
    };

    let command = update_command(
        Installation {
            method,
            package_dir: &package,
            entrypoint: Some(&module.join("cli.js")),
            environment: &environment,
        },
        OLD_PACKAGE,
        target("@new-scope/pi", "@new-scope/pi"),
        None,
        &mut read,
        true,
    )
    .unwrap();

    assert_command(
        &command,
        (
            "pnpm",
            &[
                "install",
                "-g",
                "--ignore-scripts",
                "--config.minimumReleaseAge=0",
                "@new-scope/pi",
            ],
        ),
        Some(("pnpm", &["remove", "-g", OLD_PACKAGE])),
        &format!(
            "pnpm remove -g {OLD_PACKAGE} && pnpm install -g --ignore-scripts --config.minimumReleaseAge=0 @new-scope/pi"
        ),
    );
}

#[test]
fn self_updates_pnpm_v11_global_installs_resolved_through_the_store() {
    let temp = tempfile::Builder::new()
        .prefix("pi-pnpm11-")
        .tempdir()
        .unwrap();
    let root = temp.path().join("Library/pnpm/global/v11");
    let global_package = root.join("11e9a/node_modules/@earendil-works/pi-coding-agent");
    let store_package = temp.path().join(
        "Library/pnpm/store/v11/links/@earendil-works/pi-coding-agent/0.75.0/hash/node_modules/@earendil-works/pi-coding-agent",
    );
    fs::create_dir_all(&global_package).unwrap();
    fs::create_dir_all(&store_package).unwrap();
    fs::write(global_package.join("package.json"), "{}").unwrap();
    let environment = environment(temp.path());
    let method = detect_install_method(
        &store_package.join("dist"),
        &store_package.join("dist").join("cli.js"),
        InstallRuntime::Other,
    );
    assert_eq!(method, InstallMethod::Pnpm);
    let root_text = root.to_string_lossy().into_owned();
    let mut read = move |command: &str, args: &[String]| -> io::Result<Option<String>> {
        Ok((command == "pnpm" && args == strings(&["root", "-g"])).then(|| root_text.clone()))
    };

    let command = update_command(
        Installation {
            method,
            package_dir: &store_package,
            entrypoint: Some(&global_package.join("dist").join("cli.js")),
            environment: &environment,
        },
        PACKAGE,
        PACKAGE.into(),
        None,
        &mut read,
        true,
    )
    .unwrap();

    assert_command(
        &command,
        (
            "pnpm",
            &[
                "install",
                "-g",
                "--ignore-scripts",
                "--config.minimumReleaseAge=0",
                PACKAGE,
            ],
        ),
        None,
        &format!("pnpm install -g --ignore-scripts --config.minimumReleaseAge=0 {PACKAGE}"),
    );
}

#[test]
fn self_updates_renamed_yarn_global_installs_by_removing_the_old_package_first() {
    let temp = tempfile::Builder::new()
        .prefix("pi-yarn-")
        .tempdir()
        .unwrap();
    let global_dir = temp.path().join("yarn/global");
    let package = global_dir.join("node_modules/@mariozechner/pi-coding-agent");
    fs::create_dir_all(&package).unwrap();
    let module = global_dir.join(".yarn/@mariozechner/pi-coding-agent/dist");
    let method = detect_install_method(&module, &module.join("cli.js"), InstallRuntime::Other);
    assert_eq!(method, InstallMethod::Yarn);
    let environment = environment(temp.path());
    let global_text = global_dir.to_string_lossy().into_owned();
    let mut read = move |command: &str, args: &[String]| -> io::Result<Option<String>> {
        Ok((command == "yarn" && args == strings(&["global", "dir"])).then(|| global_text.clone()))
    };

    let command = update_command(
        Installation {
            method,
            package_dir: &package,
            entrypoint: Some(&module.join("cli.js")),
            environment: &environment,
        },
        OLD_PACKAGE,
        target("@new-scope/pi", "@new-scope/pi"),
        None,
        &mut read,
        true,
    )
    .unwrap();

    assert_command(
        &command,
        (
            "yarn",
            &["global", "add", "--ignore-scripts", "@new-scope/pi"],
        ),
        Some(("yarn", &["global", "remove", OLD_PACKAGE])),
        &format!(
            "yarn global remove {OLD_PACKAGE} && yarn global add --ignore-scripts @new-scope/pi"
        ),
    );
}

#[test]
fn does_not_self_update_when_the_npm_install_path_is_not_writable() {
    let (_temp, prefix, package) = npm_prefix_install("pi-prefix-");
    let environment = environment(&prefix);
    let installation = Installation {
        method: InstallMethod::Npm,
        package_dir: &package,
        entrypoint: Some(&package.join("dist").join("cli.js")),
        environment: &environment,
    };

    assert!(
        installation
            .get_self_update_command(PACKAGE, PACKAGE.into(), None, &mut no_output, |_| false)
            .unwrap()
            .is_none()
    );
    assert!(
        installation
            .get_self_update_unavailable_instruction(
                PACKAGE,
                PACKAGE.into(),
                None,
                &mut no_output,
                |_| false
            )
            .unwrap()
            .contains("the install path is not writable")
    );
}

#[test]
fn reports_a_removed_install_instead_of_reading_a_package_json_further_up() {
    let temp = TempDir::new().unwrap();
    let install_dir = temp.path().join("global").join("hash");
    fs::create_dir_all(&install_dir).unwrap();
    fs::write(temp.path().join("package.json"), r#"{"version":"0.0.1"}"#).unwrap();
    fs::remove_dir_all(&install_dir).unwrap();

    assert_eq!(
        detect_install_change(&install_dir.join("package.json"), "0.0.0"),
        Some(InstallChange::Removed)
    );
}

fn with_self_update_env(value: Option<&'static str>) -> SessionEnvironment {
    SessionEnvironment::new("/", "/", move |name| {
        (name == ENV_SELF_UPDATE_COMMAND)
            .then(|| value.map(str::to_owned))
            .flatten()
    })
}

#[test]
fn prefers_pi_self_update_command_over_the_setting_and_splits_it_on_whitespace() {
    let environment = with_self_update_env(Some("  nub   upgrade {installSpec} "));

    assert_eq!(
        get_configured_self_update_argv(Some(&strings(&["mise", "upgrade"])), &environment),
        Some(strings(&["nub", "upgrade", "{installSpec}"]))
    );
}

#[test]
fn uses_the_setting_when_pi_self_update_command_is_unset_or_blank() {
    let environment = with_self_update_env(Some(" "));

    assert_eq!(
        get_configured_self_update_argv(
            Some(&strings(&["mise", "upgrade", "npm:{packageName}"])),
            &environment
        ),
        Some(strings(&["mise", "upgrade", "npm:{packageName}"]))
    );
    assert_eq!(
        get_configured_self_update_argv(Some(&[]), &environment),
        None
    );
    assert_eq!(get_configured_self_update_argv(None, &environment), None);
}

#[test]
fn fills_placeholders_in_every_argument() {
    let command = make_configured_self_update_command(
        &strings(&[
            "wrapper",
            "install",
            "{installSpec}",
            "--name={packageName}",
            "--version",
            "{version}",
            "{unknown}",
        ]),
        PACKAGE,
        "1.2.3",
    );

    assert_eq!(command.command, "wrapper");
    assert_eq!(
        command.args,
        strings(&[
            "install",
            "@earendil-works/pi-coding-agent@1.2.3",
            "--name=@earendil-works/pi-coding-agent",
            "--version",
            "1.2.3",
            "{unknown}"
        ])
    );
    assert_eq!(
        command.display,
        "wrapper install @earendil-works/pi-coding-agent@1.2.3 --name=@earendil-works/pi-coding-agent --version 1.2.3 {unknown}"
    );
}
