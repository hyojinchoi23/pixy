mod collect;
mod patterns;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use indexmap::IndexMap;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Map, Value};
use thiserror::Error;

pub use crate::utils::git::{GitSource, parse_git_url};
use crate::utils::{
    paths::{PathInputOptions, get_path_comparison_key, is_local_path, paths_equal},
    platform::HostPlatform,
};
pub use collect::ResourceType;

use collect::{
    RESOURCE_TYPES, SkillDiscoveryMode, collect_ancestor_agents_skill_dirs,
    collect_auto_extension_entries, collect_auto_prompt_entries, collect_auto_skill_entries,
    collect_auto_theme_entries, collect_resource_files, expand_package_glob,
    has_manifest_resource_fields, join_resolved, manifest_entries, resolve_package_changelog_path,
};
use patterns::{
    Matcher, get_override_patterns, has_glob_pattern, is_override_pattern, split_patterns,
};

use super::{
    pixy_manifest::read_pixy_manifest,
    resource_support::{relative_path, resolve_path},
    session_environment::SessionEnvironment,
    settings_manager::{SettingsFailure, SettingsManager},
    source_info::{BUILTIN_PATH_PREFIX, SourceOrigin, SourceScope, get_resource_path_key},
};

pub type SharedSettingsManager = Arc<Mutex<SettingsManager>>;

pub const REMOTE_SOURCE_NOT_INSTALLED: &str =
    "remote package sources are not installed by pixy (ADR-027)";

#[derive(Debug, Error)]
pub enum PackageManagerError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Settings(#[from] SettingsFailure),
}

fn error(message: impl Into<String>) -> PackageManagerError {
    PackageManagerError::Message(message.into())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathMetadata {
    pub source: String,
    pub scope: SourceScope,
    pub origin: SourceOrigin,
    pub base_dir: Option<PathBuf>,
    pub changelog_path: Option<PathBuf>,
    pub package_root: Option<PathBuf>,
}

impl PathMetadata {
    pub fn new(source: impl Into<String>, scope: SourceScope, origin: SourceOrigin) -> Self {
        Self {
            source: source.into(),
            scope,
            origin,
            base_dir: None,
            changelog_path: None,
            package_root: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedResource {
    pub path: PathBuf,
    pub enabled: bool,
    pub metadata: PathMetadata,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResolvedPaths {
    pub extensions: Vec<ResolvedResource>,
    pub skills: Vec<ResolvedResource>,
    pub prompts: Vec<ResolvedResource>,
    pub themes: Vec<ResolvedResource>,
    pub install_failures: Vec<PackageInstallFailure>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageInstallFailure {
    pub source: String,
    pub scope: SourceScope,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfiguredPackage {
    pub source: String,
    pub scope: SourceScope,
    pub filtered: bool,
    pub installed_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NpmSource {
    pub spec: String,
    pub name: String,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParsedSource {
    Npm(NpmSource),
    Git(GitSource),
    Local(String),
}

#[derive(Clone, Debug, Default)]
struct PackageFilter {
    autoload: Option<bool>,
    extensions: Option<Vec<String>>,
    skills: Option<Vec<String>>,
    prompts: Option<Vec<String>>,
    themes: Option<Vec<String>>,
}

impl PackageFilter {
    fn patterns(&self, kind: ResourceType) -> Option<&Vec<String>> {
        match kind {
            ResourceType::Extensions => self.extensions.as_ref(),
            ResourceType::Skills => self.skills.as_ref(),
            ResourceType::Prompts => self.prompts.as_ref(),
            ResourceType::Themes => self.themes.as_ref(),
        }
    }
}

#[derive(Clone, Debug)]
struct PackageEntry {
    source: String,
    filter: Option<PackageFilter>,
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    })
}

fn parse_package_entry(value: &Value) -> Option<PackageEntry> {
    match value {
        Value::String(source) => Some(PackageEntry {
            source: source.clone(),
            filter: None,
        }),
        Value::Object(object) => Some(PackageEntry {
            source: object.get("source")?.as_str()?.to_owned(),
            filter: Some(PackageFilter {
                autoload: object.get("autoload").and_then(Value::as_bool),
                extensions: string_list(object.get("extensions")),
                skills: string_list(object.get("skills")),
                prompts: string_list(object.get("prompts")),
                themes: string_list(object.get("themes")),
            }),
        }),
        _ => None,
    }
}

fn package_entries(settings: &Map<String, Value>) -> Vec<PackageEntry> {
    settings
        .get("packages")
        .and_then(Value::as_array)
        .map(|packages| packages.iter().filter_map(parse_package_entry).collect())
        .unwrap_or_default()
}

fn entry_source(value: &Value) -> String {
    match value {
        Value::String(source) => source.clone(),
        Value::Object(object) => object
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

fn setting_strings(settings: &Map<String, Value>, key: &str) -> Vec<String> {
    string_list(settings.get(key)).unwrap_or_default()
}

fn resource_precedence_rank(metadata: &PathMetadata) -> u8 {
    if metadata.source == "builtin" {
        return 5;
    }
    if metadata.origin == SourceOrigin::Package {
        return 4;
    }
    let scope_base = if metadata.scope == SourceScope::Project {
        0
    } else {
        2
    };
    scope_base + u8::from(metadata.source != "local")
}

type ResourceMap = IndexMap<PathBuf, (PathMetadata, bool)>;

#[derive(Default)]
struct ResourceAccumulator {
    extensions: ResourceMap,
    skills: ResourceMap,
    prompts: ResourceMap,
    themes: ResourceMap,
}

impl ResourceAccumulator {
    fn target(&mut self, kind: ResourceType) -> &mut ResourceMap {
        match kind {
            ResourceType::Extensions => &mut self.extensions,
            ResourceType::Skills => &mut self.skills,
            ResourceType::Prompts => &mut self.prompts,
            ResourceType::Themes => &mut self.themes,
        }
    }
}

fn add_resource(map: &mut ResourceMap, path: &Path, metadata: &PathMetadata, enabled: bool) {
    if path.as_os_str().is_empty() {
        return;
    }
    if !map.contains_key(path) {
        map.insert(path.to_owned(), (metadata.clone(), enabled));
    }
}

fn to_resolved(map: ResourceMap) -> Vec<ResolvedResource> {
    let mut resolved: Vec<ResolvedResource> = map
        .into_iter()
        .map(|(path, (metadata, enabled))| ResolvedResource {
            path,
            enabled,
            metadata,
        })
        .collect();
    resolved.sort_by_key(|entry| resource_precedence_rank(&entry.metadata));
    let mut seen = std::collections::HashSet::new();
    resolved.retain(|entry| seen.insert(get_resource_path_key(&entry.path)));
    resolved
}

pub struct PackageManagerOptions {
    pub environment: SessionEnvironment,
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub settings_manager: SharedSettingsManager,
    pub builtin_extensions: Vec<String>,
}

pub struct DefaultPackageManager {
    environment: SessionEnvironment,
    cwd: PathBuf,
    agent_dir: PathBuf,
    settings: SharedSettingsManager,
    builtin_extensions: Vec<String>,
}

pub fn is_exact_npm_version(version: &str) -> bool {
    Regex::new(r"^v?[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$")
        .is_ok_and(|pattern| pattern.is_match(version))
}

impl DefaultPackageManager {
    pub fn new(options: PackageManagerOptions) -> Self {
        let environment = options.environment;
        let cwd = resolve_path(
            &environment,
            &options.cwd.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        let agent_dir = resolve_path(
            &environment,
            &options.agent_dir.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        Self {
            environment,
            cwd,
            agent_dir,
            settings: options.settings_manager,
            builtin_extensions: options.builtin_extensions,
        }
    }

    fn config_dir_name(&self) -> String {
        self.environment.app_config().config_dir_name().to_owned()
    }

    fn home_dir(&self) -> PathBuf {
        self.environment
            .env("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.environment.home_dir().to_owned())
    }

    fn path_comparison_key(&self, path: &Path) -> String {
        get_path_comparison_key(
            HostPlatform::current(),
            &path.to_string_lossy(),
            &self.cwd.to_string_lossy(),
        )
    }

    fn resolve_input(&self, input: &str) -> PathBuf {
        resolve_path(
            &self.environment,
            input,
            Some(&self.cwd),
            &PathInputOptions {
                trim: true,
                home_dir: Some(self.home_dir().to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
    }

    fn resolve_from_base(&self, input: &str, base_dir: &Path) -> PathBuf {
        resolve_path(
            &self.environment,
            input,
            Some(base_dir),
            &PathInputOptions {
                trim: true,
                home_dir: Some(self.home_dir().to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
    }

    fn assert_project_trusted_for_scope(
        &self,
        scope: SourceScope,
    ) -> Result<(), PackageManagerError> {
        if scope == SourceScope::Project && !self.settings.lock().is_project_trusted() {
            return Err(error(
                "Project is not trusted; refusing to access project package storage",
            ));
        }
        Ok(())
    }

    fn base_dir_for_scope(&self, scope: SourceScope) -> Result<PathBuf, PackageManagerError> {
        match scope {
            SourceScope::Project => {
                self.assert_project_trusted_for_scope(scope)?;
                Ok(self.cwd.join(self.config_dir_name()))
            }
            SourceScope::User => Ok(self.agent_dir.clone()),
            SourceScope::Temporary => Ok(self.cwd.clone()),
        }
    }

    pub fn parse_source(&self, source: &str) -> ParsedSource {
        if let Some(rest) = source.strip_prefix("npm:") {
            let spec = crate::utils::text::trim_js(rest).to_owned();
            let (name, version) = parse_npm_spec(&spec);
            return ParsedSource::Npm(NpmSource {
                spec,
                name,
                version,
            });
        }
        if is_local_path(source) {
            return ParsedSource::Local(source.to_owned());
        }
        match parse_git_url(source) {
            Some(git) => ParsedSource::Git(git),
            None => ParsedSource::Local(source.to_owned()),
        }
    }

    pub fn get_package_identity(
        &self,
        source: &str,
        scope: Option<SourceScope>,
    ) -> Result<String, PackageManagerError> {
        Ok(match self.parse_source(source) {
            ParsedSource::Npm(npm) => format!("npm:{}", npm.name),
            ParsedSource::Git(git) => format!("git:{}/{}", git.host, git.path),
            ParsedSource::Local(path) => {
                let resolved = match scope {
                    Some(scope) => self.resolve_from_base(&path, &self.base_dir_for_scope(scope)?),
                    None => self.resolve_input(&path),
                };
                format!("local:{}", self.path_comparison_key(&resolved))
            }
        })
    }

    fn normalize_package_source_for_settings(
        &self,
        source: &str,
        scope: SourceScope,
    ) -> Result<String, PackageManagerError> {
        let ParsedSource::Local(path) = self.parse_source(source) else {
            return Ok(source.to_owned());
        };
        let base_dir = self.base_dir_for_scope(scope)?;
        let resolved = self.resolve_input(&path);
        let relative = relative_path(&base_dir, &resolved);
        Ok(if relative.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            relative.to_string_lossy().into_owned()
        })
    }

    fn source_match_key(
        &self,
        source: &str,
        scope: Option<SourceScope>,
    ) -> Result<String, PackageManagerError> {
        Ok(match self.parse_source(source) {
            ParsedSource::Npm(npm) => format!("npm:{}", npm.name),
            ParsedSource::Git(git) => format!("git:{}/{}", git.host, git.path),
            ParsedSource::Local(path) => {
                let resolved = match scope {
                    Some(scope) => self.resolve_from_base(&path, &self.base_dir_for_scope(scope)?),
                    None => self.resolve_input(&path),
                };
                format!("local:{}", self.path_comparison_key(&resolved))
            }
        })
    }

    fn package_sources_match(
        &self,
        existing: &Value,
        input: &str,
        scope: SourceScope,
    ) -> Result<bool, PackageManagerError> {
        Ok(self.source_match_key(&entry_source(existing), Some(scope))?
            == self.source_match_key(input, None)?)
    }

    fn current_packages(&self, scope: SourceScope) -> Vec<Value> {
        let settings = self.settings.lock();
        let current = if scope == SourceScope::Project {
            settings.get_project_settings()
        } else {
            settings.get_global_settings()
        };
        current
            .get("packages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn store_packages(
        &self,
        scope: SourceScope,
        packages: Vec<Value>,
    ) -> Result<(), PackageManagerError> {
        let mut settings = self.settings.lock();
        if scope == SourceScope::Project {
            settings.set_project_packages(packages)?;
        } else {
            settings.set_packages(packages);
        }
        Ok(())
    }

    pub fn add_source_to_settings(
        &self,
        source: &str,
        local: bool,
    ) -> Result<bool, PackageManagerError> {
        let scope = if local {
            SourceScope::Project
        } else {
            SourceScope::User
        };
        let current = self.current_packages(scope);
        let normalized = self.normalize_package_source_for_settings(source, scope)?;
        let mut match_index = None;
        for (index, existing) in current.iter().enumerate() {
            if self.package_sources_match(existing, source, scope)? {
                match_index = Some(index);
                break;
            }
        }
        if let Some(index) = match_index {
            let existing = &current[index];
            if entry_source(existing) == normalized {
                return Ok(false);
            }
            let mut next = current.clone();
            next[index] = match existing {
                Value::Object(object) => {
                    let mut object = object.clone();
                    object.insert("source".to_owned(), Value::String(normalized));
                    Value::Object(object)
                }
                _ => Value::String(normalized),
            };
            self.store_packages(scope, next)?;
            return Ok(true);
        }
        let mut next = current;
        next.push(Value::String(normalized));
        self.store_packages(scope, next)?;
        Ok(true)
    }

    pub fn remove_source_from_settings(
        &self,
        source: &str,
        local: bool,
    ) -> Result<bool, PackageManagerError> {
        let scope = if local {
            SourceScope::Project
        } else {
            SourceScope::User
        };
        let current = self.current_packages(scope);
        let mut next = Vec::new();
        for existing in &current {
            if !self.package_sources_match(existing, source, scope)? {
                next.push(existing.clone());
            }
        }
        if next.len() == current.len() {
            return Ok(false);
        }
        self.store_packages(scope, next)?;
        Ok(true)
    }

    fn resolve_managed_path(
        &self,
        root: &Path,
        parts: &[&str],
    ) -> Result<PathBuf, PackageManagerError> {
        let resolved_root = crate::utils::paths::normalize_components(root);
        let mut resolved = resolved_root.clone();
        for part in parts {
            resolved = crate::utils::paths::normalize_components(&resolved.join(part));
        }
        if resolved != resolved_root && !resolved.starts_with(&resolved_root) {
            return Err(error(format!(
                "Refusing to use path outside package install root: {}",
                resolved.display()
            )));
        }
        Ok(resolved)
    }

    fn npm_install_path(
        &self,
        source: &NpmSource,
        scope: SourceScope,
    ) -> Result<Option<PathBuf>, PackageManagerError> {
        match scope {
            SourceScope::Temporary => Ok(Some(
                self.temporary_dir("npm", None, None)?
                    .join("node_modules")
                    .join(&source.name),
            )),
            SourceScope::Project => {
                self.assert_project_trusted_for_scope(scope)?;
                Ok(Some(
                    self.cwd
                        .join(self.config_dir_name())
                        .join("npm")
                        .join("node_modules")
                        .join(&source.name),
                ))
            }
            SourceScope::User => {
                let managed = self
                    .agent_dir
                    .join("npm")
                    .join("node_modules")
                    .join(&source.name);
                if managed.exists() {
                    return Ok(Some(managed));
                }
                Ok(Some(
                    self.legacy_global_npm_path(&source.name)
                        .filter(|legacy| legacy.exists())
                        .unwrap_or(managed),
                ))
            }
        }
    }

    fn temporary_dir(
        &self,
        prefix: &str,
        suffix: Option<&str>,
        reference: Option<&str>,
    ) -> Result<PathBuf, PackageManagerError> {
        use sha2::{Digest, Sha256};
        let tmp_root = self.agent_dir.join("tmp").join("extensions");
        let root = self.resolve_managed_path(&tmp_root, &[prefix])?;
        let key = format!(
            "{prefix}-{}{}",
            suffix.unwrap_or_default(),
            reference.map(|r| format!("@{r}")).unwrap_or_default()
        );
        let digest = hex::encode(Sha256::digest(key.as_bytes()));
        self.resolve_managed_path(&root, &[&digest[..8], suffix.unwrap_or_default()])
    }

    fn legacy_global_npm_path(&self, name: &str) -> Option<PathBuf> {
        let configured = self.settings.lock().get_npm_command();
        let (command, mut args) = match configured.as_deref() {
            Some([command, rest @ ..]) => (command.clone(), rest.to_vec()),
            _ => ("npm".to_owned(), Vec::new()),
        };
        let manager = package_manager_name(&command, &args)?;
        let base_args = args.clone();
        let (tail, pnpm, bun): (&[&str], bool, bool) = match manager.as_str() {
            "pnpm" => (&["list", "-g", "--depth", "0", "--json"], true, false),
            "bun" => (&["pm", "bin", "-g"], false, true),
            _ => (&["root", "-g"], false, false),
        };
        args.extend(tail.iter().map(|part| (*part).to_owned()));
        let output = self.run_package_command(&command, &args)?;
        if pnpm {
            let entries: Value = serde_json::from_str(&output).ok()?;
            let from_pnpm = entries.as_array()?.iter().find_map(|entry| {
                entry["dependencies"][name]["path"]
                    .as_str()
                    .map(PathBuf::from)
            });
            if from_pnpm.is_some() {
                return from_pnpm;
            }
            let mut root_args = base_args;
            root_args.extend(["root".to_owned(), "-g".to_owned()]);
            let root = self.run_package_command(&command, &root_args)?;
            return Some(PathBuf::from(root.trim()).join(name));
        }
        let root = output.trim();
        if bun {
            return Path::new(root).parent().map(|parent| {
                parent
                    .join("install")
                    .join("global")
                    .join("node_modules")
                    .join(name)
            });
        }
        Some(PathBuf::from(root).join(name))
    }

    fn run_package_command(&self, command: &str, args: &[String]) -> Option<String> {
        let mut process = std::process::Command::new(command);
        process
            .args(args)
            .current_dir(&self.cwd)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        process.envs(self.environment.env_vars());
        let output = process.output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn git_install_path(
        &self,
        source: &GitSource,
        scope: SourceScope,
    ) -> Result<Option<PathBuf>, PackageManagerError> {
        let root = match scope {
            SourceScope::Temporary => {
                return self
                    .temporary_dir(
                        &format!("git-{}", source.host),
                        Some(&source.path),
                        source.r#ref.as_deref(),
                    )
                    .map(Some);
            }
            SourceScope::Project => {
                self.assert_project_trusted_for_scope(scope)?;
                self.cwd.join(self.config_dir_name()).join("git")
            }
            SourceScope::User => self.agent_dir.join("git"),
        };
        self.resolve_managed_path(&root, &[&source.host, &source.path])
            .map(Some)
    }

    pub fn get_installed_path(
        &self,
        source: &str,
        scope: SourceScope,
    ) -> Result<Option<PathBuf>, PackageManagerError> {
        let path = match self.parse_source(source) {
            ParsedSource::Npm(npm) => self.npm_install_path(&npm, scope)?,
            ParsedSource::Git(git) => self.git_install_path(&git, scope)?,
            ParsedSource::Local(path) => {
                let base_dir = self.base_dir_for_scope(scope)?;
                Some(self.resolve_from_base(&path, &base_dir))
            }
        };
        Ok(path.filter(|path| path.exists()))
    }

    pub fn build_no_matching_package_message(&self, source: &str, configured: &[String]) -> String {
        match self.find_suggested_configured_source(source, configured) {
            Some(suggestion) => {
                format!("No matching package found for {source}. Did you mean {suggestion}?")
            }
            None => format!("No matching package found for {source}"),
        }
    }

    fn find_suggested_configured_source(
        &self,
        source: &str,
        configured: &[String],
    ) -> Option<String> {
        let trimmed = crate::utils::text::trim_js(source);
        configured
            .iter()
            .find(|configured| match self.parse_source(configured) {
                ParsedSource::Npm(npm) => trimmed == npm.name || trimmed == npm.spec,
                ParsedSource::Git(git) => {
                    let shorthand = format!("{}/{}", git.host, git.path);
                    trimmed == shorthand
                        || git
                            .r#ref
                            .as_ref()
                            .is_some_and(|reference| trimmed == format!("{shorthand}@{reference}"))
                }
                ParsedSource::Local(_) => false,
            })
            .cloned()
    }

    pub fn list_configured_packages(&self) -> Result<Vec<ConfiguredPackage>, PackageManagerError> {
        let (global, project) = {
            let settings = self.settings.lock();
            (
                settings.get_global_settings(),
                settings.get_project_settings(),
            )
        };
        let mut configured = Vec::new();
        for (settings, scope) in [(global, SourceScope::User), (project, SourceScope::Project)] {
            for entry in package_entries(&settings) {
                configured.push(ConfiguredPackage {
                    installed_path: self.get_installed_path(&entry.source, scope)?,
                    filtered: entry.filter.is_some(),
                    source: entry.source,
                    scope,
                });
            }
        }
        Ok(configured)
    }
}

fn parse_npm_spec(spec: &str) -> (String, Option<String>) {
    let Ok(pattern) = Regex::new(r"^(@?[^@]+(?:/[^@]+)?)(?:@(.+))?$") else {
        return (spec.to_owned(), None);
    };
    match pattern.captures(spec) {
        Some(captures) => (
            captures
                .get(1)
                .map_or(spec, |name| name.as_str())
                .to_owned(),
            captures.get(2).map(|version| version.as_str().to_owned()),
        ),
        None => (spec.to_owned(), None),
    }
}

type PackageSources = Vec<(PackageEntry, SourceScope)>;

impl DefaultPackageManager {
    pub fn resolve(&self) -> Result<ResolvedPaths, PackageManagerError> {
        let mut accumulator = ResourceAccumulator::default();
        let (global_settings, project_settings) = {
            let settings = self.settings.lock();
            (
                settings.get_global_settings(),
                settings.get_project_settings(),
            )
        };
        let mut all_packages: PackageSources = Vec::new();
        for entry in package_entries(&project_settings) {
            all_packages.push((entry, SourceScope::Project));
        }
        for entry in package_entries(&global_settings) {
            all_packages.push((entry, SourceScope::User));
        }
        let package_sources = self.dedupe_packages(all_packages)?;
        let install_failures = self.resolve_package_sources(&package_sources, &mut accumulator)?;

        let global_base_dir = self.agent_dir.clone();
        let project_base_dir = self.cwd.join(self.config_dir_name());
        let home = self.home_dir();
        let matcher = Matcher::new(&home);

        for kind in RESOURCE_TYPES {
            let key = kind.dir_name();
            let global_entries = setting_strings(&global_settings, key);
            let project_entries = setting_strings(&project_settings, key);
            self.resolve_local_entries(
                &matcher,
                &project_entries,
                kind,
                accumulator.target(kind),
                &PathMetadata::new("local", SourceScope::Project, SourceOrigin::TopLevel),
                &project_base_dir,
            );
            self.resolve_local_entries(
                &matcher,
                &global_entries,
                kind,
                accumulator.target(kind),
                &PathMetadata::new("local", SourceScope::User, SourceOrigin::TopLevel),
                &global_base_dir,
            );
        }

        self.add_auto_discovered_resources(
            &matcher,
            &mut accumulator,
            &global_settings,
            &project_settings,
            &global_base_dir,
            &project_base_dir,
        );

        for name in &self.builtin_extensions {
            let path = PathBuf::from(format!("{BUILTIN_PATH_PREFIX}{name}"));
            let project_enabled = matcher
                .apply_autoload_disabled_patterns(
                    std::slice::from_ref(&path),
                    &get_override_patterns(&setting_strings(&project_settings, "extensions")),
                    &project_base_dir,
                )
                .get(&path)
                .copied();
            let metadata = PathMetadata::new(
                "builtin",
                if project_enabled.is_none() {
                    SourceScope::User
                } else {
                    SourceScope::Project
                },
                SourceOrigin::TopLevel,
            );
            let enabled = project_enabled.unwrap_or_else(|| {
                matcher.is_enabled_by_overrides(
                    &path,
                    &setting_strings(&global_settings, "extensions"),
                    &global_base_dir,
                )
            });
            add_resource(&mut accumulator.extensions, &path, &metadata, enabled);
        }

        let mut resolved = Self::to_resolved_paths(accumulator);
        resolved.install_failures = install_failures;
        Ok(resolved)
    }

    pub fn resolve_extension_sources(
        &self,
        sources: &[String],
        local: bool,
        temporary: bool,
    ) -> Result<ResolvedPaths, PackageManagerError> {
        let mut accumulator = ResourceAccumulator::default();
        let scope = if temporary {
            SourceScope::Temporary
        } else if local {
            SourceScope::Project
        } else {
            SourceScope::User
        };
        for source in sources
            .iter()
            .filter(|source| source.starts_with(BUILTIN_PATH_PREFIX))
        {
            add_resource(
                &mut accumulator.extensions,
                Path::new(source),
                &PathMetadata::new("builtin", scope, SourceOrigin::TopLevel),
                true,
            );
        }
        let package_sources: PackageSources = sources
            .iter()
            .filter(|source| !source.starts_with(BUILTIN_PATH_PREFIX))
            .map(|source| {
                (
                    PackageEntry {
                        source: source.clone(),
                        filter: None,
                    },
                    scope,
                )
            })
            .collect();
        let install_failures = self.resolve_package_sources(&package_sources, &mut accumulator)?;
        let mut resolved = Self::to_resolved_paths(accumulator);
        resolved.install_failures = install_failures;
        Ok(resolved)
    }

    fn to_resolved_paths(accumulator: ResourceAccumulator) -> ResolvedPaths {
        ResolvedPaths {
            extensions: to_resolved(accumulator.extensions),
            skills: to_resolved(accumulator.skills),
            prompts: to_resolved(accumulator.prompts),
            themes: to_resolved(accumulator.themes),
            install_failures: Vec::new(),
        }
    }

    fn dedupe_packages(
        &self,
        packages: PackageSources,
    ) -> Result<PackageSources, PackageManagerError> {
        let mut result: PackageSources = Vec::new();
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for (entry, scope) in packages {
            let identity = self.get_package_identity(&entry.source, Some(scope))?;
            let Some(&index) = seen.get(&identity) else {
                seen.insert(identity, result.len());
                result.push((entry, scope));
                continue;
            };
            let existing_scope = result[index].1;
            if existing_scope == SourceScope::Project && scope == SourceScope::User {
                let delta = result[index]
                    .0
                    .filter
                    .as_ref()
                    .is_some_and(|filter| filter.autoload == Some(false));
                if delta {
                    result.push((entry, scope));
                }
            } else if scope == SourceScope::Project {
                result[index] = (entry, scope);
            }
        }
        Ok(result)
    }

    fn find_autoload_delta_base(
        &self,
        entry: &PackageEntry,
        scope: SourceScope,
        sources: &PackageSources,
    ) -> Result<Option<(String, SourceScope)>, PackageManagerError> {
        if scope != SourceScope::Project
            || !entry
                .filter
                .as_ref()
                .is_some_and(|filter| filter.autoload == Some(false))
        {
            return Ok(None);
        }
        let identity = self.get_package_identity(&entry.source, Some(scope))?;
        for (candidate, candidate_scope) in sources {
            if *candidate_scope == SourceScope::User
                && self.get_package_identity(&candidate.source, Some(SourceScope::User))?
                    == identity
            {
                return Ok(Some((candidate.source.clone(), SourceScope::User)));
            }
        }
        Ok(None)
    }

    fn resolve_package_sources(
        &self,
        sources: &PackageSources,
        accumulator: &mut ResourceAccumulator,
    ) -> Result<Vec<PackageInstallFailure>, PackageManagerError> {
        let mut failures = Vec::new();
        for (entry, scope) in sources {
            let delta_base = self.find_autoload_delta_base(entry, *scope, sources)?;
            let (resolved_source, resolved_scope) = match &delta_base {
                Some((source, scope)) => (source.clone(), *scope),
                None => (entry.source.clone(), *scope),
            };
            let parsed = self.parse_source(&resolved_source);
            let mut metadata = PathMetadata::new(&entry.source, *scope, SourceOrigin::Package);

            let installed = match &parsed {
                ParsedSource::Local(path) => {
                    let base_dir = self.base_dir_for_scope(resolved_scope)?;
                    self.resolve_local_extension_source(
                        path,
                        accumulator,
                        entry.filter.as_ref(),
                        &mut metadata,
                        &base_dir,
                    );
                    continue;
                }
                ParsedSource::Npm(npm) => self.npm_install_path(npm, resolved_scope)?,
                ParsedSource::Git(git) => self.git_install_path(git, resolved_scope)?,
            };
            match installed.filter(|path| path.exists()) {
                Some(path) => {
                    metadata.base_dir = Some(path.clone());
                    metadata.package_root = Some(path.clone());
                    self.collect_package_resources(
                        &path,
                        accumulator,
                        entry.filter.as_ref(),
                        &mut metadata,
                    );
                }
                None => failures.push(PackageInstallFailure {
                    source: resolved_source,
                    scope: resolved_scope,
                    message: REMOTE_SOURCE_NOT_INSTALLED.to_owned(),
                }),
            }
        }
        Ok(failures)
    }

    fn resolve_local_extension_source(
        &self,
        path: &str,
        accumulator: &mut ResourceAccumulator,
        filter: Option<&PackageFilter>,
        metadata: &mut PathMetadata,
        base_dir: &Path,
    ) {
        let resolved = self.resolve_from_base(path, base_dir);
        if !resolved.exists() {
            return;
        }
        let Ok(stats) = fs::metadata(&resolved) else {
            return;
        };
        if stats.is_file() {
            metadata.base_dir = resolved.parent().map(Path::to_owned);
            add_resource(&mut accumulator.extensions, &resolved, metadata, true);
        } else if stats.is_dir() {
            metadata.base_dir = Some(resolved.clone());
            metadata.package_root = Some(resolved.clone());
            let found = self.collect_package_resources(&resolved, accumulator, filter, metadata);
            if !found {
                add_resource(&mut accumulator.extensions, &resolved, metadata, true);
            }
        }
    }

    fn collect_package_resources(
        &self,
        package_root: &Path,
        accumulator: &mut ResourceAccumulator,
        filter: Option<&PackageFilter>,
        metadata: &mut PathMetadata,
    ) -> bool {
        let home = self.home_dir();
        let matcher = Matcher::new(&home);
        let manifest = read_pixy_manifest(&package_root.join("package.json"));
        metadata.changelog_path = resolve_package_changelog_path(package_root, manifest.as_ref());

        if let Some(filter) = filter {
            for kind in RESOURCE_TYPES {
                let patterns = filter.patterns(kind);
                if filter.autoload == Some(false) {
                    self.apply_package_delta_filter(
                        &matcher,
                        package_root,
                        patterns.map_or(&[][..], Vec::as_slice),
                        kind,
                        accumulator.target(kind),
                        metadata,
                    );
                } else if let Some(patterns) = patterns {
                    self.apply_package_filter(
                        &matcher,
                        package_root,
                        patterns,
                        kind,
                        accumulator.target(kind),
                        metadata,
                    );
                } else {
                    self.collect_default_resources(
                        &matcher,
                        package_root,
                        kind,
                        accumulator.target(kind),
                        metadata,
                    );
                }
            }
            return true;
        }

        if let Some(manifest) = manifest.as_ref()
            && has_manifest_resource_fields(manifest)
        {
            for kind in RESOURCE_TYPES {
                self.add_manifest_entries(
                    &matcher,
                    manifest_entries(manifest, kind),
                    package_root,
                    kind,
                    accumulator.target(kind),
                    metadata,
                );
            }
            return true;
        }

        let mut has_any_dir = false;
        for kind in RESOURCE_TYPES {
            let dir = package_root.join(kind.dir_name());
            if dir.exists() {
                for file in collect_resource_files(&dir, kind) {
                    add_resource(accumulator.target(kind), &file, metadata, true);
                }
                has_any_dir = true;
            }
        }
        has_any_dir
    }

    fn collect_default_resources(
        &self,
        matcher: &Matcher,
        package_root: &Path,
        kind: ResourceType,
        target: &mut ResourceMap,
        metadata: &PathMetadata,
    ) {
        let manifest = read_pixy_manifest(&package_root.join("package.json"));
        if let Some(entries) = manifest
            .as_ref()
            .and_then(|manifest| manifest_entries(manifest, kind))
        {
            self.add_manifest_entries(matcher, Some(entries), package_root, kind, target, metadata);
            return;
        }
        let dir = package_root.join(kind.dir_name());
        if dir.exists() {
            for file in collect_resource_files(&dir, kind) {
                add_resource(target, &file, metadata, true);
            }
        }
    }

    fn apply_package_filter(
        &self,
        matcher: &Matcher,
        package_root: &Path,
        user_patterns: &[String],
        kind: ResourceType,
        target: &mut ResourceMap,
        metadata: &PathMetadata,
    ) {
        let all_files = self.collect_manifest_files(matcher, package_root, kind);
        if user_patterns.is_empty() {
            for file in &all_files {
                add_resource(target, file, metadata, false);
            }
            return;
        }
        let enabled = matcher.apply_patterns(&all_files, user_patterns, package_root);
        for file in &all_files {
            add_resource(target, file, metadata, enabled.contains(file));
        }
    }

    fn apply_package_delta_filter(
        &self,
        matcher: &Matcher,
        package_root: &Path,
        user_patterns: &[String],
        kind: ResourceType,
        target: &mut ResourceMap,
        metadata: &PathMetadata,
    ) {
        if user_patterns.is_empty() {
            return;
        }
        let all_files = self.collect_manifest_files(matcher, package_root, kind);
        for (path, enabled) in
            matcher.apply_autoload_disabled_patterns(&all_files, user_patterns, package_root)
        {
            add_resource(target, &path, metadata, enabled);
        }
    }

    fn collect_manifest_files(
        &self,
        matcher: &Matcher,
        package_root: &Path,
        kind: ResourceType,
    ) -> Vec<PathBuf> {
        let manifest = read_pixy_manifest(&package_root.join("package.json"));
        if let Some(entries) = manifest
            .as_ref()
            .and_then(|manifest| manifest_entries(manifest, kind))
            .filter(|entries| !entries.is_empty())
        {
            let all_files = self.collect_files_from_manifest_entries(entries, package_root, kind);
            let manifest_patterns: Vec<String> = entries
                .iter()
                .filter(|entry| is_override_pattern(entry))
                .cloned()
                .collect();
            if manifest_patterns.is_empty() {
                return all_files;
            }
            return matcher
                .apply_patterns(&all_files, &manifest_patterns, package_root)
                .into_iter()
                .collect();
        }
        let convention_dir = package_root.join(kind.dir_name());
        if !convention_dir.exists() {
            return Vec::new();
        }
        collect_resource_files(&convention_dir, kind)
    }

    fn add_manifest_entries(
        &self,
        matcher: &Matcher,
        entries: Option<&Vec<String>>,
        root: &Path,
        kind: ResourceType,
        target: &mut ResourceMap,
        metadata: &PathMetadata,
    ) {
        let Some(entries) = entries else {
            return;
        };
        let all_files = self.collect_files_from_manifest_entries(entries, root, kind);
        let patterns: Vec<String> = entries
            .iter()
            .filter(|entry| is_override_pattern(entry))
            .cloned()
            .collect();
        let enabled = matcher.apply_patterns(&all_files, &patterns, root);
        for file in &all_files {
            if enabled.contains(file) {
                add_resource(target, file, metadata, true);
            }
        }
    }

    fn collect_files_from_manifest_entries(
        &self,
        entries: &[String],
        root: &Path,
        kind: ResourceType,
    ) -> Vec<PathBuf> {
        let mut resolved = Vec::new();
        for entry in entries.iter().filter(|entry| !is_override_pattern(entry)) {
            if has_glob_pattern(entry) {
                resolved.extend(expand_package_glob(entry, root));
            } else {
                resolved.push(join_resolved(root, entry));
            }
        }
        Self::collect_files_from_paths(&resolved, kind)
    }

    fn collect_files_from_paths(paths: &[PathBuf], kind: ResourceType) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for path in paths {
            if !path.exists() {
                continue;
            }
            let Ok(stats) = fs::metadata(path) else {
                continue;
            };
            if stats.is_file() {
                files.push(path.clone());
            } else if stats.is_dir() {
                files.extend(collect_resource_files(path, kind));
            }
        }
        files
    }

    fn resolve_local_entries(
        &self,
        matcher: &Matcher,
        entries: &[String],
        kind: ResourceType,
        target: &mut ResourceMap,
        metadata: &PathMetadata,
        base_dir: &Path,
    ) {
        if entries.is_empty() {
            return;
        }
        let (plain, patterns) = split_patterns(entries);
        let resolved_plain: Vec<PathBuf> = plain
            .iter()
            .map(|entry| self.resolve_from_base(entry, base_dir))
            .collect();
        let all_files = Self::collect_files_from_paths(&resolved_plain, kind);
        let enabled = matcher.apply_patterns(&all_files, &patterns, base_dir);
        for file in &all_files {
            add_resource(target, file, metadata, enabled.contains(file));
        }
    }

    fn add_auto_discovered_resources(
        &self,
        matcher: &Matcher,
        accumulator: &mut ResourceAccumulator,
        global_settings: &Map<String, Value>,
        project_settings: &Map<String, Value>,
        global_base_dir: &Path,
        project_base_dir: &Path,
    ) {
        let mut user_metadata =
            PathMetadata::new("auto", SourceScope::User, SourceOrigin::TopLevel);
        user_metadata.base_dir = Some(global_base_dir.to_owned());
        let mut project_metadata =
            PathMetadata::new("auto", SourceScope::Project, SourceOrigin::TopLevel);
        project_metadata.base_dir = Some(project_base_dir.to_owned());

        let user_agents_skills_dir = self.home_dir().join(".agents").join("skills");
        let project_trusted = self.settings.lock().is_project_trusted();
        let project_agents_skill_dirs: Vec<PathBuf> = if project_trusted {
            collect_ancestor_agents_skill_dirs(&self.cwd)
                .into_iter()
                .filter(|dir| !paths_equal(dir, &user_agents_skills_dir, &self.environment))
                .collect()
        } else {
            Vec::new()
        };

        let add = |accumulator: &mut ResourceAccumulator,
                   kind: ResourceType,
                   paths: Vec<PathBuf>,
                   metadata: &PathMetadata,
                   overrides: &[String],
                   base_dir: &Path| {
            let target = accumulator.target(kind);
            for path in paths {
                let enabled = matcher.is_enabled_by_overrides(&path, overrides, base_dir);
                add_resource(target, &path, metadata, enabled);
            }
        };

        let overrides = |settings: &Map<String, Value>, kind: ResourceType| {
            setting_strings(settings, kind.dir_name())
        };

        if project_trusted {
            add(
                accumulator,
                ResourceType::Extensions,
                collect_auto_extension_entries(&project_base_dir.join("extensions")),
                &project_metadata,
                &overrides(project_settings, ResourceType::Extensions),
                project_base_dir,
            );
            add(
                accumulator,
                ResourceType::Skills,
                collect_auto_skill_entries(
                    &project_base_dir.join("skills"),
                    SkillDiscoveryMode::Pixy,
                ),
                &project_metadata,
                &overrides(project_settings, ResourceType::Skills),
                project_base_dir,
            );
        }

        for agents_skills_dir in &project_agents_skill_dirs {
            let agents_base_dir = agents_skills_dir
                .parent()
                .map(Path::to_owned)
                .unwrap_or_default();
            let mut agents_metadata = project_metadata.clone();
            agents_metadata.base_dir = Some(agents_base_dir.clone());
            add(
                accumulator,
                ResourceType::Skills,
                collect_auto_skill_entries(agents_skills_dir, SkillDiscoveryMode::Agents),
                &agents_metadata,
                &overrides(project_settings, ResourceType::Skills),
                &agents_base_dir,
            );
        }

        if project_trusted {
            add(
                accumulator,
                ResourceType::Prompts,
                collect_auto_prompt_entries(&project_base_dir.join("prompts")),
                &project_metadata,
                &overrides(project_settings, ResourceType::Prompts),
                project_base_dir,
            );
            add(
                accumulator,
                ResourceType::Themes,
                collect_auto_theme_entries(&project_base_dir.join("themes")),
                &project_metadata,
                &overrides(project_settings, ResourceType::Themes),
                project_base_dir,
            );
        }

        add(
            accumulator,
            ResourceType::Extensions,
            collect_auto_extension_entries(&global_base_dir.join("extensions")),
            &user_metadata,
            &overrides(global_settings, ResourceType::Extensions),
            global_base_dir,
        );
        add(
            accumulator,
            ResourceType::Skills,
            collect_auto_skill_entries(&global_base_dir.join("skills"), SkillDiscoveryMode::Pixy),
            &user_metadata,
            &overrides(global_settings, ResourceType::Skills),
            global_base_dir,
        );

        let user_agents_base_dir = user_agents_skills_dir
            .parent()
            .map(Path::to_owned)
            .unwrap_or_default();
        let mut user_agents_metadata = user_metadata.clone();
        user_agents_metadata.base_dir = Some(user_agents_base_dir.clone());
        add(
            accumulator,
            ResourceType::Skills,
            collect_auto_skill_entries(&user_agents_skills_dir, SkillDiscoveryMode::Agents),
            &user_agents_metadata,
            &overrides(global_settings, ResourceType::Skills),
            &user_agents_base_dir,
        );
        add(
            accumulator,
            ResourceType::Prompts,
            collect_auto_prompt_entries(&global_base_dir.join("prompts")),
            &user_metadata,
            &overrides(global_settings, ResourceType::Prompts),
            global_base_dir,
        );
        add(
            accumulator,
            ResourceType::Themes,
            collect_auto_theme_entries(&global_base_dir.join("themes")),
            &user_metadata,
            &overrides(global_settings, ResourceType::Themes),
            global_base_dir,
        );
    }
}

pub fn package_manager_name(command: &str, args: &[String]) -> Option<String> {
    fn normalize(command: &str) -> String {
        let base = command
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(command)
            .to_owned();
        let lower = base.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".exe") {
            base[..base.len() - 4].to_owned()
        } else {
            base
        }
    }
    let supported = ["npm", "pnpm", "bun"];
    let direct = normalize(command);
    if let Some(separator) = args.iter().rposition(|arg| arg == "--") {
        return Some(
            args.get(separator + 1)
                .filter(|wrapped| !wrapped.is_empty())
                .map_or(direct, |wrapped| normalize(wrapped)),
        );
    }
    if supported.contains(&direct.as_str()) {
        return Some(direct);
    }
    let mut wrapped: Vec<String> = Vec::new();
    for arg in args {
        let name = normalize(arg);
        if supported.contains(&name.as_str()) && !wrapped.contains(&name) {
            wrapped.push(name);
        }
    }
    match wrapped.len() {
        0 => Some(direct),
        1 => wrapped.pop(),
        _ => None,
    }
}
