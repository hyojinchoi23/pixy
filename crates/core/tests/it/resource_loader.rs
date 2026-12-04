use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_core::{
    config::{APP_NAME, AppConfig, CONFIG_DIR_NAME},
    core::{
        diagnostics::DiagnosticKind,
        extensions::{CommandOptions, ExtensionAPI},
        package_manager::{PathMetadata, SharedSettingsManager},
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, ExtensionFactoryFn,
            InlineExtension, LoadExtensionsResult, ResourceExtensionPaths, ResourceLoader,
            ResourceLoaderError, ResourceLoaderReloadOptions, SkillsResult,
            load_project_context_files,
        },
        session_environment::SessionEnvironment,
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
        skills::Skill,
        source_info::{
            SourceOrigin, SourceScope, SyntheticSourceOptions, create_synthetic_source_info,
        },
    },
};
use pixy_identity::{
    EXTENSION_AI_MODULE, EXTENSION_CODING_AGENT_MODULE, EXTENSION_PACKAGE_MANIFEST,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    temp: PathBuf,
    agent: PathBuf,
    cwd: PathBuf,
    environment: SessionEnvironment,
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let temp = dir.path().to_owned();
        let agent = temp.join("agent");
        let cwd = temp.join("project");
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let environment = SessionEnvironment::new(&cwd, &temp, |_| None)
            .with_app_config(AppConfig::from_package_json("{}").unwrap());
        Self {
            _dir: dir,
            temp,
            agent,
            cwd,
            environment,
        }
    }

    fn write(&self, path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn memory(&self, settings: Value) -> SharedSettingsManager {
        let Value::Object(map) = settings else {
            panic!("settings must be an object");
        };
        Arc::new(Mutex::new(SettingsManager::in_memory(
            &self.environment,
            Settings::from_iter(map),
            SettingsManagerCreateOptions::default(),
        )))
    }

    fn files(&self, trusted: bool) -> SharedSettingsManager {
        Arc::new(Mutex::new(
            SettingsManager::create(
                &self.environment,
                Some(&self.agent),
                SettingsManagerCreateOptions {
                    project_trusted: trusted,
                },
            )
            .unwrap(),
        ))
    }

    fn loader(&self, options: DefaultResourceLoaderOptions) -> DefaultResourceLoader {
        DefaultResourceLoader::new(
            &self.environment,
            &self.cwd,
            &self.agent,
            self.memory(json!({})),
            options,
        )
    }

    fn loader_with(
        &self,
        settings: SharedSettingsManager,
        options: DefaultResourceLoaderOptions,
    ) -> DefaultResourceLoader {
        DefaultResourceLoader::new(&self.environment, &self.cwd, &self.agent, settings, options)
    }

    fn skill(&self, path: &Path, name: &str, description: &str) {
        self.write(
            path,
            &format!("---\nname: {name}\ndescription: {description}\n---\nContent"),
        );
    }
}

fn base_theme(name: &str, accent: Option<&str>) -> Value {
    let dark = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/coding-agent/src/modes/interactive/theme/dark.json");
    let mut theme: Value = serde_json::from_str(&fs::read_to_string(dark).unwrap()).unwrap();
    theme["name"] = json!(name);
    if let Some(accent) = accent {
        theme["vars"]["accent"] = json!(accent);
    }
    theme
}

async fn reload(loader: &mut DefaultResourceLoader) {
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
}

fn trust(value: bool) -> ResourceLoaderReloadOptions {
    ResourceLoaderReloadOptions {
        resolve_project_trust: Some(Box::new(move |_| Box::pin(async move { value }))),
    }
}

fn extension_paths(result: &LoadExtensionsResult) -> Vec<String> {
    result
        .extensions
        .iter()
        .map(|extension| extension.path.to_string_lossy().into_owned())
        .collect()
}

fn skill_names(loader: &DefaultResourceLoader) -> Vec<String> {
    loader
        .get_skills()
        .skills
        .into_iter()
        .map(|s| s.name)
        .collect()
}

fn command_factory(name: &'static str, loaded: Arc<Mutex<Vec<String>>>) -> ExtensionFactoryFn {
    Arc::new(move |api: ExtensionAPI| {
        loaded.lock().push(name.to_owned());
        api.register_command(
            name,
            CommandOptions {
                description: Some(name.to_owned()),
                get_argument_completions: None,
                handler: Arc::new(|_| Box::pin(async { Ok(()) })),
            },
        )
    })
}

fn recording_factory(name: &'static str, loaded: Arc<Mutex<Vec<String>>>) -> ExtensionFactoryFn {
    Arc::new(move |_api| {
        loaded.lock().push(name.to_owned());
        Ok(())
    })
}

fn deduped(loaded: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    let mut seen = Vec::new();
    for name in loaded.lock().iter() {
        if !seen.contains(name) {
            seen.push(name.clone());
        }
    }
    seen
}

#[test]
fn should_initialize_with_empty_results_before_reload() {
    let fx = Fx::new();
    let loader = fx.loader(DefaultResourceLoaderOptions::default());
    assert!(loader.get_extensions().extensions.is_empty());
    assert!(loader.get_skills().skills.is_empty());
    assert!(loader.get_prompts().prompts.is_empty());
    assert!(loader.get_themes().themes.is_empty());
}

#[tokio::test]
async fn discovers_a_project_pixy_manifest_and_loads_its_virtual_imports() {
    let fx = Fx::new();
    let project_extensions = fx.cwd.join(CONFIG_DIR_NAME).join("extensions");
    let dir = project_extensions.join("package");
    let entry = dir.join("src").join("main.ts");
    fx.write(
        &dir.join("package.json"),
        &json!({(EXTENSION_PACKAGE_MANIFEST): {"extensions": ["src/main.ts"]}}).to_string(),
    );
    fx.write(
        &entry,
        &format!(
            r#"
        import {{ Type }} from "{EXTENSION_AI_MODULE}";
        import {{ defineTool }} from "{EXTENSION_CODING_AGENT_MODULE}";
        export default function(api) {{
            api.registerTool(defineTool({{
                name: "manifest-tool",
                label: "Manifest tool",
                description: "Tool from a manifest entry",
                parameters: Type.Object({{}}),
                execute: async () => ({{ content: [] }}),
            }}));
        }}
    "#
        ),
    );
    let legacy_package = project_extensions.join("legacy");
    fx.write(
        &legacy_package.join("package.json"),
        r#"{"pi":{"extensions":["legacy.ts"]}}"#,
    );
    let legacy_extension = "export default function() {}";
    fx.write(&legacy_package.join("legacy.ts"), legacy_extension);
    fx.write(&fx.cwd.join(".pi/extensions/legacy.ts"), legacy_extension);

    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        extension_paths(result),
        [entry.to_string_lossy().into_owned()]
    );
    let tools = result.runner.get_all_registered_tools();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition.name(), "manifest-tool");
}

#[tokio::test]
async fn should_not_treat_a_project_manifest_as_the_owner_of_a_project_extension() {
    let fx = Fx::new();
    let dir = fx.cwd.join(CONFIG_DIR_NAME).join("extensions");
    fx.write(
        &fx.cwd.join("package.json"),
        &json!({"dependencies": {(EXTENSION_CODING_AGENT_MODULE): "1.0.0"}}).to_string(),
    );
    fx.write(
        &dir.join("project-extension.ts"),
        "export default function() {}",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(
        extension_paths(loader.get_extensions()),
        vec![
            dir.join("project-extension.ts")
                .to_string_lossy()
                .into_owned()
        ]
    );
    assert!(loader.get_extensions().warnings.is_empty());
}

#[tokio::test]
async fn should_warn_about_host_dependencies_in_an_extension_package_manifest() {
    let fx = Fx::new();
    let root = fx.temp.join("extension-package");
    fx.write(
        &root.join("package.json"),
        &json!({"dependencies": {(EXTENSION_CODING_AGENT_MODULE): "1.0.0"}}).to_string(),
    );
    fx.write(
        &root.join("extensions").join("package-extension.ts"),
        "export default function() {}",
    );
    let settings = fx.memory(json!({"packages": [root.to_string_lossy()]}));
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(result.extensions.len(), 1);
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(result.warnings[0].path, root.join("package.json"));
    assert_eq!(
        result.warnings[0].warning,
        format!(
            "Host-provided extension packages must be declared in peerDependencies with a \"*\" range, not dependencies: {EXTENSION_CODING_AGENT_MODULE}. Installed copies can bypass the extension loader and create duplicate runtime modules."
        )
    );
}

#[tokio::test]
async fn should_warn_and_keep_loading_when_a_configured_package_cannot_be_installed() {
    let fx = Fx::new();
    let settings = fx.memory(json!({"packages": ["npm:broken-package"]}));
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let warnings = &loader.get_extensions().warnings;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, PathBuf::from("npm:broken-package"));
    assert!(warnings[0].warning.starts_with("failed to install ("));
    assert!(warnings[0].warning.contains(&format!(
        "Run \"{APP_NAME} remove npm:broken-package\" to remove it from settings.json."
    )));
}

#[tokio::test]
async fn should_point_temporary_extension_sources_at_the_source_instead_of_pi_remove() {
    let fx = Fx::new();
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        additional_extension_paths: vec!["npm:broken-package".to_owned()],
        ..Default::default()
    });
    reload(&mut loader).await;
    let warnings = &loader.get_extensions().warnings;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, PathBuf::from("npm:broken-package"));
    assert!(
        warnings[0]
            .warning
            .contains("Check the source and try again.")
    );
    assert!(!warnings[0].warning.contains(&format!("{APP_NAME} remove")));
}

#[tokio::test]
async fn should_point_project_extension_packages_at_pi_remove_local() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        &json!({"packages": ["npm:broken-package"]}).to_string(),
    );
    let mut loader = fx.loader_with(fx.files(true), DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let warnings = &loader.get_extensions().warnings;
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].warning.contains(&format!(
        "Run \"{APP_NAME} remove npm:broken-package --local\""
    )));
}

#[tokio::test]
async fn should_warn_once_about_a_failing_install_when_project_trust_is_resolved() {
    let fx = Fx::new();
    let settings = fx.memory(json!({"packages": ["npm:broken-package"]}));
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    loader.reload(trust(false)).await.unwrap();
    let warnings = &loader.get_extensions().warnings;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, PathBuf::from("npm:broken-package"));
}

#[tokio::test]
async fn should_fail_when_an_extension_package_manifest_cannot_be_parsed() {
    let fx = Fx::new();
    let root = fx.temp.join("invalid-extension-package");
    fx.write(&root.join("package.json"), "{");
    fx.write(
        &root.join("extensions").join("package-extension.ts"),
        "export default function() {}",
    );
    let settings = fx.memory(json!({"packages": [root.to_string_lossy()]}));
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    let error = loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(error, ResourceLoaderError::InvalidManifest { .. }));
}

#[tokio::test]
async fn should_discover_skills_from_agent_dir() {
    let fx = Fx::new();
    fx.skill(
        &fx.agent.join("skills").join("test-skill.md"),
        "test-skill",
        "A test skill",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(skill_names(&loader).contains(&"test-skill".to_owned()));
}

#[tokio::test]
async fn should_ignore_extra_markdown_files_in_auto_discovered_skill_dirs() {
    let fx = Fx::new();
    let dir = fx.agent.join("skills/pi-skills/browser-tools");
    fx.skill(&dir.join("SKILL.md"), "browser-tools", "Browser tools");
    fx.write(&dir.join("EFFICIENCY.md"), "No frontmatter here");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_skills();
    assert!(result.skills.iter().any(|s| s.name == "browser-tools"));
    assert!(!result.diagnostics.iter().any(|d| {
        d.path
            .as_ref()
            .is_some_and(|p| p.ends_with("EFFICIENCY.md"))
    }));
}

#[tokio::test]
async fn should_discover_prompts_from_agent_dir() {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("prompts/test-prompt.md"),
        "---\ndescription: A test prompt\n---\nPrompt content.",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        loader
            .get_prompts()
            .prompts
            .iter()
            .any(|p| p.name == "test-prompt")
    );
}

#[tokio::test]
async fn should_report_invalid_prompt_frontmatter_while_loading_valid_siblings() {
    let fx = Fx::new();
    let invalid = fx.agent.join("prompts/invalid.md");
    fx.write(
        &invalid,
        "---\ndescription: Broken: unquoted colon\n---\nDo something.\n",
    );
    fx.write(&fx.agent.join("prompts/valid.md"), "Valid prompt content.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_prompts();
    let names: Vec<_> = result.prompts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["valid"]);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].kind, DiagnosticKind::Warning);
    assert_eq!(
        result.diagnostics[0].path.as_deref(),
        Some(invalid.as_path())
    );
    assert!(result.diagnostics[0].message.contains("line 1"));
}

#[tokio::test]
async fn should_prefer_project_resources_over_user_on_name_collisions() {
    let fx = Fx::new();
    let user_prompt = fx.agent.join("prompts/commit.md");
    let project_prompt = fx.cwd.join(CONFIG_DIR_NAME).join("prompts/commit.md");
    fx.write(&user_prompt, "User prompt");
    fx.write(&project_prompt, "Project prompt");
    let user_skill = fx.agent.join("skills/collision-skill/SKILL.md");
    let project_skill = fx
        .cwd
        .join(CONFIG_DIR_NAME)
        .join("skills/collision-skill/SKILL.md");
    fx.skill(&user_skill, "collision-skill", "user");
    fx.skill(&project_skill, "collision-skill", "project");
    let user_theme = fx.agent.join("themes/collision.json");
    let project_theme = fx.cwd.join(CONFIG_DIR_NAME).join("themes/collision.json");
    fx.write(
        &user_theme,
        &base_theme("collision-theme", None).to_string(),
    );
    fx.write(
        &project_theme,
        &base_theme("collision-theme", Some("#ff00ff")).to_string(),
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let prompts = loader.get_prompts().prompts;
    assert_eq!(
        prompts
            .iter()
            .find(|p| p.name == "commit")
            .unwrap()
            .file_path,
        project_prompt
    );
    let skills = loader.get_skills().skills;
    assert_eq!(
        skills
            .iter()
            .find(|s| s.name == "collision-skill")
            .unwrap()
            .file_path,
        project_skill
    );
    let themes = loader.get_themes().themes;
    assert_eq!(
        themes
            .iter()
            .find(|t| t.name == "collision-theme")
            .unwrap()
            .source_path
            .as_deref(),
        Some(project_theme.as_path())
    );
}

#[cfg(unix)]
#[tokio::test]
async fn should_load_symlinked_user_and_project_extensions_once() {
    use std::os::unix::fs::symlink;
    let fx = Fx::new();
    let shared = fx.temp.join("shared-extensions");
    fx.write(
        &shared.join("shared.ts"),
        "export default function(pixy) {}",
    );
    fs::create_dir_all(fx.cwd.join(CONFIG_DIR_NAME)).unwrap();
    symlink(&shared, fx.agent.join("extensions")).unwrap();
    symlink(&shared, fx.cwd.join(CONFIG_DIR_NAME).join("extensions")).unwrap();
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(result.extensions.len(), 1);
    assert!(result.errors.is_empty());
    assert_eq!(
        result.extensions[0].path,
        fx.cwd.join(CONFIG_DIR_NAME).join("extensions/shared.ts")
    );
}

#[tokio::test]
async fn should_honor_overrides_for_auto_discovered_resources() {
    let fx = Fx::new();
    let settings = fx.memory(json!({
        "extensions": ["-extensions/disabled.ts"],
        "skills": ["-skills/skip-skill"],
        "prompts": ["-prompts/skip.md"],
        "themes": ["-themes/skip.json"],
    }));
    fx.write(
        &fx.agent.join("extensions/disabled.ts"),
        "export default function() {}",
    );
    fx.skill(
        &fx.agent.join("skills/skip-skill/SKILL.md"),
        "skip-skill",
        "Skip me",
    );
    fx.write(&fx.agent.join("prompts/skip.md"), "Skip prompt");
    fx.write(&fx.agent.join("themes/skip.json"), "{}");
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        !loader
            .get_extensions()
            .extensions
            .iter()
            .any(|e| e.path.ends_with("disabled.ts"))
    );
    assert!(!skill_names(&loader).contains(&"skip-skill".to_owned()));
    assert!(
        !loader
            .get_prompts()
            .prompts
            .iter()
            .any(|p| p.name == "skip")
    );
    assert!(!loader.get_themes().themes.iter().any(|t| {
        t.source_path
            .as_ref()
            .is_some_and(|p| p.ends_with("skip.json"))
    }));
}

#[tokio::test]
async fn should_discover_agents_md_context_files() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join("AGENTS.md"),
        "# Project Guidelines\n\nBe helpful.",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        loader
            .get_agents_files()
            .iter()
            .any(|f| f.path.to_string_lossy().contains("AGENTS.md"))
    );
}

#[tokio::test]
async fn should_prefer_agents_override_md_within_each_directory_while_preserving_ancestor_layering()
{
    let fx = Fx::new();
    let nested = fx.cwd.join("service");
    fs::create_dir_all(&nested).unwrap();
    fx.write(&fx.agent.join("AGENTS.md"), "global instructions");
    fx.write(&fx.agent.join("AGENTS.override.md"), "global override");
    fx.write(&fx.cwd.join("AGENTS.md"), "project instructions");
    fx.write(&nested.join("AGENTS.md"), "service instructions");
    fx.write(&nested.join("AGENTS.override.md"), "service override");
    let mut loader = DefaultResourceLoader::new(
        &fx.environment,
        &nested,
        &fx.agent,
        fx.memory(json!({})),
        DefaultResourceLoaderOptions::default(),
    );
    reload(&mut loader).await;
    let files: Vec<_> = loader
        .get_agents_files()
        .iter()
        .map(|f| (f.path.clone(), f.content.clone()))
        .collect();
    assert_eq!(
        files,
        vec![
            (
                fx.agent.join("AGENTS.override.md"),
                "global override".to_owned()
            ),
            (fx.cwd.join("AGENTS.md"), "project instructions".to_owned()),
            (
                nested.join("AGENTS.override.md"),
                "service override".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn should_ignore_context_file_candidates_that_are_directories() {
    let fx = Fx::new();
    fs::create_dir_all(fx.cwd.join("AGENTS.override.md")).unwrap();
    fs::create_dir_all(fx.cwd.join("AGENTS.md")).unwrap();
    fx.write(&fx.cwd.join("CLAUDE.md"), "Fallback instructions");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        loader
            .get_agents_files()
            .iter()
            .any(|f| f.path == fx.cwd.join("CLAUDE.md") && f.content == "Fallback instructions")
    );
}

#[tokio::test]
async fn should_skip_context_file_discovery_when_no_context_files_is_true() {
    let fx = Fx::new();
    for name in ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"] {
        fx.write(&fx.cwd.join(name), "# Guidelines");
    }
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        no_context_files: true,
        ..Default::default()
    });
    reload(&mut loader).await;
    assert!(loader.get_agents_files().is_empty());
}

#[tokio::test]
async fn should_discover_system_md_from_cwd_pi() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("SYSTEM.md"),
        "You are a helpful assistant.",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(
        loader.get_system_prompt(),
        Some("You are a helpful assistant.")
    );
}

#[tokio::test]
async fn should_skip_project_resources_that_require_trust_when_project_is_not_trusted() {
    let fx = Fx::new();
    let pi = fx.cwd.join(CONFIG_DIR_NAME);
    fx.write(&pi.join("SYSTEM.md"), "Project system prompt.");
    fx.write(&fx.agent.join("SYSTEM.md"), "Global system prompt.");
    fx.write(&fx.agent.join("AGENTS.md"), "Global instructions");
    fx.write(&fx.cwd.join("AGENTS.md"), "Project instructions");
    fx.write(
        &pi.join("extensions/project.ts"),
        "throw new Error(\"should not load\");",
    );
    fx.skill(
        &pi.join("skills/project-skill/SKILL.md"),
        "project-skill",
        "Project skill",
    );
    fx.write(&pi.join("prompts/project.md"), "Project prompt");
    fx.write(
        &pi.join("themes/project.json"),
        &base_theme("project-theme", None).to_string(),
    );
    let mut loader = fx.loader_with(fx.files(false), DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Global system prompt."));
    let paths: Vec<_> = loader
        .get_agents_files()
        .iter()
        .map(|f| f.path.clone())
        .collect();
    assert!(paths.contains(&fx.agent.join("AGENTS.md")));
    assert!(paths.contains(&fx.cwd.join("AGENTS.md")));
    assert!(loader.get_extensions().extensions.is_empty());
    assert!(loader.get_extensions().errors.is_empty());
    assert!(!skill_names(&loader).contains(&"project-skill".to_owned()));
    assert!(
        !loader
            .get_prompts()
            .prompts
            .iter()
            .any(|p| p.name == "project")
    );
    assert!(
        !loader
            .get_themes()
            .themes
            .iter()
            .any(|t| t.name == "project-theme")
    );
}

#[tokio::test]
async fn should_discover_append_system_md() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("APPEND_SYSTEM.md"),
        "Additional instructions.",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        loader
            .get_append_system_prompt()
            .contains(&"Additional instructions.".to_owned())
    );
}

#[tokio::test]
async fn exposes_discovered_project_system_md_as_the_system_prompt_source() {
    let fx = Fx::new();
    let path = fx.cwd.join(CONFIG_DIR_NAME).join("SYSTEM.md");
    fx.write(&path, "Project system prompt.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Project system prompt."));
    assert_eq!(loader.get_system_prompt_source(), Some(path.as_path()));
}

#[tokio::test]
async fn exposes_discovered_global_system_md_as_the_system_prompt_source() {
    let fx = Fx::new();
    let path = fx.agent.join("SYSTEM.md");
    fx.write(&path, "Global system prompt.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Global system prompt."));
    assert_eq!(loader.get_system_prompt_source(), Some(path.as_path()));
}

#[tokio::test]
async fn does_not_expose_literal_system_prompt_text_as_a_source() {
    let fx = Fx::new();
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        system_prompt: Some("Literal system prompt.".to_owned()),
        ..Default::default()
    });
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Literal system prompt."));
    assert_eq!(loader.get_system_prompt_source(), None);
}

#[tokio::test]
async fn exposes_file_backed_system_prompt_options_as_a_source() {
    let fx = Fx::new();
    let path = fx.temp.join("custom-system.md");
    fx.write(&path, "Custom system prompt.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        system_prompt: Some(path.to_string_lossy().into_owned()),
        ..Default::default()
    });
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Custom system prompt."));
    assert_eq!(loader.get_system_prompt_source(), Some(path.as_path()));
}

#[tokio::test]
async fn exposes_discovered_append_system_md_as_an_append_system_prompt_source() {
    let fx = Fx::new();
    let path = fx.cwd.join(CONFIG_DIR_NAME).join("APPEND_SYSTEM.md");
    fx.write(&path, "Project append prompt.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert_eq!(
        loader.get_append_system_prompt(),
        ["Project append prompt."]
    );
    assert_eq!(loader.get_append_system_prompt_sources(), [path]);
}

#[tokio::test]
async fn does_not_expose_literal_append_system_prompt_text_as_a_source() {
    let fx = Fx::new();
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        append_system_prompt: Some(vec!["Literal append prompt.".to_owned()]),
        ..Default::default()
    });
    reload(&mut loader).await;
    assert_eq!(
        loader.get_append_system_prompt(),
        ["Literal append prompt."]
    );
    assert!(loader.get_append_system_prompt_sources().is_empty());
}

#[tokio::test]
async fn only_exposes_file_backed_append_system_prompt_options_as_sources() {
    let fx = Fx::new();
    let path = fx.temp.join("custom-append.md");
    fx.write(&path, "Custom append prompt.");
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        append_system_prompt: Some(vec![
            path.to_string_lossy().into_owned(),
            "Literal append prompt.".to_owned(),
        ]),
        ..Default::default()
    });
    reload(&mut loader).await;
    assert_eq!(
        loader.get_append_system_prompt(),
        ["Custom append prompt.", "Literal append prompt."]
    );
    assert_eq!(loader.get_append_system_prompt_sources(), [path]);
}

fn extension_metadata(base_dir: Option<&Path>, source: &str) -> PathMetadata {
    let mut metadata = PathMetadata::new(source, SourceScope::Temporary, SourceOrigin::TopLevel);
    metadata.base_dir = base_dir.map(Path::to_owned);
    metadata
}

#[tokio::test]
async fn should_load_skills_and_prompts_with_extension_metadata() {
    let fx = Fx::new();
    let skill_dir = fx.temp.join("extra-skills/extra-skill");
    let skill_path = skill_dir.join("SKILL.md");
    fx.skill(&skill_path, "extra-skill", "Extra skill");
    let prompt_dir = fx.temp.join("extra-prompts");
    let prompt_path = prompt_dir.join("extra.md");
    fx.write(
        &prompt_path,
        "---\ndescription: Extra prompt\n---\nExtra prompt content",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    loader.extend_resources(ResourceExtensionPaths {
        skill_paths: vec![(
            skill_dir.clone(),
            extension_metadata(Some(&skill_dir), "extension:extra"),
        )],
        prompt_paths: vec![(
            prompt_path.clone(),
            extension_metadata(Some(&prompt_dir), "extension:extra"),
        )],
        theme_paths: Vec::new(),
    });
    let skills = loader.get_skills().skills;
    let skill = skills.iter().find(|s| s.name == "extra-skill").unwrap();
    assert_eq!(skill.source_info.source, "extension:extra");
    assert_eq!(skill.source_info.path, skill_path);
    let prompts = loader.get_prompts().prompts;
    let prompt = prompts.iter().find(|p| p.name == "extra").unwrap();
    assert_eq!(prompt.source_info.source, "extension:extra");
    assert_eq!(prompt.source_info.path, prompt_path);
}

#[tokio::test]
async fn should_load_extension_resources_returned_as_file_urls() {
    let fx = Fx::new();
    let skill_dir = fx.temp.join("extra skills/file-url-skill");
    let skill_path = skill_dir.join("SKILL.md");
    fx.skill(&skill_path, "file-url-skill", "File URL skill");
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let url = format!("file://{}", skill_dir.to_string_lossy().replace(' ', "%20"));
    loader.extend_resources(ResourceExtensionPaths {
        skill_paths: vec![(
            PathBuf::from(url),
            extension_metadata(Some(&skill_dir), "extension:file-url"),
        )],
        ..Default::default()
    });
    let result = loader.get_skills();
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let skill = result
        .skills
        .iter()
        .find(|s| s.name == "file-url-skill")
        .unwrap();
    assert_eq!(skill.file_path, skill_path);
    assert_eq!(skill.source_info.source, "extension:file-url");
}

#[tokio::test]
async fn should_keep_package_metadata_for_skills_prompts_and_themes() {
    let fx = Fx::new();
    let root = fx.agent.join("npm/node_modules/metadata-pkg");
    fx.write(
        &root.join("package.json"),
        &json!({"name": "metadata-pkg", "version": "1.0.0"}).to_string(),
    );
    fx.skill(
        &root.join("skills/package-skill/SKILL.md"),
        "package-skill",
        "Package skill",
    );
    fx.write(
        &root.join("prompts/package-prompt.md"),
        "---\ndescription: Package prompt\n---\nBody",
    );
    fx.write(
        &root.join("themes/package-theme.json"),
        &base_theme("package-theme", None).to_string(),
    );
    let resources = fx.temp.join("extension-resources");
    fx.skill(
        &resources.join("extension-skill/SKILL.md"),
        "extension-skill",
        "Extension skill",
    );
    fx.write(
        &resources.join("prompts/extension-prompt.md"),
        "---\ndescription: Extension prompt\n---\nBody",
    );
    fx.write(
        &resources.join("themes/extension.json"),
        &base_theme("extension-theme", None).to_string(),
    );
    let settings = fx.memory(json!({"packages": ["npm:metadata-pkg"]}));
    let mut loader = fx.loader_with(settings, DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let metadata = extension_metadata(None, "extension:discovery");
    loader.extend_resources(ResourceExtensionPaths {
        skill_paths: vec![(resources.join("extension-skill"), metadata.clone())],
        prompt_paths: vec![(resources.join("prompts"), metadata.clone())],
        theme_paths: vec![(resources.join("themes"), metadata.clone())],
    });
    let skills = loader.get_skills().skills;
    let prompts = loader.get_prompts().prompts;
    let themes = loader.get_themes().themes;
    for info in [
        &skills
            .iter()
            .find(|s| s.name == "package-skill")
            .unwrap()
            .source_info,
        &prompts
            .iter()
            .find(|p| p.name == "package-prompt")
            .unwrap()
            .source_info,
        themes
            .iter()
            .find(|t| t.name == "package-theme")
            .unwrap()
            .source_info
            .as_ref()
            .unwrap(),
    ] {
        assert_eq!(info.source, "npm:metadata-pkg");
        assert_eq!(info.scope, SourceScope::User);
        assert_eq!(info.origin, SourceOrigin::Package);
    }
    for info in [
        &skills
            .iter()
            .find(|s| s.name == "extension-skill")
            .unwrap()
            .source_info,
        &prompts
            .iter()
            .find(|p| p.name == "extension-prompt")
            .unwrap()
            .source_info,
        themes
            .iter()
            .find(|t| t.name == "extension-theme")
            .unwrap()
            .source_info
            .as_ref()
            .unwrap(),
    ] {
        assert_eq!(info.source, "extension:discovery");
        assert_eq!(info.scope, SourceScope::Temporary);
        assert_eq!(info.origin, SourceOrigin::TopLevel);
    }
}

#[tokio::test]
async fn should_skip_skill_discovery_when_no_skills_is_true() {
    let fx = Fx::new();
    fx.skill(
        &fx.agent.join("skills/test-skill.md"),
        "test-skill",
        "A test skill",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        no_skills: true,
        ..Default::default()
    });
    reload(&mut loader).await;
    assert!(loader.get_skills().skills.is_empty());
}

#[tokio::test]
async fn should_still_load_additional_skill_paths_when_no_skills_is_true() {
    let fx = Fx::new();
    let dir = fx.temp.join("custom-skills");
    fx.skill(&dir.join("custom.md"), "custom", "Custom skill");
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        no_skills: true,
        additional_skill_paths: vec![dir.to_string_lossy().into_owned()],
        ..Default::default()
    });
    reload(&mut loader).await;
    assert!(skill_names(&loader).contains(&"custom".to_owned()));
}

#[tokio::test]
async fn should_apply_skills_override() {
    let fx = Fx::new();
    let injected = Skill {
        name: "injected".to_owned(),
        description: "Injected skill".to_owned(),
        file_path: "/fake/path".into(),
        base_dir: "/fake".into(),
        source_info: create_synthetic_source_info(
            Path::new("/fake/path"),
            SyntheticSourceOptions {
                source: "custom".to_owned(),
                ..Default::default()
            },
        ),
        disable_model_invocation: false,
    };
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        skills_override: Some(Arc::new(move |_| SkillsResult {
            skills: vec![injected.clone()],
            diagnostics: Vec::new(),
        })),
        ..Default::default()
    });
    reload(&mut loader).await;
    let skills = loader.get_skills().skills;
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "injected");
}

#[tokio::test]
async fn should_apply_system_prompt_override() {
    let fx = Fx::new();
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        system_prompt_override: Some(Arc::new(|_| Some("Custom system prompt".to_owned()))),
        ..Default::default()
    });
    reload(&mut loader).await;
    assert_eq!(loader.get_system_prompt(), Some("Custom system prompt"));
}

#[tokio::test]
async fn should_leave_out_replaceable_extensions_whose_names_another_extension_registers() {
    let fx = Fx::new();
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut mcp = InlineExtension::named("mcp", command_factory("mcp", loaded.clone()));
    mcp.replaceable = true;
    let mut llama = InlineExtension::named("llama", command_factory("llama", loaded.clone()));
    llama.replaceable = true;
    let other = InlineExtension::named("other-mcp", command_factory("mcp", loaded.clone()));
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        extension_factories: vec![mcp, llama, other],
        ..Default::default()
    });
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(
        extension_paths(result),
        ["<inline:llama>", "<inline:other-mcp>"].map(String::from)
    );
    assert!(result.errors.is_empty());
    let commands: Vec<_> = result
        .runner
        .get_registered_commands()
        .into_iter()
        .map(|c| c.invocation_name)
        .collect();
    assert_eq!(commands, ["llama", "mcp"]);
}

#[tokio::test]
async fn should_skip_built_in_extensions_disabled_in_settings() {
    let fx = Fx::new();
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let settings = fx.memory(json!({"extensions": ["-builtin:mcp"]}));
    let mut loader = fx.loader_with(
        settings,
        DefaultResourceLoaderOptions {
            extension_factories: vec![
                InlineExtension::builtin("mcp", recording_factory("mcp", loaded.clone())),
                InlineExtension::builtin("llama", recording_factory("llama", loaded.clone())),
            ],
            ..Default::default()
        },
    );
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(extension_paths(result), ["builtin:llama"].map(String::from));
    let info = result.extensions[0].source_info.as_ref().unwrap();
    assert_eq!(info.path, PathBuf::from("builtin:llama"));
    assert_eq!(info.source, "builtin");
    assert!(result.extensions[0].hidden);
    assert_eq!(deduped(&loaded), ["llama"]);
}

#[tokio::test]
async fn should_skip_disabled_builtin_extensions_even_when_settings_or_e_enable_them() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        &json!({"extensions": ["+builtin:mcp"]}).to_string(),
    );
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut loader = fx.loader_with(
        fx.files(true),
        DefaultResourceLoaderOptions {
            disabled_builtin_extensions: vec!["mcp".to_owned()],
            additional_extension_paths: vec!["builtin:mcp".to_owned()],
            extension_factories: vec![
                InlineExtension::builtin("mcp", recording_factory("mcp", loaded.clone())),
                InlineExtension::builtin("llama", recording_factory("llama", loaded.clone())),
            ],
            ..Default::default()
        },
    );
    loader.reload(trust(true)).await.unwrap();
    let result = loader.get_extensions();
    assert_eq!(extension_paths(result), ["builtin:llama"].map(String::from));
    assert!(result.errors.is_empty());
    assert_eq!(deduped(&loaded), ["llama"]);
}

#[tokio::test]
async fn should_load_built_in_extensions_after_file_extensions_with_and_without_trust_resolution() {
    let fx = Fx::new();
    let user = fx.agent.join("extensions").join("user.ts");
    fx.write(&user, "export default function() {}");
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        &json!({"extensions": ["+builtin:mcp"]}).to_string(),
    );
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut loader = fx.loader_with(
        fx.files(true),
        DefaultResourceLoaderOptions {
            extension_factories: vec![InlineExtension::builtin(
                "mcp",
                recording_factory("mcp", loaded),
            )],
            ..Default::default()
        },
    );
    loader.reload(trust(true)).await.unwrap();
    let expected = vec![
        user.to_string_lossy().into_owned(),
        "builtin:mcp".to_owned(),
    ];
    assert_eq!(extension_paths(loader.get_extensions()), expected);
    reload(&mut loader).await;
    assert_eq!(extension_paths(loader.get_extensions()), expected);
}

#[tokio::test]
async fn should_disable_built_in_extensions_with_no_extensions_unless_loaded_with_e_builtin() {
    let fx = Fx::new();
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        no_extensions: true,
        additional_extension_paths: vec!["builtin:mcp".to_owned(), "builtin:missing".to_owned()],
        extension_factories: vec![
            InlineExtension::builtin("mcp", recording_factory("mcp", loaded.clone())),
            InlineExtension::builtin("llama", recording_factory("llama", loaded.clone())),
        ],
        ..Default::default()
    });
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(extension_paths(result), ["builtin:mcp"].map(String::from));
    assert_eq!(result.errors.len(), 1);
    assert_eq!(result.errors[0].path, PathBuf::from("builtin:missing"));
    assert_eq!(
        result.errors[0].error,
        "Unknown built-in extension: builtin:missing"
    );
    assert_eq!(deduped(&loaded), ["mcp"]);
}

#[tokio::test]
async fn should_apply_project_built_in_extension_overrides_after_trust_resolves() {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("settings.json"),
        &json!({"extensions": ["-builtin:mcp"]}).to_string(),
    );
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("settings.json"),
        &json!({"extensions": ["+builtin:mcp", "-builtin:llama"]}).to_string(),
    );
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut loader = fx.loader_with(
        fx.files(true),
        DefaultResourceLoaderOptions {
            extension_factories: vec![
                InlineExtension::builtin("mcp", recording_factory("mcp", loaded.clone())),
                InlineExtension::named("plain", recording_factory("plain", loaded.clone())),
                InlineExtension::builtin("llama", recording_factory("llama", loaded.clone())),
            ],
            ..Default::default()
        },
    );
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_in_resolver = seen.clone();
    loader
        .reload(ResourceLoaderReloadOptions {
            resolve_project_trust: Some(Box::new(move |result| {
                *seen_in_resolver.lock() = extension_paths(result);
                Box::pin(async { true })
            })),
        })
        .await
        .unwrap();
    assert_eq!(*seen.lock(), ["<inline:plain>"].map(String::from));
    assert_eq!(
        extension_paths(loader.get_extensions()),
        ["builtin:mcp", "<inline:plain>"].map(String::from)
    );
    assert_eq!(deduped(&loaded), ["plain", "mcp"]);
}

struct Worktrees {
    outer: PathBuf,
    main: PathBuf,
    worktree: PathBuf,
    src: PathBuf,
}

fn link_worktree(fx: &Fx, main: &Path, worktree: &Path, name: &str) {
    let git_dir = main.join(".git/worktrees").join(name);
    fs::create_dir_all(&git_dir).unwrap();
    fx.write(&main.join(".git/HEAD"), "ref: refs/heads/main\n");
    fx.write(&git_dir.join("HEAD"), "ref: refs/heads/feat\n");
    fx.write(&git_dir.join("commondir"), "../..");
    fx.write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", git_dir.display()),
    );
}

fn nested_worktree(fx: &Fx) -> Worktrees {
    let outer = fx.temp.join("outer");
    let main = outer.join("main");
    let worktree = main.join("worktrees").join("feat");
    let src = worktree.join("src");
    fs::create_dir_all(&src).unwrap();
    link_worktree(fx, &main, &worktree, "feat");
    Worktrees {
        outer,
        main,
        worktree,
        src,
    }
}

fn context(fx: &Fx, cwd: &Path) -> Vec<(PathBuf, String)> {
    load_project_context_files(&fx.environment, cwd, &fx.agent)
        .into_iter()
        .map(|f| (f.path, f.content))
        .collect()
}

fn contents(files: &[(PathBuf, String)]) -> Vec<&str> {
    files.iter().map(|(_, content)| content.as_str()).collect()
}

#[test]
fn should_skip_the_main_repos_duplicate_when_the_worktree_root_has_its_own_context() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    fx.write(&tree.main.join("AGENTS.md"), "main repo instructions");
    fx.write(&tree.worktree.join("AGENTS.md"), "worktree instructions");
    assert_eq!(
        contents(&context(&fx, &tree.src)),
        ["worktree instructions"]
    );
}

#[cfg(unix)]
#[test]
fn should_load_the_worktrees_context_once_when_it_symlinks_to_the_main_repos_file() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    fx.write(&tree.main.join("AGENTS.md"), "main repo instructions");
    std::os::unix::fs::symlink(tree.main.join("AGENTS.md"), tree.worktree.join("AGENTS.md"))
        .unwrap();
    let files = context(&fx, &tree.src);
    assert_eq!(
        files.into_iter().map(|(path, _)| path).collect::<Vec<_>>(),
        vec![tree.worktree.join("AGENTS.md")]
    );
}

#[cfg(unix)]
#[test]
fn should_skip_the_main_repos_duplicate_when_the_main_repos_file_is_a_symlink() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    let shared = tree.outer.join("shared-agents.md");
    fx.write(&shared, "shared instructions");
    std::os::unix::fs::symlink(&shared, tree.main.join("AGENTS.md")).unwrap();
    std::os::unix::fs::symlink(&shared, tree.worktree.join("AGENTS.md")).unwrap();
    let files = context(&fx, &tree.src);
    assert_eq!(
        files.into_iter().map(|(path, _)| path).collect::<Vec<_>>(),
        vec![tree.worktree.join("AGENTS.md")]
    );
}

#[test]
fn should_still_inherit_the_main_repos_context_when_the_worktree_root_has_none() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    fx.write(&tree.main.join("AGENTS.md"), "main repo instructions");
    assert_eq!(
        contents(&context(&fx, &tree.src)),
        ["main repo instructions"]
    );
}

#[test]
fn should_only_skip_the_same_filename_not_a_differently_named_context_file() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    fx.write(&tree.main.join("CLAUDE.md"), "main repo instructions");
    fx.write(&tree.worktree.join("AGENTS.md"), "worktree instructions");
    assert_eq!(
        contents(&context(&fx, &tree.src)),
        ["main repo instructions", "worktree instructions"]
    );
}

#[test]
fn should_not_skip_the_containers_context_in_a_bare_layout() {
    let fx = Fx::new();
    let proj = fx.temp.join("proj");
    let bare = proj.join(".bare");
    let worktree = proj.join("main");
    let git_dir = bare.join("worktrees/main");
    fs::create_dir_all(&git_dir).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    fx.write(&bare.join("HEAD"), "ref: refs/heads/main\n");
    fx.write(&git_dir.join("HEAD"), "ref: refs/heads/main\n");
    fx.write(&git_dir.join("commondir"), "../..");
    fx.write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", git_dir.display()),
    );
    fx.write(&proj.join("AGENTS.md"), "container instructions");
    fx.write(&worktree.join("AGENTS.md"), "worktree instructions");
    assert_eq!(
        contents(&context(&fx, &worktree)),
        ["container instructions", "worktree instructions"]
    );
}

#[test]
fn should_keep_loading_ancestors_above_the_main_repo() {
    let fx = Fx::new();
    let tree = nested_worktree(&fx);
    fx.write(&tree.outer.join("AGENTS.md"), "outer instructions");
    fx.write(&tree.main.join("AGENTS.md"), "main repo instructions");
    fx.write(&tree.worktree.join("AGENTS.md"), "worktree instructions");
    assert_eq!(
        contents(&context(&fx, &tree.src)),
        ["outer instructions", "worktree instructions"]
    );
}

#[test]
fn should_not_skip_anything_for_a_sibling_worktree() {
    let fx = Fx::new();
    let outer = fx.temp.join("outer");
    let main = outer.join("main");
    let sibling = outer.join("sib-feat");
    let src = sibling.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&main).unwrap();
    fx.write(&outer.join("AGENTS.md"), "outer instructions");
    fx.write(&sibling.join("AGENTS.md"), "sibling worktree instructions");
    link_worktree(&fx, &main, &sibling, "sib");
    assert_eq!(
        contents(&context(&fx, &src)),
        ["outer instructions", "sibling worktree instructions"]
    );
}

#[test]
fn should_not_skip_the_superprojects_context_from_inside_a_submodule() {
    let fx = Fx::new();
    let sup = fx.temp.join("super");
    let sub = sup.join("vendor/lib");
    let sub_src = sub.join("src");
    fs::create_dir_all(&sub_src).unwrap();
    fx.write(&sup.join("AGENTS.md"), "superproject instructions");
    fx.write(&sub.join("AGENTS.md"), "submodule instructions");
    let sub_git = sup.join(".git/modules/vendor/lib");
    fs::create_dir_all(&sub_git).unwrap();
    fx.write(&sub_git.join("HEAD"), "ref: refs/heads/main\n");
    fx.write(
        &sub.join(".git"),
        &format!("gitdir: {}\n", sub_git.display()),
    );
    assert_eq!(
        contents(&context(&fx, &sub_src)),
        ["superproject instructions", "submodule instructions"]
    );
}

#[test]
fn should_keep_climbing_past_an_ordinary_repo_root() {
    let fx = Fx::new();
    let outer = fx.temp.join("outer");
    let repo = outer.join("repo");
    let leaf = repo.join("src");
    fs::create_dir_all(&leaf).unwrap();
    fx.write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
    fx.write(&outer.join("AGENTS.md"), "outer instructions");
    fx.write(&repo.join("AGENTS.md"), "repo instructions");
    fx.write(&leaf.join("AGENTS.md"), "leaf instructions");
    assert_eq!(
        contents(&context(&fx, &leaf)),
        [
            "outer instructions",
            "repo instructions",
            "leaf instructions"
        ]
    );
}

#[test]
fn should_climb_normally_when_the_gitdir_target_does_not_exist() {
    let fx = Fx::new();
    let repo = fx.temp.join("corrupt");
    let src = repo.join("src");
    fs::create_dir_all(&src).unwrap();
    fx.write(
        &repo.join(".git"),
        "gitdir: /nonexistent/path/worktrees/feat\n",
    );
    fx.write(&repo.join("AGENTS.md"), "repo instructions");
    fx.write(&src.join("AGENTS.md"), "src instructions");
    assert_eq!(
        contents(&context(&fx, &src)),
        ["repo instructions", "src instructions"]
    );
}

#[tokio::test]
async fn two_loaders_keep_resources_and_extensions_separate() {
    let first = Fx::new();
    let second = Fx::new();
    first.skill(
        &first.agent.join("skills/only-first/SKILL.md"),
        "only-first",
        "First",
    );
    let loaded = Arc::new(Mutex::new(Vec::new()));
    let mut loader_a = first.loader(DefaultResourceLoaderOptions {
        extension_factories: vec![InlineExtension::named(
            "a",
            command_factory("a", loaded.clone()),
        )],
        ..Default::default()
    });
    let mut loader_b = second.loader(DefaultResourceLoaderOptions {
        extension_factories: vec![InlineExtension::named("b", command_factory("b", loaded))],
        ..Default::default()
    });
    reload(&mut loader_a).await;
    reload(&mut loader_b).await;
    assert_eq!(skill_names(&loader_a), ["only-first"]);
    assert!(skill_names(&loader_b).is_empty());
    assert_eq!(
        extension_paths(loader_a.get_extensions()),
        ["<inline:a>"].map(String::from)
    );
    assert_eq!(
        extension_paths(loader_b.get_extensions()),
        ["<inline:b>"].map(String::from)
    );
}

fn command_descriptions(result: &LoadExtensionsResult) -> Vec<(String, Option<String>)> {
    result
        .runner
        .get_registered_commands()
        .into_iter()
        .map(|command| (command.invocation_name, command.command.options.description))
        .collect()
}

fn command_extension(commands: &[(&str, &str)]) -> String {
    let body: String = commands
        .iter()
        .map(|(name, description)| {
            format!("pixy.registerCommand(\"{name}\", {{ description: \"{description}\", handler: async () => {{}} }});\n")
        })
        .collect();
    format!("export default function(pixy) {{\n{body}}}")
}

fn tool_extension(tool: &str, description: &str, command: Option<&str>) -> String {
    let command = command.map_or(String::new(), |description| {
        format!("pixy.registerCommand(\"deploy\", {{ description: \"{description}\", handler: async () => {{}} }});")
    });
    format!(
        "import type {{ ExtensionAPI }} from \"{EXTENSION_CODING_AGENT_MODULE}\";\nimport {{ Type }} from \"typebox\";\nexport default function(pixy: ExtensionAPI) {{\n  pixy.registerTool({{ name: \"{tool}\", description: \"{description}\", parameters: Type.Object({{}}), execute: async () => ({{ result: \"1\" }}) }});\n  {command}\n}}"
    )
}

#[tokio::test]
async fn should_keep_both_extensions_loaded_when_command_names_collide() {
    let fx = Fx::new();
    fx.write(
        &fx.cwd.join(CONFIG_DIR_NAME).join("extensions/project.ts"),
        &command_extension(&[
            ("deploy", "project deploy"),
            ("project-only", "project only"),
        ]),
    );
    fx.write(
        &fx.agent.join("extensions/user.ts"),
        &command_extension(&[("deploy", "user deploy"), ("user-only", "user only")]),
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(result.extensions.len(), 2);
    assert!(
        !result
            .errors
            .iter()
            .any(|e| e.error.contains("Command \"/deploy\" conflicts"))
    );
    let description = |name: &str| {
        result
            .runner
            .get_command(name)
            .and_then(|command| command.command.options.description)
    };
    assert_eq!(description("deploy:1").as_deref(), Some("project deploy"));
    assert_eq!(description("deploy:2").as_deref(), Some("user deploy"));
    assert_eq!(description("project-only").as_deref(), Some("project only"));
    assert_eq!(description("user-only").as_deref(), Some("user only"));
    assert_eq!(
        command_descriptions(result),
        [
            ("deploy:1", "project deploy"),
            ("project-only", "project only"),
            ("deploy:2", "user deploy"),
            ("user-only", "user only"),
        ]
        .map(|(name, description)| (name.to_owned(), Some(description.to_owned())))
    );
}

#[tokio::test]
async fn should_detect_tool_conflicts_between_extensions() {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("extensions/ext1/index.ts"),
        &tool_extension("duplicate-tool", "First", None),
    );
    fx.write(
        &fx.agent.join("extensions/ext2/index.ts"),
        &tool_extension("duplicate-tool", "Second", None),
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    assert!(
        loader
            .get_extensions()
            .errors
            .iter()
            .any(|e| e.error.contains("duplicate-tool") && e.error.contains("conflicts"))
    );
}

#[tokio::test]
async fn should_prefer_explicit_cli_extensions_over_discovered_extensions_when_commands_and_tools_conflict()
 {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("extensions/global.ts"),
        &tool_extension("duplicate-tool", "global tool", Some("global command")),
    );
    let explicit = fx.temp.join("explicit-extension.ts");
    fx.write(
        &explicit,
        &tool_extension("duplicate-tool", "explicit tool", Some("explicit command")),
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions {
        additional_extension_paths: vec![explicit.to_string_lossy().into_owned()],
        ..Default::default()
    });
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert_eq!(result.extensions[0].path, explicit);
    let description = |name: &str| {
        result
            .runner
            .get_command(name)
            .and_then(|command| command.command.options.description)
    };
    assert_eq!(description("deploy:1").as_deref(), Some("explicit command"));
    assert_eq!(description("deploy:2").as_deref(), Some("global command"));
    assert_eq!(
        command_descriptions(result),
        [
            ("deploy:1", "explicit command"),
            ("deploy:2", "global command")
        ]
        .map(|(name, description)| (name.to_owned(), Some(description.to_owned())))
    );
    assert_eq!(
        result
            .runner
            .get_tool_definition("duplicate-tool")
            .unwrap()
            .declaration
            .description,
        "explicit tool"
    );
}

#[tokio::test]
async fn should_evaluate_an_extension_module_once_when_names_are_probed_and_registered() {
    let fx = Fx::new();
    fx.write(
        &fx.agent.join("extensions/once.ts"),
        "let evaluations = 0;\nevaluations++;\nexport default function(pixy) {\n  pixy.registerCommand(\"once\", { description: `evaluated ${evaluations}`, handler: async () => {} });\n  pixy.on(\"agent_start\", async () => {});\n}",
    );
    let mut loader = fx.loader(DefaultResourceLoaderOptions::default());
    reload(&mut loader).await;
    let result = loader.get_extensions();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        command_descriptions(result),
        [("once".to_owned(), Some("evaluated 1".to_owned()))]
    );
    assert!(
        result
            .runner
            .has_handlers::<pixy_core::core::extensions::AgentStartEvent>()
    );
}

#[tokio::test]
async fn should_load_user_extensions_before_trust_and_reuse_them_after_trust_resolves() {
    let fx = Fx::new();
    let user = fx.agent.join("extensions").join("user.ts");
    let project = fx
        .cwd
        .join(CONFIG_DIR_NAME)
        .join("extensions")
        .join("project.ts");
    fx.write(
        &user,
        "let loads = 0;\nloads++;\nexport default function(pixy) {\n  pixy.on(\"project_trust\", () => ({ trusted: \"yes\" }));\n  pixy.registerCommand(\"user-trust\", { description: `user trust ${loads}`, handler: async () => {} });\n}",
    );
    fx.write(
        &project,
        &command_extension(&[("project-trusted", "project trusted")]),
    );
    let mut loader = fx.loader_with(fx.files(false), DefaultResourceLoaderOptions::default());
    let user_text = user.to_string_lossy().into_owned();
    loader
        .reload(ResourceLoaderReloadOptions {
            resolve_project_trust: Some(Box::new(move |pre| {
                let paths = extension_paths(pre);
                assert_eq!(paths, vec![user_text]);
                Box::pin(async { true })
            })),
        })
        .await
        .unwrap();
    let result = loader.get_extensions();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        extension_paths(result),
        [project, user].map(|path| path.to_string_lossy().into_owned())
    );
    let described = command_descriptions(result);
    assert!(described.contains(&("user-trust".to_owned(), Some("user trust 1".to_owned()))));
}

#[tokio::test]
async fn should_reuse_the_pre_trust_extension_instance_after_trust_resolves() {
    let fx = Fx::new();
    let user = fx.agent.join("extensions/user.ts");
    fx.write(
        &user,
        "let trustCalls = 0;\nexport default function(pixy) {\n  pixy.on(\"project_trust\", () => { trustCalls++; return { trusted: \"yes\" }; });\n  pixy.registerCommand(\"count\", { handler: async (_args, ctx) => { ctx.ui.notify(String(trustCalls)); } });\n}",
    );
    let mut loader = fx.loader_with(fx.files(false), DefaultResourceLoaderOptions::default());
    let cwd = fx.cwd.clone();
    loader
        .reload(ResourceLoaderReloadOptions {
            resolve_project_trust: Some(Box::new(move |pre| {
                let runner = pre.runner.clone();
                Box::pin(async move {
                    let context = pixy_core::core::extensions::ProjectTrustContext {
                        cwd: cwd.clone(),
                        mode: pixy_core::core::extensions::ExtensionMode::Print,
                        ui: None,
                    };
                    let (result, errors) = pixy_core::core::extensions::emit_project_trust_event(
                        &runner,
                        pixy_core::core::extensions::ProjectTrustEvent { cwd },
                        &context,
                    )
                    .await;
                    assert!(errors.is_empty(), "{errors:?}");
                    result.is_some()
                })
            })),
        })
        .await
        .unwrap();
    let result = loader.get_extensions();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    struct Notes(Mutex<Vec<String>>);
    impl pixy_core::core::extensions::ExtensionUIContext for Notes {
        fn notify(
            &self,
            message: &str,
            _level: Option<pixy_core::core::extensions::NotificationLevel>,
        ) {
            self.0.lock().push(message.to_owned());
        }
    }
    let notes = Arc::new(Notes(Mutex::default()));
    result.runner.set_ui_context(
        Some(notes.clone()),
        pixy_core::core::extensions::ExtensionMode::Tui,
    );
    let command = result.runner.get_command("count").unwrap();
    (command.command.options.handler)((String::new(), result.runner.create_command_context()))
        .await
        .unwrap();
    assert_eq!(*notes.0.lock(), ["1"]);
}
