use std::{
    io,
    path::{Component, Path, PathBuf},
};

use pixy_identity::{
    APP_DISPLAY_NAME, APP_ENVIRONMENT_PREFIX, APP_FALLBACK_CONFIG_DIR, APP_FALLBACK_DISPLAY_NAME,
    APP_FALLBACK_EXECUTABLE, APP_PACKAGE_CONFIG, APP_PACKAGE_NAME, EnvKey,
};
use serde_json::Value;

use crate::{
    core::session_environment::SessionEnvironment,
    utils::{
        paths::{normalize_components, normalize_path},
        text::strip_bom,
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
    directory_env: [(EnvKey, String); 2],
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
        let prefix = app_name.map(str::to_uppercase);
        let directory_env = [EnvKey::CodingAgentDir, EnvKey::CodingAgentSessionDir].map(|key| {
            let name = key.name();
            let name = match prefix
                .as_deref()
                .zip(name.strip_prefix(APP_ENVIRONMENT_PREFIX))
            {
                Some((prefix, suffix)) => format!("{prefix}{suffix}"),
                None => name.to_owned(),
            };
            (key, name)
        });
        Self {
            package_name: package_name.to_owned(),
            app_name: app_name.unwrap_or(fallback_name).to_owned(),
            app_title: app_name.unwrap_or(fallback_title).to_owned(),
            config_dir_name: config_dir_name.to_owned(),
            version: version.to_owned(),
            directory_env,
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
            field(&package["name"])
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
        self.env_key_name(EnvKey::CodingAgentDir)
    }
    pub fn env_session_dir(&self) -> &str {
        self.env_key_name(EnvKey::CodingAgentSessionDir)
    }

    pub(crate) fn env_key_name(&self, key: EnvKey) -> &str {
        self.directory_env
            .iter()
            .find_map(|(entry, name)| (*entry == key).then_some(name.as_str()))
            .unwrap_or(key.name())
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
