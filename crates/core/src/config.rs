use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use pixy_identity::{
    APP_DISPLAY_NAME, APP_FALLBACK_CONFIG_DIR, APP_FALLBACK_DISPLAY_NAME, APP_FALLBACK_EXECUTABLE,
    APP_PACKAGE_CONFIG, APP_PACKAGE_NAME,
};
use serde_json::Value;

use crate::{
    core::session_environment::SessionEnvironment,
    utils::{
        paths::{normalize_components, normalize_path},
        text::{is_js_whitespace, strip_bom},
    },
};

pub use pixy_identity::{
    APP_CONFIG_DIR as CONFIG_DIR_NAME, APP_EXECUTABLE as APP_NAME,
    ENV_CODING_AGENT_DIR as ENV_AGENT_DIR, ENV_CODING_AGENT_SESSION_DIR as ENV_SESSION_DIR,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppConfig {
    package_name: String,
    app_name: String,
    app_title: String,
    config_dir_name: String,
    version: String,
    env_agent_dir: String,
    env_session_dir: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self::new(
            APP_PACKAGE_NAME,
            None,
            APP_NAME,
            APP_DISPLAY_NAME,
            CONFIG_DIR_NAME,
            env!("CARGO_PKG_VERSION"),
        )
    }
}

impl AppConfig {
    fn new(
        package_name: &str,
        app_name: Option<&str>,
        fallback_name: &str,
        fallback_title: &str,
        config_dir_name: &str,
        version: &str,
    ) -> Self {
        let (env_agent_dir, env_session_dir) = if let Some(name) = app_name {
            let prefix = name.to_uppercase();
            (
                format!("{prefix}_CODING_AGENT_DIR"),
                format!("{prefix}_CODING_AGENT_SESSION_DIR"),
            )
        } else {
            (ENV_AGENT_DIR.to_owned(), ENV_SESSION_DIR.to_owned())
        };
        Self {
            package_name: package_name.to_owned(),
            app_name: app_name.unwrap_or(fallback_name).to_owned(),
            app_title: app_name.unwrap_or(fallback_title).to_owned(),
            config_dir_name: config_dir_name.to_owned(),
            version: version.to_owned(),
            env_agent_dir,
            env_session_dir,
        }
    }

    pub fn from_package_json(source: &str) -> serde_json::Result<Self> {
        let package: Value = serde_json::from_str(strip_bom(source))?;
        let field = |value: &Value| {
            value
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let app = &package[APP_PACKAGE_CONFIG];
        let name = field(&app["name"]);
        let config_dir = field(&app["configDir"]).filter(|dir| {
            Path::new(dir)
                .components()
                .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
        });
        Ok(Self::new(
            app.is_object()
                .then(|| field(&package["name"]))
                .flatten()
                .as_deref()
                .unwrap_or(APP_PACKAGE_NAME),
            name.as_deref(),
            APP_FALLBACK_EXECUTABLE,
            APP_FALLBACK_DISPLAY_NAME,
            config_dir.as_deref().unwrap_or(APP_FALLBACK_CONFIG_DIR),
            field(&package["version"]).as_deref().unwrap_or("0.0.0"),
        ))
    }

    pub fn package_name(&self) -> &str {
        &self.package_name
    }
    pub fn app_name(&self) -> &str {
        &self.app_name
    }
    pub fn app_title(&self) -> &str {
        &self.app_title
    }
    pub fn config_dir_name(&self) -> &str {
        &self.config_dir_name
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn env_agent_dir(&self) -> &str {
        &self.env_agent_dir
    }
    pub fn env_session_dir(&self) -> &str {
        &self.env_session_dir
    }
}

pub fn expand_tilde_path(input: &Path, environment: &SessionEnvironment) -> io::Result<PathBuf> {
    normalize_path(input, Some(environment.home_dir()), None)
}

pub fn get_home_agent_dir(environment: &SessionEnvironment) -> PathBuf {
    environment
        .home_dir()
        .join(environment.app_config().config_dir_name())
        .join("agent")
}

pub fn get_agent_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    if let Some(dir) = environment.agent_dir_override() {
        return Ok(dir.to_owned());
    }
    if let Some(dir) = environment
        .env(environment.app_config().env_agent_dir())
        .filter(|dir| !dir.is_empty())
    {
        return expand_tilde_path(Path::new(&dir), environment);
    }
    Ok(get_home_agent_dir(environment))
}

pub fn uses_default_agent_dir(environment: &SessionEnvironment) -> io::Result<bool> {
    let dir = get_agent_dir(environment)?;
    let default = get_home_agent_dir(environment);
    Ok(crate::utils::paths::paths_equal(
        &dir,
        &default,
        environment,
    ))
}

pub fn get_custom_themes_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("themes"))
}

pub fn get_models_path(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("models.json"))
}

pub fn get_auth_path(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("auth.json"))
}

pub fn get_settings_path(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("settings.json"))
}

pub fn get_tools_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("tools"))
}

pub fn get_bin_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("bin"))
}

pub fn get_prompts_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("prompts"))
}

pub fn get_sessions_dir(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?.join("sessions"))
}

pub fn get_debug_log_path(environment: &SessionEnvironment) -> io::Result<PathBuf> {
    Ok(get_agent_dir(environment)?
        .join(format!("{}-debug.log", environment.app_config().app_name())))
}

pub fn get_share_viewer_url(gist_id: &str, environment: &SessionEnvironment) -> String {
    let base = environment
        .env("PI_SHARE_VIEWER_URL")
        .filter(|value| !value.is_empty());
    format!(
        "{}#{gist_id}",
        base.as_deref().unwrap_or("https://pi.dev/session/")
    )
}

pub fn get_configured_self_update_argv(
    setting: Option<&[String]>,
    environment: &SessionEnvironment,
) -> Option<Vec<String>> {
    if let Some(value) = environment.product_env().self_update_command() {
        let argv: Vec<_> = value
            .split(is_js_whitespace)
            .filter(|arg| !arg.is_empty())
            .map(str::to_owned)
            .collect();
        if !argv.is_empty() {
            return Some(argv);
        }
    }
    setting
        .filter(|argv| !argv.is_empty())
        .map(<[String]>::to_vec)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelfUpdateCommandStep {
    pub command: String,
    pub args: Vec<String>,
    pub display: String,
}

impl SelfUpdateCommandStep {
    fn new(command: String, args: Vec<String>) -> Self {
        let display = std::iter::once(&command)
            .chain(&args)
            .map(|arg| {
                if arg.chars().any(is_js_whitespace) {
                    format!("\"{arg}\"")
                } else {
                    arg.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        Self {
            command,
            args,
            display,
        }
    }
}

pub fn make_configured_self_update_command(
    argv: &[String],
    package_name: &str,
    version: &str,
) -> SelfUpdateCommandStep {
    let spec = format!("{package_name}@{version}");
    let mut argv = argv.iter().map(|arg| {
        let mut remaining = arg.as_str();
        let mut result = String::new();
        while let Some(index) = remaining.find('{') {
            result.push_str(&remaining[..index]);
            remaining = &remaining[index..];
            let placeholders = [
                ("{packageName}", package_name),
                ("{version}", version),
                ("{installSpec}", spec.as_str()),
            ];
            if let Some((rest, value)) = placeholders
                .iter()
                .find_map(|(key, value)| remaining.strip_prefix(key).map(|rest| (rest, value)))
            {
                result.push_str(value);
                remaining = rest;
            } else {
                result.push('{');
                remaining = &remaining[1..];
            }
        }
        result.push_str(remaining);
        result
    });
    SelfUpdateCommandStep::new(argv.next().unwrap_or_default(), argv.collect())
}

pub fn find_node_package_dir(start_dir: &Path) -> &Path {
    for dir in start_dir.ancestors().filter(|dir| dir.parent().is_some()) {
        if dir.join("package.json").exists() {
            if dir.file_name().is_some_and(|name| name == "dist")
                && let Some(parent) = dir
                    .parent()
                    .filter(|parent| parent.join("package.json").exists())
            {
                return parent;
            }
            return dir;
        }
    }
    start_dir
}

#[derive(Clone, Copy, Debug)]
pub enum PackageLayout<'a> {
    Executable(&'a Path),
    Node(&'a Path),
}

pub struct PackageAssets {
    dir: PathBuf,
    cwd: PathBuf,
    executable_layout: bool,
}

impl PackageAssets {
    pub fn new(layout: PackageLayout<'_>, environment: &SessionEnvironment) -> io::Result<Self> {
        let dir = if let Some(dir) = environment.product_env().package_dir() {
            expand_tilde_path(Path::new(&dir), environment)?
        } else {
            match layout {
                PackageLayout::Executable(path) => {
                    path.parent().unwrap_or_else(|| Path::new(".")).to_owned()
                }
                PackageLayout::Node(start_dir) => find_node_package_dir(start_dir).to_owned(),
            }
        };
        Ok(Self {
            dir,
            cwd: environment.cwd().to_owned(),
            executable_layout: matches!(layout, PackageLayout::Executable(_)),
        })
    }

    pub fn package_dir(&self) -> &Path {
        &self.dir
    }
    pub fn package_json_path(&self) -> PathBuf {
        self.dir.join("package.json")
    }
    pub fn readme_path(&self) -> PathBuf {
        normalize_components(&self.cwd.join(self.dir.join("README.md")))
    }
    pub fn docs_path(&self) -> PathBuf {
        normalize_components(&self.cwd.join(self.dir.join("docs")))
    }
    pub fn examples_path(&self) -> PathBuf {
        normalize_components(&self.cwd.join(self.dir.join("examples")))
    }
    pub fn changelog_path(&self) -> PathBuf {
        self.dir.join("CHANGELOG.md")
    }

    fn src_or_dist(&self) -> PathBuf {
        let src = self.dir.join("src");
        if self.cwd.join(&src).exists() {
            src
        } else {
            self.dir.join("dist")
        }
    }

    pub fn themes_dir(&self) -> PathBuf {
        if self.executable_layout {
            self.dir.join("theme")
        } else {
            self.src_or_dist()
                .join("modes")
                .join("interactive")
                .join("theme")
        }
    }

    pub fn export_template_dir(&self) -> PathBuf {
        if self.executable_layout {
            self.dir.join("export-html")
        } else {
            self.src_or_dist().join("core").join("export-html")
        }
    }

    pub fn interactive_assets_dir(&self) -> PathBuf {
        if self.executable_layout {
            self.dir.join("assets")
        } else {
            self.src_or_dist()
                .join("modes")
                .join("interactive")
                .join("assets")
        }
    }

    pub fn bundled_interactive_asset_path(&self, name: &Path) -> PathBuf {
        self.interactive_assets_dir().join(name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallChange {
    Updated(String),
    Removed,
}

pub fn detect_install_change(path: &Path, startup_version: &str) -> Option<InstallChange> {
    match fs::read_to_string(path) {
        Ok(data) => {
            let package: Value = serde_json::from_str(strip_bom(&data)).ok()?;
            let version = package["version"].as_str()?;
            (!version.is_empty() && version != startup_version)
                .then(|| InstallChange::Updated(version.to_owned()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(InstallChange::Removed),
        Err(_) => None,
    }
}

mod self_update;
pub use self_update::{
    InstallMethod, InstallRuntime, Installation, SelfUpdateCommand, SelfUpdatePackageTarget,
    detect_install_method,
};
