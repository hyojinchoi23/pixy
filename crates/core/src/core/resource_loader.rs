use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::future::BoxFuture;
use indexmap::IndexMap;

use super::{
    diagnostics::{CollisionResourceType, ResourceCollision, ResourceDiagnostic},
    extensions::{ExtensionAPI, ExtensionResult, ExtensionRunner, extension_factory},
    package_manager::{
        DefaultPackageManager, PackageInstallFailure, PackageManagerError, PackageManagerOptions,
        PathMetadata, ResolvedResource, SharedSettingsManager,
    },
    prompt_templates::{LoadPromptTemplatesOptions, PromptTemplate, load_prompt_templates},
    resource_support::{read_dir_entries, resolve_path},
    session_environment::SessionEnvironment,
    skills::{LoadSkillsOptions, Skill, load_skills},
    source_info::{
        BUILTIN_PATH_PREFIX, SourceInfo, SourceOrigin, SourceScope, create_source_info,
        get_resource_path_key, get_synthetic_path_source, is_synthetic_path,
    },
};
use crate::utils::{
    paths::{PathInputOptions, canonicalize_path, is_local_path, is_path_within, paths_equal},
    platform::HostPlatform,
    text::strip_bom,
};

pub type ExtensionFactoryFn = Arc<dyn Fn(ExtensionAPI) -> ExtensionResult<()> + Send + Sync>;

#[derive(Clone)]
pub struct InlineExtension {
    pub name: Option<String>,
    pub factory: ExtensionFactoryFn,
    pub builtin: bool,
    pub hidden: bool,
    pub replaceable: bool,
}

impl InlineExtension {
    pub fn anonymous(factory: ExtensionFactoryFn) -> Self {
        Self {
            name: None,
            factory,
            builtin: false,
            hidden: false,
            replaceable: false,
        }
    }

    pub fn named(name: impl Into<String>, factory: ExtensionFactoryFn) -> Self {
        Self {
            name: Some(name.into()),
            factory,
            builtin: false,
            hidden: false,
            replaceable: false,
        }
    }

    pub fn builtin(name: impl Into<String>, factory: ExtensionFactoryFn) -> Self {
        Self {
            name: Some(name.into()),
            factory,
            builtin: true,
            hidden: true,
            replaceable: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LoadedExtension {
    pub path: PathBuf,
    pub hidden: bool,
    pub replaceable: bool,
    pub tools: Vec<String>,
    pub commands: Vec<String>,
    pub flags: Vec<String>,
    pub source_info: Option<SourceInfo>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionLoadError {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionWarning {
    pub path: PathBuf,
    pub warning: String,
}

pub struct LoadExtensionsResult {
    pub runner: Arc<ExtensionRunner>,
    pub extensions: Vec<LoadedExtension>,
    pub errors: Vec<ExtensionLoadError>,
    pub warnings: Vec<ExtensionWarning>,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub source_info: Option<SourceInfo>,
    pub definition: serde_json::Value,
}

pub type ThemeLoader = Arc<dyn Fn(&Path) -> Result<Theme, String> + Send + Sync>;

pub fn load_theme_from_json_path(path: &Path) -> Result<Theme, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let definition: serde_json::Value =
        serde_json::from_str(strip_bom(&text)).map_err(|error| error.to_string())?;
    if !definition
        .get("colors")
        .is_some_and(serde_json::Value::is_object)
    {
        return Err(format!(
            "Invalid theme \"{}\": expected an object with a \"colors\" map.",
            path.display()
        ));
    }
    let name = definition
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "Invalid theme: \"name\" must be a string".to_owned())?
        .to_owned();
    Ok(Theme {
        name,
        source_path: Some(path.to_owned()),
        source_info: None,
        definition,
    })
}

#[derive(Clone, Debug, Default)]
pub struct ResourceExtensionPaths {
    pub skill_paths: Vec<(PathBuf, PathMetadata)>,
    pub prompt_paths: Vec<(PathBuf, PathMetadata)>,
    pub theme_paths: Vec<(PathBuf, PathMetadata)>,
}

pub type ProjectTrustResolver =
    Box<dyn for<'a> FnOnce(&'a LoadExtensionsResult) -> BoxFuture<'a, bool> + Send>;

#[derive(Default)]
pub struct ResourceLoaderReloadOptions {
    pub resolve_project_trust: Option<ProjectTrustResolver>,
}

#[derive(Clone, Debug, Default)]
pub struct SkillsResult {
    pub skills: Vec<Skill>,
    pub diagnostics: Vec<ResourceDiagnostic>,
}

#[derive(Clone, Debug, Default)]
pub struct PromptsResult {
    pub prompts: Vec<PromptTemplate>,
    pub diagnostics: Vec<ResourceDiagnostic>,
}

#[derive(Clone, Debug, Default)]
pub struct ThemesResult {
    pub themes: Vec<Theme>,
    pub diagnostics: Vec<ResourceDiagnostic>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextFile {
    pub path: PathBuf,
    pub content: String,
}

pub trait ResourceLoader {
    fn get_extensions(&self) -> &LoadExtensionsResult;
    fn get_skills(&self) -> SkillsResult;
    fn get_prompts(&self) -> PromptsResult;
    fn get_themes(&self) -> ThemesResult;
    fn get_agents_files(&self) -> &[ContextFile];
    fn get_system_prompt(&self) -> Option<&str>;
    fn get_system_prompt_source(&self) -> Option<&Path>;
    fn get_append_system_prompt(&self) -> &[String];
    fn get_append_system_prompt_sources(&self) -> &[PathBuf];
    fn extend_resources(&mut self, paths: ResourceExtensionPaths);
    fn reload_all(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn fork_for_reload(&self) -> Option<Box<dyn ResourceLoader + Send>> {
        None
    }
}

const HOST_PROVIDED_EXTENSION_PACKAGES: [&str; 10] = [
    "@earendil-works/pi-agent-core",
    "@earendil-works/pi-ai",
    "@earendil-works/pi-coding-agent",
    "@earendil-works/pi-tui",
    "@mariozechner/pi-agent-core",
    "@mariozechner/pi-ai",
    "@mariozechner/pi-coding-agent",
    "@mariozechner/pi-tui",
    "@sinclair/typebox",
    "typebox",
];

fn collect_extension_package_warnings(
    extension_paths: &[PathBuf],
    metadata_by_path: &IndexMap<PathBuf, PathMetadata>,
) -> Result<Vec<ExtensionWarning>, ResourceLoaderError> {
    let mut package_roots: Vec<PathBuf> = Vec::new();
    for path in extension_paths {
        if let Some(root) = metadata_by_path
            .get(path)
            .and_then(|metadata| metadata.package_root.clone())
            && !package_roots.contains(&root)
        {
            package_roots.push(root);
        }
    }
    let mut warnings = Vec::new();
    for root in package_roots {
        let package_json = root.join("package.json");
        if !package_json.exists() {
            continue;
        }
        let bytes = fs::read(&package_json).map_err(|source| ResourceLoaderError::Io {
            path: package_json.clone(),
            source,
        })?;
        let text = String::from_utf8_lossy(&bytes);
        let manifest: serde_json::Value =
            serde_json::from_str(strip_bom(&text)).map_err(|error| {
                ResourceLoaderError::InvalidManifest {
                    path: package_json.clone(),
                    message: error.to_string(),
                }
            })?;
        let Some(dependencies) = manifest
            .get("dependencies")
            .and_then(|value| value.as_object())
        else {
            continue;
        };
        let mut host: Vec<&str> = dependencies
            .keys()
            .map(String::as_str)
            .filter(|name| HOST_PROVIDED_EXTENSION_PACKAGES.contains(name))
            .collect();
        if host.is_empty() {
            continue;
        }
        host.sort_unstable();
        warnings.push(ExtensionWarning {
            path: package_json,
            warning: format!(
                "Host-provided extension packages must be declared in peerDependencies with a \"*\" range, not dependencies: {}. Installed copies can bypass the extension loader and create duplicate runtime modules.",
                host.join(", ")
            ),
        });
    }
    Ok(warnings)
}

fn describe_package_install_failure(app_name: &str, failure: &PackageInstallFailure) -> String {
    let hint = if failure.scope == SourceScope::Temporary {
        "Check the source and try again.".to_owned()
    } else {
        format!(
            "Run \"{app_name} remove {}{}\" to remove it from settings.json.",
            failure.source,
            if failure.scope == SourceScope::Project {
                " --local"
            } else {
                ""
            }
        )
    };
    format!("failed to install ({}). {hint}", failure.message)
}

pub fn format_package_install_warning(app_name: &str, failure: &PackageInstallFailure) -> String {
    format!(
        "Extension package \"{}\": {}",
        failure.source,
        describe_package_install_failure(app_name, failure)
    )
}

fn merge_extension_warnings(existing: &mut Vec<ExtensionWarning>, incoming: Vec<ExtensionWarning>) {
    let mut merged: IndexMap<PathBuf, ExtensionWarning> = IndexMap::new();
    for warning in existing.drain(..).chain(incoming) {
        merged.insert(warning.path.clone(), warning);
    }
    *existing = merged.into_values().collect();
}

#[derive(Debug, thiserror::Error)]
pub enum ResourceLoaderError {
    #[error("{0}")]
    Package(#[from] PackageManagerError),
    #[error("Failed to read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{message}")]
    InvalidManifest { path: PathBuf, message: String },
    #[error("{0}")]
    Settings(#[from] super::settings_manager::SettingsFailure),
}

type SkillsOverride = Arc<dyn Fn(SkillsResult) -> SkillsResult + Send + Sync>;
type PromptsOverride = Arc<dyn Fn(PromptsResult) -> PromptsResult + Send + Sync>;
type ThemesOverride = Arc<dyn Fn(ThemesResult) -> ThemesResult + Send + Sync>;
type AgentsFilesOverride = Arc<dyn Fn(Vec<ContextFile>) -> Vec<ContextFile> + Send + Sync>;
type SystemPromptOverride = Arc<dyn Fn(Option<String>) -> Option<String> + Send + Sync>;
type AppendSystemPromptOverride = Arc<dyn Fn(Vec<String>) -> Vec<String> + Send + Sync>;
type ExtensionsOverride = Arc<dyn Fn(LoadExtensionsResult) -> LoadExtensionsResult + Send + Sync>;

#[derive(Clone, Default)]
pub struct DefaultResourceLoaderOptions {
    pub additional_extension_paths: Vec<String>,
    pub additional_skill_paths: Vec<String>,
    pub additional_prompt_template_paths: Vec<String>,
    pub additional_theme_paths: Vec<String>,
    pub extension_factories: Vec<InlineExtension>,
    pub no_extensions: bool,
    pub disabled_builtin_extensions: Vec<String>,
    pub no_skills: bool,
    pub no_prompt_templates: bool,
    pub no_themes: bool,
    pub no_context_files: bool,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<Vec<String>>,
    pub theme_loader: Option<ThemeLoader>,
    pub extensions_override: Option<ExtensionsOverride>,
    pub skills_override: Option<SkillsOverride>,
    pub prompts_override: Option<PromptsOverride>,
    pub themes_override: Option<ThemesOverride>,
    pub agents_files_override: Option<AgentsFilesOverride>,
    pub system_prompt_override: Option<SystemPromptOverride>,
    pub append_system_prompt_override: Option<AppendSystemPromptOverride>,
}

struct Candidate {
    path: PathBuf,
    factory: ExtensionFactoryFn,
    hidden: bool,
    replaceable: bool,
}

struct ProbedNames {
    tools: Vec<String>,
    commands: Vec<String>,
    flags: Vec<String>,
}

fn probe_names(
    environment: &SessionEnvironment,
    candidate: &Candidate,
) -> Result<ProbedNames, String> {
    let scratch = ExtensionRunner::new(environment.clone());
    let factory = candidate.factory.clone();
    scratch.register_extension(candidate.path.clone(), move |api| factory(api))?;
    Ok(ProbedNames {
        tools: scratch
            .get_all_registered_tools()
            .iter()
            .map(|tool| tool.definition.name().to_owned())
            .collect(),
        commands: scratch
            .get_registered_commands()
            .iter()
            .map(|command| command.command.name.clone())
            .collect(),
        flags: scratch.get_flags().keys().cloned().collect(),
    })
}

struct Probed {
    candidate: Candidate,
    names: ProbedNames,
}

fn names_of(names: &ProbedNames) -> Vec<String> {
    names
        .tools
        .iter()
        .map(|name| format!("tool:{name}"))
        .chain(names.commands.iter().map(|name| format!("command:{name}")))
        .chain(names.flags.iter().map(|name| format!("flag:{name}")))
        .collect()
}

fn omit_replaced(probed: Vec<Probed>, warnings: &mut Vec<ExtensionWarning>) -> Vec<Probed> {
    let mut taken: IndexMap<String, PathBuf> = IndexMap::new();
    for entry in probed.iter().filter(|entry| !entry.candidate.replaceable) {
        for name in names_of(&entry.names) {
            taken.insert(name, entry.candidate.path.clone());
        }
    }
    let mut kept = Vec::new();
    for entry in probed {
        if !entry.candidate.replaceable {
            kept.push(entry);
            continue;
        }
        let replacement = names_of(&entry.names)
            .into_iter()
            .find_map(|name| taken.get(&name).map(|owner| (name, owner.clone())));
        let Some((name, owner)) = replacement else {
            kept.push(entry);
            continue;
        };
        let path_text = entry.candidate.path.to_string_lossy().into_owned();
        if let Some(builtin_name) = path_text.strip_prefix(BUILTIN_PATH_PREFIX) {
            let (kind, raw) = name.split_once(':').unwrap_or(("", &name));
            let registered = match kind {
                "command" => format!("/{raw}"),
                "flag" => format!("--{raw}"),
                _ => raw.to_owned(),
            };
            warnings.push(ExtensionWarning {
                path: entry.candidate.path.clone(),
                warning: format!(
                    "Extension {} registers {kind} `{registered}`, so built-in extension `{builtin_name}` was not loaded. To use `{builtin_name}`, run `pi config` and make sure it is enabled under Built-in extensions, then disable or remove the existing extension. We recommend only having one or the other loaded at a time.",
                    owner.display()
                ),
            });
        }
    }
    kept
}

struct ExtensionBuild {
    runner: Arc<ExtensionRunner>,
    extensions: Vec<LoadedExtension>,
    errors: Vec<ExtensionLoadError>,
    warnings: Vec<ExtensionWarning>,
}

fn build_extension_set(
    environment: &SessionEnvironment,
    candidates: Vec<Candidate>,
) -> ExtensionBuild {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut probed = Vec::new();
    for candidate in candidates {
        match probe_names(environment, &candidate) {
            Ok(names) => probed.push(Probed { candidate, names }),
            Err(message) => errors.push(ExtensionLoadError {
                path: candidate.path.clone(),
                error: if message.is_empty() {
                    "failed to load extension".to_owned()
                } else {
                    message
                },
            }),
        }
    }
    let probed = omit_replaced(probed, &mut warnings);
    let runner = Arc::new(ExtensionRunner::new(environment.clone()));
    let mut extensions = Vec::new();
    for entry in probed {
        let factory = entry.candidate.factory.clone();
        match runner.register_extension(entry.candidate.path.clone(), move |api| factory(api)) {
            Ok(()) => extensions.push(LoadedExtension {
                path: entry.candidate.path.clone(),
                hidden: entry.candidate.hidden,
                replaceable: entry.candidate.replaceable,
                tools: entry.names.tools,
                commands: entry.names.commands,
                flags: entry.names.flags,
                source_info: None,
            }),
            Err(message) => errors.push(ExtensionLoadError {
                path: entry.candidate.path.clone(),
                error: message,
            }),
        }
    }
    ExtensionBuild {
        runner,
        extensions,
        errors,
        warnings,
    }
}

fn detect_extension_conflicts(extensions: &[LoadedExtension]) -> Vec<ExtensionLoadError> {
    let mut conflicts = Vec::new();
    let mut tool_owners: IndexMap<&str, &Path> = IndexMap::new();
    let mut flag_owners: IndexMap<&str, &Path> = IndexMap::new();
    for extension in extensions {
        for tool in &extension.tools {
            match tool_owners.get(tool.as_str()) {
                Some(owner) if *owner != extension.path.as_path() => {
                    conflicts.push(ExtensionLoadError {
                        path: extension.path.clone(),
                        error: format!("Tool \"{tool}\" conflicts with {}", owner.display()),
                    });
                }
                _ => {
                    tool_owners.insert(tool, &extension.path);
                }
            }
        }
        for flag in &extension.flags {
            match flag_owners.get(flag.as_str()) {
                Some(owner) if *owner != extension.path.as_path() => {
                    conflicts.push(ExtensionLoadError {
                        path: extension.path.clone(),
                        error: format!("Flag \"--{flag}\" conflicts with {}", owner.display()),
                    });
                }
                _ => {
                    flag_owners.insert(flag, &extension.path);
                }
            }
        }
    }
    conflicts
}

const CONTEXT_FILE_CANDIDATES: [&str; 5] = [
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "CLAUDE.md",
    "CLAUDE.MD",
];

fn load_context_file_from_dir(dir: &Path) -> Option<ContextFile> {
    for name in CONTEXT_FILE_CANDIDATES {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        match fs::metadata(&path) {
            Ok(metadata) if !metadata.is_file() => continue,
            Err(error) => {
                eprintln!("Warning: Could not read {}: {error}", path.display());
                continue;
            }
            Ok(_) => {}
        }
        match fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                return Some(ContextFile {
                    path,
                    content: strip_bom(&text).to_owned(),
                });
            }
            Err(error) => eprintln!("Warning: Could not read {}: {error}", path.display()),
        }
    }
    None
}

struct GitPaths {
    repo_dir: PathBuf,
    common_git_dir: PathBuf,
}

fn find_git_paths(cwd: &Path) -> Option<GitPaths> {
    let mut dir = cwd.to_owned();
    loop {
        let git_path = dir.join(".git");
        if git_path.exists() {
            let metadata = fs::metadata(&git_path).ok()?;
            if metadata.is_file() {
                let content = fs::read_to_string(&git_path).ok()?;
                let content = content.trim();
                let Some(target) = content.strip_prefix("gitdir: ") else {
                    dir = dir.parent()?.to_owned();
                    continue;
                };
                let git_dir = crate::utils::paths::normalize_components(&dir.join(target.trim()));
                if !git_dir.join("HEAD").exists() {
                    return None;
                }
                let common_file = git_dir.join("commondir");
                let common = if common_file.exists() {
                    crate::utils::paths::normalize_components(
                        &git_dir.join(fs::read_to_string(&common_file).ok()?.trim()),
                    )
                } else {
                    git_dir
                };
                return Some(GitPaths {
                    repo_dir: dir,
                    common_git_dir: common,
                });
            }
            if metadata.is_dir() {
                if !git_path.join("HEAD").exists() {
                    return None;
                }
                return Some(GitPaths {
                    repo_dir: dir,
                    common_git_dir: git_path,
                });
            }
            return None;
        }
        dir = dir.parent()?.to_owned();
    }
}

fn find_shadowed_context_file(environment: &SessionEnvironment, cwd: &Path) -> Option<PathBuf> {
    let git = find_git_paths(cwd)?;
    let common_git_dir = canonicalize_path(&git.common_git_dir);
    let worktree_root = canonicalize_path(&git.repo_dir);
    let main_repo_root = common_git_dir.parent()?.to_owned();
    if !is_path_within(
        HostPlatform::current(),
        &main_repo_root.to_string_lossy(),
        &worktree_root.to_string_lossy(),
        &environment.cwd().to_string_lossy(),
    ) || paths_equal(&worktree_root, &main_repo_root, environment)
    {
        return None;
    }
    if !paths_equal(
        &canonicalize_path(&main_repo_root.join(".git")),
        &common_git_dir,
        environment,
    ) {
        return None;
    }
    let context = load_context_file_from_dir(&worktree_root)?;
    Some(main_repo_root.join(context.path.file_name()?))
}

pub fn load_project_context_files(
    environment: &SessionEnvironment,
    cwd: &Path,
    agent_dir: &Path,
) -> Vec<ContextFile> {
    let resolved_cwd = resolve_path(
        environment,
        &cwd.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let resolved_agent_dir = resolve_path(
        environment,
        &agent_dir.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let mut context_files = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    if let Some(global) = load_context_file_from_dir(&resolved_agent_dir) {
        seen.insert(global.path.clone());
        context_files.push(global);
    }
    let mut ancestors: Vec<ContextFile> = Vec::new();
    let shadowed = find_shadowed_context_file(environment, &resolved_cwd);
    let mut current = resolved_cwd;
    loop {
        if let Some(file) = load_context_file_from_dir(&current) {
            let is_shadowed = shadowed.as_ref().is_some_and(|shadowed| {
                file.path.file_name().is_some_and(|name| {
                    paths_equal(
                        &canonicalize_path(&current).join(name),
                        shadowed,
                        environment,
                    )
                })
            });
            if !is_shadowed && !seen.contains(&file.path) {
                seen.insert(file.path.clone());
                ancestors.insert(0, file);
            }
        }
        match current.parent() {
            Some(parent) => current = parent.to_owned(),
            None => break,
        }
    }
    context_files.extend(ancestors);
    context_files
}

fn read_prompt_source(input: &str, path: &Path, description: &str) -> String {
    match fs::read(path) {
        Ok(bytes) => strip_bom(&String::from_utf8_lossy(&bytes)).to_owned(),
        Err(error) => {
            eprintln!("Warning: Could not read {description} file {input}: {error}");
            input.to_owned()
        }
    }
}

type PathMetadataMap = IndexMap<PathBuf, PathMetadata>;

pub struct DefaultResourceLoader {
    environment: SessionEnvironment,
    cwd: PathBuf,
    agent_dir: PathBuf,
    settings: SharedSettingsManager,
    package_manager: DefaultPackageManager,
    options: DefaultResourceLoaderOptions,
    inline_extensions: Vec<InlineExtension>,
    builtin_extensions: IndexMap<String, InlineExtension>,
    disabled_builtin_extensions: HashSet<String>,
    theme_loader: ThemeLoader,
    extensions_result: LoadExtensionsResult,
    skills: Vec<Skill>,
    skill_diagnostics: Vec<ResourceDiagnostic>,
    prompts: Vec<PromptTemplate>,
    prompt_diagnostics: Vec<ResourceDiagnostic>,
    themes: Vec<Theme>,
    theme_diagnostics: Vec<ResourceDiagnostic>,
    agents_files: Vec<ContextFile>,
    system_prompt: Option<String>,
    system_prompt_source_path: Option<PathBuf>,
    append_system_prompt: Vec<String>,
    append_system_prompt_source_paths: Vec<PathBuf>,
    last_skill_paths: Vec<PathBuf>,
    last_prompt_paths: Vec<PathBuf>,
    last_theme_paths: Vec<PathBuf>,
    extension_skill_source_infos: IndexMap<PathBuf, SourceInfo>,
    extension_prompt_source_infos: IndexMap<PathBuf, SourceInfo>,
    extension_theme_source_infos: IndexMap<PathBuf, SourceInfo>,
    resource_metadata_by_path: PathMetadataMap,
    pre_trust_factories: parking_lot::Mutex<IndexMap<PathBuf, ExtensionFactoryFn>>,
}

impl DefaultResourceLoader {
    pub fn new(
        environment: &SessionEnvironment,
        cwd: &Path,
        agent_dir: &Path,
        settings: SharedSettingsManager,
        mut options: DefaultResourceLoaderOptions,
    ) -> Self {
        let cwd = resolve_path(
            environment,
            &cwd.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        let agent_dir = resolve_path(
            environment,
            &agent_dir.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        let factories = std::mem::take(&mut options.extension_factories);
        let (builtin, inline): (Vec<_>, Vec<_>) =
            factories.into_iter().partition(|input| input.builtin);
        let builtin_extensions: IndexMap<String, InlineExtension> = builtin
            .into_iter()
            .map(|input| (input.name.clone().unwrap_or_default(), input))
            .collect();
        let package_manager = DefaultPackageManager::new(PackageManagerOptions {
            environment: environment.clone(),
            cwd: cwd.clone(),
            agent_dir: agent_dir.clone(),
            settings_manager: settings.clone(),
            builtin_extensions: builtin_extensions.keys().cloned().collect(),
        });
        let disabled = options
            .disabled_builtin_extensions
            .iter()
            .cloned()
            .collect();
        let theme_loader = options
            .theme_loader
            .clone()
            .unwrap_or_else(|| Arc::new(|path: &Path| load_theme_from_json_path(path)));
        Self {
            environment: environment.clone(),
            cwd,
            agent_dir,
            settings,
            package_manager,
            inline_extensions: inline,
            builtin_extensions,
            disabled_builtin_extensions: disabled,
            theme_loader,
            extensions_result: LoadExtensionsResult {
                runner: Arc::new(ExtensionRunner::new(environment.clone())),
                extensions: Vec::new(),
                errors: Vec::new(),
                warnings: Vec::new(),
            },
            options,
            skills: Vec::new(),
            skill_diagnostics: Vec::new(),
            prompts: Vec::new(),
            prompt_diagnostics: Vec::new(),
            themes: Vec::new(),
            theme_diagnostics: Vec::new(),
            agents_files: Vec::new(),
            system_prompt: None,
            system_prompt_source_path: None,
            append_system_prompt: Vec::new(),
            append_system_prompt_source_paths: Vec::new(),
            last_skill_paths: Vec::new(),
            last_prompt_paths: Vec::new(),
            last_theme_paths: Vec::new(),
            extension_skill_source_infos: IndexMap::new(),
            extension_prompt_source_infos: IndexMap::new(),
            extension_theme_source_infos: IndexMap::new(),
            resource_metadata_by_path: IndexMap::new(),
            pre_trust_factories: parking_lot::Mutex::default(),
        }
    }

    pub fn package_manager(&self) -> &DefaultPackageManager {
        &self.package_manager
    }

    fn config_dir_name(&self) -> String {
        self.environment.app_config().config_dir_name().to_owned()
    }

    fn resolve_resource_path(&self, path: &Path) -> PathBuf {
        if is_synthetic_path(path) {
            path.to_owned()
        } else {
            resolve_path(
                &self.environment,
                &path.to_string_lossy(),
                Some(&self.cwd),
                &PathInputOptions {
                    trim: true,
                    ..Default::default()
                },
            )
        }
    }

    fn merge_paths(&self, primary: &[PathBuf], additional: &[String]) -> Vec<PathBuf> {
        let mut merged = Vec::new();
        let mut seen = HashSet::new();
        for path in primary
            .iter()
            .cloned()
            .chain(additional.iter().map(PathBuf::from))
        {
            let resolved = self.resolve_resource_path(&path);
            if seen.insert(get_resource_path_key(&resolved)) {
                merged.push(resolved);
            }
        }
        merged
    }

    fn normalize_extension_paths(
        &self,
        entries: Vec<(PathBuf, PathMetadata)>,
    ) -> Vec<(PathBuf, PathMetadata)> {
        entries
            .into_iter()
            .map(|(path, mut metadata)| {
                if let Some(base_dir) = metadata.base_dir.take() {
                    metadata.base_dir = Some(self.resolve_resource_path(&base_dir));
                }
                (self.resolve_resource_path(&path), metadata)
            })
            .collect()
    }

    pub fn extend_resources_with(&mut self, paths: ResourceExtensionPaths) {
        let skill_paths = self.normalize_extension_paths(paths.skill_paths);
        let prompt_paths = self.normalize_extension_paths(paths.prompt_paths);
        let theme_paths = self.normalize_extension_paths(paths.theme_paths);
        for (path, metadata) in &skill_paths {
            self.extension_skill_source_infos
                .insert(path.clone(), create_source_info(path, metadata));
        }
        for (path, metadata) in &prompt_paths {
            self.extension_prompt_source_infos
                .insert(path.clone(), create_source_info(path, metadata));
        }
        for (path, metadata) in &theme_paths {
            self.extension_theme_source_infos
                .insert(path.clone(), create_source_info(path, metadata));
        }
        let metadata = self.resource_metadata_by_path.clone();
        if !skill_paths.is_empty() {
            let added: Vec<String> = skill_paths
                .iter()
                .map(|(path, _)| path.to_string_lossy().into_owned())
                .collect();
            self.last_skill_paths = self.merge_paths(&self.last_skill_paths, &added);
            self.update_skills_from_paths(&self.last_skill_paths.clone(), &metadata);
        }
        if !prompt_paths.is_empty() {
            let added: Vec<String> = prompt_paths
                .iter()
                .map(|(path, _)| path.to_string_lossy().into_owned())
                .collect();
            self.last_prompt_paths = self.merge_paths(&self.last_prompt_paths, &added);
            self.update_prompts_from_paths(&self.last_prompt_paths.clone(), &metadata);
        }
        if !theme_paths.is_empty() {
            let added: Vec<String> = theme_paths
                .iter()
                .map(|(path, _)| path.to_string_lossy().into_owned())
                .collect();
            self.last_theme_paths = self.merge_paths(&self.last_theme_paths, &added);
            self.update_themes_from_paths(&self.last_theme_paths.clone(), &metadata);
        }
    }

    fn extension_candidates(
        &self,
        paths: &[PathBuf],
        errors: &mut Vec<ExtensionLoadError>,
        remember: bool,
    ) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        let options = PathInputOptions {
            normalize_unicode_spaces: true,
            ..PathInputOptions::default()
        };
        let (builtin_paths, file_paths): (Vec<&PathBuf>, Vec<&PathBuf>) = paths
            .iter()
            .partition(|path| path.to_string_lossy().starts_with(BUILTIN_PATH_PREFIX));
        for path in file_paths.into_iter().chain(builtin_paths) {
            let text = path.to_string_lossy();
            let Some(name) = text.strip_prefix(BUILTIN_PATH_PREFIX) else {
                let resolved = resolve_path(&self.environment, &text, Some(&self.cwd), &options);
                candidates.push(Candidate {
                    path: path.clone(),
                    factory: {
                        let mut kept = self.pre_trust_factories.lock();
                        if remember {
                            let factory =
                                extension_factory(resolved.clone(), self.environment.clone());
                            kept.insert(resolved, factory.clone());
                            factory
                        } else {
                            kept.shift_remove(&resolved).unwrap_or_else(|| {
                                extension_factory(resolved, self.environment.clone())
                            })
                        }
                    },
                    hidden: false,
                    replaceable: false,
                });
                continue;
            };
            match self.builtin_extensions.get(name) {
                Some(builtin) => candidates.push(Candidate {
                    path: path.clone(),
                    factory: builtin.factory.clone(),
                    hidden: true,
                    replaceable: builtin.replaceable,
                }),
                None => errors.push(ExtensionLoadError {
                    path: path.clone(),
                    error: format!("Unknown built-in extension: {}", path.display()),
                }),
            }
        }
        for (index, input) in self.inline_extensions.iter().enumerate() {
            let label = input
                .name
                .clone()
                .unwrap_or_else(|| (index + 1).to_string());
            candidates.push(Candidate {
                path: PathBuf::from(format!("<inline:{label}>")),
                factory: input.factory.clone(),
                hidden: input.name.is_some() && input.hidden,
                replaceable: input.name.is_some() && input.replaceable,
            });
        }
        candidates
    }

    fn assemble_extension_result(
        &self,
        paths: Vec<PathBuf>,
        mut warnings: Vec<ExtensionWarning>,
        remember: bool,
    ) -> LoadExtensionsResult {
        let mut errors = Vec::new();
        let candidates = self.extension_candidates(&paths, &mut errors, remember);
        let build = build_extension_set(&self.environment, candidates);
        errors.extend(build.errors);
        merge_extension_warnings(&mut warnings, build.warnings);
        errors.extend(detect_extension_conflicts(&build.extensions));
        LoadExtensionsResult {
            runner: build.runner,
            extensions: build.extensions,
            errors,
            warnings,
        }
    }

    fn install_warnings(&self, failures: &[&[PackageInstallFailure]]) -> Vec<ExtensionWarning> {
        let app_name = self.environment.app_config().app_name().to_owned();
        failures
            .iter()
            .flat_map(|entries| entries.iter())
            .map(|failure| ExtensionWarning {
                path: PathBuf::from(&failure.source),
                warning: describe_package_install_failure(&app_name, failure),
            })
            .collect()
    }

    fn load_current_extension_set(&self) -> Result<LoadExtensionsResult, ResourceLoaderError> {
        let resolved = self.package_manager.resolve()?;
        let cli = self.package_manager.resolve_extension_sources(
            &self.options.additional_extension_paths,
            false,
            true,
        )?;
        let enabled: Vec<PathBuf> = resolved
            .extensions
            .iter()
            .filter(|resource| resource.enabled)
            .map(|resource| resource.path.clone())
            .collect();
        let cli_enabled: Vec<PathBuf> = cli
            .extensions
            .iter()
            .filter(|resource| resource.enabled)
            .map(|resource| resource.path.clone())
            .collect();
        let merged = if self.options.no_extensions {
            cli_enabled
        } else {
            self.merge_paths(
                &cli_enabled,
                &enabled
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            )
        };
        let file_paths: Vec<PathBuf> = merged
            .into_iter()
            .filter(|path| !path.to_string_lossy().starts_with(BUILTIN_PATH_PREFIX))
            .collect();
        let metadata: PathMetadataMap = resolved
            .extensions
            .iter()
            .chain(&cli.extensions)
            .map(|resource| (resource.path.clone(), resource.metadata.clone()))
            .collect();
        let mut warnings = collect_extension_package_warnings(&file_paths, &metadata)?;
        warnings
            .extend(self.install_warnings(&[&resolved.install_failures, &cli.install_failures]));
        let mut merged_warnings = Vec::new();
        merge_extension_warnings(&mut merged_warnings, warnings);
        Ok(self.assemble_extension_result(file_paths, merged_warnings, true))
    }

    async fn run_project_trust_pass(
        &mut self,
        resolver: ProjectTrustResolver,
    ) -> Result<(), ResourceLoaderError> {
        {
            let mut settings = self.settings.lock();
            settings.set_project_trusted(false);
            settings.reload();
        }
        let pre_trust = self.load_current_extension_set()?;
        let trusted = resolver(&pre_trust).await;
        self.settings.lock().set_project_trusted(trusted);
        Ok(())
    }

    pub async fn reload(
        &mut self,
        reload_options: ResourceLoaderReloadOptions,
    ) -> Result<(), ResourceLoaderError> {
        self.pre_trust_factories.lock().clear();
        if let Some(resolver) = reload_options.resolve_project_trust {
            self.run_project_trust_pass(resolver).await?;
        }

        self.settings.lock().reload();
        let resolved = self.package_manager.resolve()?;
        let cli = self.package_manager.resolve_extension_sources(
            &self.options.additional_extension_paths,
            false,
            true,
        )?;
        let install_warnings =
            self.install_warnings(&[&resolved.install_failures, &cli.install_failures]);

        let mut metadata_by_path: PathMetadataMap = IndexMap::new();
        self.extension_skill_source_infos = IndexMap::new();
        self.extension_prompt_source_infos = IndexMap::new();
        self.extension_theme_source_infos = IndexMap::new();

        let mut enabled_paths = |resources: &[ResolvedResource]| -> Vec<PathBuf> {
            for resource in resources {
                if !metadata_by_path.contains_key(&resource.path) {
                    metadata_by_path.insert(resource.path.clone(), resource.metadata.clone());
                }
            }
            resources
                .iter()
                .filter(|resource| resource.enabled)
                .map(|resource| resource.path.clone())
                .collect()
        };
        let enabled_extensions = enabled_paths(&resolved.extensions);
        let enabled_skill_resources: Vec<ResolvedResource> = {
            enabled_paths(&resolved.skills);
            resolved
                .skills
                .iter()
                .filter(|resource| resource.enabled)
                .cloned()
                .collect()
        };
        let enabled_prompts = enabled_paths(&resolved.prompts);
        let enabled_themes = enabled_paths(&resolved.themes);

        let enabled_skills: Vec<PathBuf> = enabled_skill_resources
            .iter()
            .map(|resource| Self::map_skill_path(resource, &mut metadata_by_path))
            .collect();

        for resource in cli.extensions.iter().chain(&cli.skills) {
            if !metadata_by_path.contains_key(&resource.path) {
                metadata_by_path.insert(
                    resource.path.clone(),
                    PathMetadata::new("cli", SourceScope::Temporary, SourceOrigin::TopLevel),
                );
            }
        }

        let mut enabled_paths = |resources: &[ResolvedResource]| -> Vec<PathBuf> {
            for resource in resources {
                if !metadata_by_path.contains_key(&resource.path) {
                    metadata_by_path.insert(resource.path.clone(), resource.metadata.clone());
                }
            }
            resources
                .iter()
                .filter(|resource| resource.enabled)
                .map(|resource| resource.path.clone())
                .collect()
        };
        let cli_enabled_extensions = enabled_paths(&cli.extensions);
        let cli_enabled_skills = enabled_paths(&cli.skills);
        let cli_enabled_prompts = enabled_paths(&cli.prompts);
        let cli_enabled_themes = enabled_paths(&cli.themes);

        let as_strings = |paths: &[PathBuf]| -> Vec<String> {
            paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        };

        let merged_extensions = if self.options.no_extensions {
            cli_enabled_extensions.clone()
        } else {
            self.merge_paths(&cli_enabled_extensions, &as_strings(&enabled_extensions))
        };
        let extension_paths: Vec<PathBuf> = merged_extensions
            .into_iter()
            .filter(|path| {
                let text = path.to_string_lossy();
                match text.strip_prefix(BUILTIN_PATH_PREFIX) {
                    Some(name) => !self.disabled_builtin_extensions.contains(name),
                    None => true,
                }
            })
            .collect();

        let mut warnings = collect_extension_package_warnings(&extension_paths, &metadata_by_path)?;
        warnings.extend(install_warnings);
        let mut merged_warnings = Vec::new();
        merge_extension_warnings(&mut merged_warnings, warnings);
        let mut extensions_result =
            self.assemble_extension_result(extension_paths, merged_warnings, false);
        self.pre_trust_factories.lock().clear();
        for path in &self.options.additional_extension_paths {
            if is_local_path(path) {
                let resolved = self.resolve_resource_path(Path::new(path));
                if !resolved.exists() {
                    extensions_result.errors.push(ExtensionLoadError {
                        path: resolved.clone(),
                        error: format!("Extension path does not exist: {}", resolved.display()),
                    });
                }
            }
        }
        if let Some(override_fn) = self.options.extensions_override.clone() {
            extensions_result = override_fn(extensions_result);
        }
        self.extensions_result = extensions_result;
        self.apply_extension_source_info(&metadata_by_path);

        let skill_paths = if self.options.no_skills {
            self.merge_paths(&cli_enabled_skills, &self.options.additional_skill_paths)
        } else {
            let mut primary = cli_enabled_skills.clone();
            primary.extend(enabled_skills);
            self.merge_paths(&primary, &self.options.additional_skill_paths)
        };
        self.last_skill_paths = skill_paths.clone();
        self.update_skills_from_paths(&skill_paths, &metadata_by_path);
        for path in &self.options.additional_skill_paths.clone() {
            if is_local_path(path) {
                let resolved = self.resolve_resource_path(Path::new(path));
                if !resolved.exists()
                    && !self
                        .skill_diagnostics
                        .iter()
                        .any(|diagnostic| diagnostic.path.as_ref() == Some(&resolved))
                {
                    self.skill_diagnostics.push(ResourceDiagnostic::error(
                        "Skill path does not exist",
                        resolved,
                    ));
                }
            }
        }

        let prompt_paths = if self.options.no_prompt_templates {
            self.merge_paths(
                &cli_enabled_prompts,
                &self.options.additional_prompt_template_paths,
            )
        } else {
            let mut primary = cli_enabled_prompts.clone();
            primary.extend(enabled_prompts);
            self.merge_paths(&primary, &self.options.additional_prompt_template_paths)
        };
        self.last_prompt_paths = prompt_paths.clone();
        self.update_prompts_from_paths(&prompt_paths, &metadata_by_path);
        for path in &self.options.additional_prompt_template_paths.clone() {
            if is_local_path(path) {
                let resolved = self.resolve_resource_path(Path::new(path));
                if !resolved.exists()
                    && !self
                        .prompt_diagnostics
                        .iter()
                        .any(|diagnostic| diagnostic.path.as_ref() == Some(&resolved))
                {
                    self.prompt_diagnostics.push(ResourceDiagnostic::error(
                        "Prompt template path does not exist",
                        resolved,
                    ));
                }
            }
        }

        let theme_paths = if self.options.no_themes {
            self.merge_paths(&cli_enabled_themes, &self.options.additional_theme_paths)
        } else {
            let mut primary = cli_enabled_themes.clone();
            primary.extend(enabled_themes);
            self.merge_paths(&primary, &self.options.additional_theme_paths)
        };
        self.last_theme_paths = theme_paths.clone();
        self.update_themes_from_paths(&theme_paths, &metadata_by_path);
        for path in &self.options.additional_theme_paths.clone() {
            let resolved = self.resolve_resource_path(Path::new(path));
            if !resolved.exists()
                && !self
                    .theme_diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.path.as_ref() == Some(&resolved))
            {
                self.theme_diagnostics.push(ResourceDiagnostic::error(
                    "Theme path does not exist",
                    resolved,
                ));
            }
        }
        self.resource_metadata_by_path = metadata_by_path;

        let mut agents_files = if self.options.no_context_files {
            Vec::new()
        } else {
            load_project_context_files(&self.environment, &self.cwd, &self.agent_dir)
        };
        if let Some(override_fn) = &self.options.agents_files_override {
            agents_files = override_fn(agents_files);
        }
        self.agents_files = agents_files;

        let system_prompt_source = self.options.system_prompt.clone().or_else(|| {
            self.discover_prompt_file("SYSTEM.md")
                .map(|path| path.to_string_lossy().into_owned())
        });
        let system_prompt_path = system_prompt_source
            .as_deref()
            .filter(|source| !source.is_empty())
            .map(|source| self.resolve_resource_path_plain(source))
            .filter(|path| path.exists());
        let base_system_prompt = match (&system_prompt_source, &system_prompt_path) {
            (Some(source), Some(path)) => Some(read_prompt_source(source, path, "system prompt")),
            (Some(source), None) => Some(source.clone()).filter(|source| !source.is_empty()),
            (None, _) => None,
        };
        self.system_prompt = match &self.options.system_prompt_override {
            Some(override_fn) => override_fn(base_system_prompt),
            None => base_system_prompt,
        };
        self.system_prompt_source_path = system_prompt_path;

        let append_sources: Vec<String> = match &self.options.append_system_prompt {
            Some(sources) => sources.clone(),
            None => self
                .discover_prompt_file("APPEND_SYSTEM.md")
                .map(|path| vec![path.to_string_lossy().into_owned()])
                .unwrap_or_default(),
        };
        let append_paths: Vec<Option<PathBuf>> = append_sources
            .iter()
            .map(|source| {
                (!source.is_empty())
                    .then(|| self.resolve_resource_path_plain(source))
                    .filter(|path| path.exists())
            })
            .collect();
        let base_append: Vec<String> = append_sources
            .iter()
            .zip(&append_paths)
            .filter(|(source, _)| !source.is_empty())
            .map(|(source, path)| match path {
                Some(path) => read_prompt_source(source, path, "append system prompt"),
                None => source.clone(),
            })
            .collect();
        self.append_system_prompt = match &self.options.append_system_prompt_override {
            Some(override_fn) => override_fn(base_append),
            None => base_append,
        };
        self.append_system_prompt_source_paths = append_paths.into_iter().flatten().collect();
        Ok(())
    }

    fn resolve_resource_path_plain(&self, source: &str) -> PathBuf {
        resolve_path(
            &self.environment,
            source,
            None,
            &PathInputOptions::default(),
        )
    }

    fn discover_prompt_file(&self, name: &str) -> Option<PathBuf> {
        let project = self.cwd.join(self.config_dir_name()).join(name);
        if self.settings.lock().is_project_trusted() && project.exists() {
            return Some(project);
        }
        let global = self.agent_dir.join(name);
        global.exists().then_some(global)
    }

    fn map_skill_path(
        resource: &ResolvedResource,
        metadata_by_path: &mut PathMetadataMap,
    ) -> PathBuf {
        if resource.metadata.source != "auto" && resource.metadata.origin != SourceOrigin::Package {
            return resource.path.clone();
        }
        if !fs::metadata(&resource.path).is_ok_and(|metadata| metadata.is_dir()) {
            return resource.path.clone();
        }
        let skill_file = resource.path.join("SKILL.md");
        if skill_file.exists() {
            if !metadata_by_path.contains_key(&skill_file) {
                metadata_by_path.insert(skill_file.clone(), resource.metadata.clone());
            }
            return skill_file;
        }
        resource.path.clone()
    }

    fn update_skills_from_paths(
        &mut self,
        skill_paths: &[PathBuf],
        metadata_by_path: &PathMetadataMap,
    ) {
        let loaded = if self.options.no_skills && skill_paths.is_empty() {
            SkillsResult::default()
        } else {
            let result = load_skills(
                &self.environment,
                &LoadSkillsOptions {
                    cwd: self.cwd.clone(),
                    agent_dir: self.agent_dir.clone(),
                    skill_paths: skill_paths
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect(),
                    include_defaults: false,
                },
            );
            SkillsResult {
                skills: result.skills,
                diagnostics: result.diagnostics,
            }
        };
        let resolved = match &self.options.skills_override {
            Some(override_fn) => override_fn(loaded),
            None => loaded,
        };
        self.skills = resolved
            .skills
            .into_iter()
            .map(|mut skill| {
                skill.source_info = self
                    .find_source_info_for_path(
                        &skill.file_path,
                        Some(&self.extension_skill_source_infos),
                        Some(metadata_by_path),
                    )
                    .unwrap_or(skill.source_info);
                skill
            })
            .collect();
        self.skill_diagnostics = resolved.diagnostics;
    }

    fn update_prompts_from_paths(
        &mut self,
        prompt_paths: &[PathBuf],
        metadata_by_path: &PathMetadataMap,
    ) {
        let loaded = if self.options.no_prompt_templates && prompt_paths.is_empty() {
            PromptsResult::default()
        } else {
            let loaded = load_prompt_templates(
                &self.environment,
                &LoadPromptTemplatesOptions {
                    cwd: self.cwd.clone(),
                    agent_dir: self.agent_dir.clone(),
                    prompt_paths: prompt_paths
                        .iter()
                        .map(|path| path.to_string_lossy().into_owned())
                        .collect(),
                    include_defaults: false,
                },
            );
            let (prompts, mut diagnostics) = Self::dedupe_prompts(loaded.templates);
            let mut all = loaded.diagnostics;
            all.append(&mut diagnostics);
            PromptsResult {
                prompts,
                diagnostics: all,
            }
        };
        let resolved = match &self.options.prompts_override {
            Some(override_fn) => override_fn(loaded),
            None => loaded,
        };
        self.prompts = resolved
            .prompts
            .into_iter()
            .map(|mut prompt| {
                prompt.source_info = self
                    .find_source_info_for_path(
                        &prompt.file_path,
                        Some(&self.extension_prompt_source_infos),
                        Some(metadata_by_path),
                    )
                    .unwrap_or(prompt.source_info);
                prompt
            })
            .collect();
        self.prompt_diagnostics = resolved.diagnostics;
    }

    fn update_themes_from_paths(
        &mut self,
        theme_paths: &[PathBuf],
        metadata_by_path: &PathMetadataMap,
    ) {
        let loaded = if self.options.no_themes && theme_paths.is_empty() {
            ThemesResult::default()
        } else {
            let (themes, mut diagnostics) = self.load_themes(theme_paths);
            let (deduped, mut collisions) = Self::dedupe_themes(themes);
            diagnostics.append(&mut collisions);
            ThemesResult {
                themes: deduped,
                diagnostics,
            }
        };
        let resolved = match &self.options.themes_override {
            Some(override_fn) => override_fn(loaded),
            None => loaded,
        };
        self.themes = resolved
            .themes
            .into_iter()
            .map(|mut theme| {
                if let Some(source_path) = theme.source_path.clone() {
                    theme.source_info = self
                        .find_source_info_for_path(
                            &source_path,
                            Some(&self.extension_theme_source_infos),
                            Some(metadata_by_path),
                        )
                        .or(theme.source_info.take())
                        .or_else(|| Some(self.default_source_info_for_path(&source_path)));
                }
                theme
            })
            .collect();
        self.theme_diagnostics = resolved.diagnostics;
    }

    fn apply_extension_source_info(&mut self, metadata_by_path: &PathMetadataMap) {
        let infos: Vec<SourceInfo> = self
            .extensions_result
            .extensions
            .iter()
            .map(|extension| {
                self.find_source_info_for_path(&extension.path, None, Some(metadata_by_path))
                    .unwrap_or_else(|| self.default_source_info_for_path(&extension.path))
            })
            .collect();
        for (extension, info) in self.extensions_result.extensions.iter_mut().zip(infos) {
            extension.source_info = Some(info);
        }
    }

    fn is_path_within(&self, parent: &Path, child: &Path) -> bool {
        is_path_within(
            HostPlatform::current(),
            &parent.to_string_lossy(),
            &child.to_string_lossy(),
            &self.cwd.to_string_lossy(),
        )
    }

    fn find_source_info_for_path(
        &self,
        resource_path: &Path,
        extra: Option<&IndexMap<PathBuf, SourceInfo>>,
        metadata_by_path: Option<&PathMetadataMap>,
    ) -> Option<SourceInfo> {
        if resource_path.as_os_str().is_empty() {
            return None;
        }
        if is_synthetic_path(resource_path) {
            return Some(self.default_source_info_for_path(resource_path));
        }
        let normalized = resolve_path(
            &self.environment,
            &resource_path.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        if let Some(extra) = extra {
            for (source_path, info) in extra {
                if self.is_path_within(source_path, &normalized) {
                    let mut info = info.clone();
                    info.path = resource_path.to_owned();
                    return Some(info);
                }
            }
        }
        if let Some(metadata_by_path) = metadata_by_path {
            if let Some(exact) = metadata_by_path
                .get(&normalized)
                .or_else(|| metadata_by_path.get(resource_path))
            {
                return Some(create_source_info(resource_path, exact));
            }
            for (source_path, metadata) in metadata_by_path {
                if self.is_path_within(source_path, &normalized) {
                    return Some(create_source_info(resource_path, metadata));
                }
            }
        }
        None
    }

    fn default_source_info_for_path(&self, file_path: &Path) -> SourceInfo {
        if let Some(source) = get_synthetic_path_source(file_path) {
            return SourceInfo {
                path: file_path.to_owned(),
                source,
                scope: SourceScope::Temporary,
                origin: SourceOrigin::TopLevel,
                base_dir: None,
                changelog_path: None,
            };
        }
        let normalized = resolve_path(
            &self.environment,
            &file_path.to_string_lossy(),
            None,
            &PathInputOptions::default(),
        );
        let kinds = ["skills", "prompts", "themes", "extensions"];
        for kind in kinds {
            let root = self.agent_dir.join(kind);
            if normalized.starts_with(&root) {
                return SourceInfo {
                    path: file_path.to_owned(),
                    source: "local".to_owned(),
                    scope: SourceScope::User,
                    origin: SourceOrigin::TopLevel,
                    base_dir: Some(root),
                    changelog_path: None,
                };
            }
        }
        let config_dir = self.config_dir_name();
        for kind in kinds {
            let root = self.cwd.join(&config_dir).join(kind);
            if normalized.starts_with(&root) {
                return SourceInfo {
                    path: file_path.to_owned(),
                    source: "local".to_owned(),
                    scope: SourceScope::Project,
                    origin: SourceOrigin::TopLevel,
                    base_dir: Some(root),
                    changelog_path: None,
                };
            }
        }
        let base_dir = if normalized.is_dir() {
            normalized.clone()
        } else {
            normalized.parent().map(Path::to_owned).unwrap_or_default()
        };
        SourceInfo {
            path: file_path.to_owned(),
            source: "local".to_owned(),
            scope: SourceScope::Temporary,
            origin: SourceOrigin::TopLevel,
            base_dir: Some(base_dir),
            changelog_path: None,
        }
    }

    fn load_themes(&self, paths: &[PathBuf]) -> (Vec<Theme>, Vec<ResourceDiagnostic>) {
        let mut themes = Vec::new();
        let mut diagnostics = Vec::new();
        for path in paths {
            let resolved = self.resolve_resource_path(path);
            if !resolved.exists() {
                diagnostics.push(ResourceDiagnostic::warning(
                    "theme path does not exist",
                    resolved,
                ));
                continue;
            }
            match fs::metadata(&resolved) {
                Ok(metadata) if metadata.is_dir() => {
                    self.load_themes_from_dir(&resolved, &mut themes, &mut diagnostics);
                }
                Ok(metadata)
                    if metadata.is_file() && resolved.to_string_lossy().ends_with(".json") =>
                {
                    self.load_theme_from_file(&resolved, &mut themes, &mut diagnostics);
                }
                Ok(_) => diagnostics.push(ResourceDiagnostic::warning(
                    "theme path is not a json file",
                    resolved,
                )),
                Err(error) => {
                    diagnostics.push(ResourceDiagnostic::warning(error.to_string(), resolved));
                }
            }
        }
        (themes, diagnostics)
    }

    fn load_themes_from_dir(
        &self,
        dir: &Path,
        themes: &mut Vec<Theme>,
        diagnostics: &mut Vec<ResourceDiagnostic>,
    ) {
        if !dir.exists() {
            return;
        }
        for entry in read_dir_entries(dir) {
            if entry.is_file && entry.name.ends_with(".json") {
                self.load_theme_from_file(&entry.path, themes, diagnostics);
            }
        }
    }

    fn load_theme_from_file(
        &self,
        file_path: &Path,
        themes: &mut Vec<Theme>,
        diagnostics: &mut Vec<ResourceDiagnostic>,
    ) {
        match (self.theme_loader)(file_path) {
            Ok(mut theme) => {
                if theme.source_path.is_none() {
                    theme.source_path = Some(file_path.to_owned());
                }
                themes.push(theme);
            }
            Err(message) => diagnostics.push(ResourceDiagnostic::warning(message, file_path)),
        }
    }

    fn dedupe_prompts(
        prompts: Vec<PromptTemplate>,
    ) -> (Vec<PromptTemplate>, Vec<ResourceDiagnostic>) {
        let mut seen: IndexMap<String, PromptTemplate> = IndexMap::new();
        let mut diagnostics = Vec::new();
        for prompt in prompts {
            if let Some(existing) = seen.get(&prompt.name) {
                diagnostics.push(ResourceDiagnostic::collision(
                    format!("name \"/{}\" collision", prompt.name),
                    prompt.file_path.clone(),
                    ResourceCollision {
                        resource_type: CollisionResourceType::Prompt,
                        name: prompt.name.clone(),
                        winner_path: existing.file_path.clone(),
                        loser_path: prompt.file_path.clone(),
                        winner_source: None,
                        loser_source: None,
                    },
                ));
            } else {
                seen.insert(prompt.name.clone(), prompt);
            }
        }
        (seen.into_values().collect(), diagnostics)
    }

    fn dedupe_themes(themes: Vec<Theme>) -> (Vec<Theme>, Vec<ResourceDiagnostic>) {
        let mut seen: IndexMap<String, Theme> = IndexMap::new();
        let mut diagnostics = Vec::new();
        for theme in themes {
            if let Some(existing) = seen.get(&theme.name) {
                let winner = existing
                    .source_path
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("<builtin>"));
                let loser = theme
                    .source_path
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("<builtin>"));
                diagnostics.push(ResourceDiagnostic {
                    kind: super::diagnostics::DiagnosticKind::Collision,
                    message: format!("name \"{}\" collision", theme.name),
                    path: theme.source_path.clone(),
                    collision: Some(ResourceCollision {
                        resource_type: CollisionResourceType::Theme,
                        name: theme.name.clone(),
                        winner_path: winner,
                        loser_path: loser,
                        winner_source: None,
                        loser_source: None,
                    }),
                });
            } else {
                seen.insert(theme.name.clone(), theme);
            }
        }
        (seen.into_values().collect(), diagnostics)
    }
}

impl ResourceLoader for DefaultResourceLoader {
    fn get_extensions(&self) -> &LoadExtensionsResult {
        &self.extensions_result
    }

    fn get_skills(&self) -> SkillsResult {
        SkillsResult {
            skills: self.skills.clone(),
            diagnostics: self.skill_diagnostics.clone(),
        }
    }

    fn get_prompts(&self) -> PromptsResult {
        PromptsResult {
            prompts: self.prompts.clone(),
            diagnostics: self.prompt_diagnostics.clone(),
        }
    }

    fn get_themes(&self) -> ThemesResult {
        ThemesResult {
            themes: self.themes.clone(),
            diagnostics: self.theme_diagnostics.clone(),
        }
    }

    fn get_agents_files(&self) -> &[ContextFile] {
        &self.agents_files
    }

    fn get_system_prompt(&self) -> Option<&str> {
        self.system_prompt.as_deref()
    }

    fn get_system_prompt_source(&self) -> Option<&Path> {
        self.system_prompt_source_path.as_deref()
    }

    fn get_append_system_prompt(&self) -> &[String] {
        &self.append_system_prompt
    }

    fn get_append_system_prompt_sources(&self) -> &[PathBuf] {
        &self.append_system_prompt_source_paths
    }

    fn extend_resources(&mut self, paths: ResourceExtensionPaths) {
        self.extend_resources_with(paths);
    }

    fn reload_all(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.reload(ResourceLoaderReloadOptions::default())
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn fork_for_reload(&self) -> Option<Box<dyn ResourceLoader + Send>> {
        let mut options = self.options.clone();
        options.extension_factories = self
            .builtin_extensions
            .values()
            .chain(&self.inline_extensions)
            .cloned()
            .collect();
        Some(Box::new(Self::new(
            &self.environment,
            &self.cwd,
            &self.agent_dir,
            self.settings.clone(),
            options,
        )))
    }
}
