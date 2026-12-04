use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_core::{
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        package_manager::{
            DefaultPackageManager, PackageManagerOptions, ParsedSource, ResolvedPaths,
            ResolvedResource, SharedSettingsManager,
        },
        session_environment::SessionEnvironment,
        settings_manager::{Settings, SettingsManager, SettingsManagerCreateOptions},
        source_info::{SourceOrigin, SourceScope},
    },
};
use pixy_identity::EXTENSION_PACKAGE_MANIFEST;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fx {
    _dir: TempDir,
    temp: PathBuf,
    agent: PathBuf,
    environment: SessionEnvironment,
    settings: SharedSettingsManager,
    pm: DefaultPackageManager,
}

fn environment(home: &Path) -> SessionEnvironment {
    SessionEnvironment::new(home, home, |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

impl Fx {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let temp = dir.path().to_owned();
        let agent = temp.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let environment = environment(&temp);
        let settings: SharedSettingsManager = Arc::new(Mutex::new(SettingsManager::in_memory(
            &environment,
            Settings::new(),
            SettingsManagerCreateOptions::default(),
        )));
        let pm = Self::manager(&environment, &temp, &agent, &settings, &[]);
        Self {
            _dir: dir,
            temp,
            agent,
            environment,
            settings,
            pm,
        }
    }

    fn manager(
        environment: &SessionEnvironment,
        cwd: &Path,
        agent: &Path,
        settings: &SharedSettingsManager,
        builtin: &[&str],
    ) -> DefaultPackageManager {
        DefaultPackageManager::new(PackageManagerOptions {
            environment: environment.clone(),
            cwd: cwd.to_owned(),
            agent_dir: agent.to_owned(),
            settings_manager: settings.clone(),
            builtin_extensions: builtin.iter().map(|name| (*name).to_owned()).collect(),
        })
    }

    fn pm_at(&self, cwd: &Path) -> DefaultPackageManager {
        Self::manager(&self.environment, cwd, &self.agent, &self.settings, &[])
    }

    fn write(&self, path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn skill(&self, path: &Path, name: &str, description: &str) {
        self.write(
            path,
            &format!("---\nname: {name}\ndescription: {description}\n---\nContent"),
        );
    }

    fn ext(&self, path: &Path) {
        self.write(path, "export default function() {}");
    }

    fn resolve(&self) -> ResolvedPaths {
        self.pm.resolve().unwrap()
    }

    fn set_ext(&self, paths: &[&str]) {
        self.settings.lock().set_extension_paths(strs(paths));
    }

    fn set_skills(&self, paths: &[&str]) {
        self.settings.lock().set_skill_paths(strs(paths));
    }

    fn set_prompts(&self, paths: &[&str]) {
        self.settings.lock().set_prompt_template_paths(strs(paths));
    }

    fn set_themes(&self, paths: &[&str]) {
        self.settings.lock().set_theme_paths(strs(paths));
    }

    fn set_packages(&self, packages: Vec<Value>) {
        self.settings.lock().set_packages(packages);
    }

    fn set_project_packages(&self, packages: Vec<Value>) {
        self.settings.lock().set_project_packages(packages).unwrap();
    }

    fn global_packages(&self) -> Vec<Value> {
        self.settings
            .lock()
            .get_global_settings()
            .get("packages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }
}

fn strs(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn norm(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn ends(resource: &ResolvedResource, suffix: &str) -> bool {
    norm(&resource.path).ends_with(&suffix.replace('\\', "/"))
}

fn includes(resource: &ResolvedResource, part: &str) -> bool {
    norm(&resource.path).contains(part)
}

fn enabled_end(list: &[ResolvedResource], suffix: &str) -> bool {
    list.iter().any(|r| ends(r, suffix) && r.enabled)
}

fn disabled_end(list: &[ResolvedResource], suffix: &str) -> bool {
    list.iter().any(|r| ends(r, suffix) && !r.enabled)
}

fn enabled_inc(list: &[ResolvedResource], part: &str) -> bool {
    list.iter().any(|r| includes(r, part) && r.enabled)
}

fn disabled_inc(list: &[ResolvedResource], part: &str) -> bool {
    list.iter().any(|r| includes(r, part) && !r.enabled)
}

fn has_path(list: &[ResolvedResource], path: &Path) -> bool {
    list.iter().any(|r| r.path == path)
}

fn enabled_path(list: &[ResolvedResource], path: &Path) -> bool {
    list.iter().any(|r| r.path == path && r.enabled)
}

fn find<'a>(list: &'a [ResolvedResource], path: &Path) -> &'a ResolvedResource {
    list.iter().find(|r| r.path == path).unwrap()
}

fn manifest(dir: &Path, value: Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.json"), value.to_string()).unwrap();
}

#[test]
fn should_return_no_package_sourced_paths_when_no_sources_configured() {
    let fx = Fx::new();
    let result = fx.resolve();
    assert!(result.extensions.is_empty());
    assert!(result.prompts.is_empty());
    assert!(result.themes.is_empty());
    assert!(
        result
            .skills
            .iter()
            .all(|r| r.metadata.source == "auto" && r.metadata.origin == SourceOrigin::TopLevel)
    );
}

#[test]
fn should_resolve_local_extension_paths_from_settings() {
    let fx = Fx::new();
    let path = fx.agent.join("extensions").join("my-extension.ts");
    fx.ext(&path);
    fx.set_ext(&["extensions/my-extension.ts"]);
    assert!(enabled_path(&fx.resolve().extensions, &path));
}

#[test]
fn should_resolve_built_in_extensions_with_user_exclusions_and_project_overrides() {
    let fx = Fx::new();
    let pm = Fx::manager(
        &fx.environment,
        &fx.temp,
        &fx.agent,
        &fx.settings,
        &["mcp", "llama.cpp"],
    );
    let builtins = || -> Vec<(String, bool, String, SourceScope)> {
        pm.resolve()
            .unwrap()
            .extensions
            .into_iter()
            .map(|r| {
                (
                    r.path.to_string_lossy().into_owned(),
                    r.enabled,
                    r.metadata.source,
                    r.metadata.scope,
                )
            })
            .collect()
    };
    let row = |name: &str, enabled: bool, scope: SourceScope| {
        (name.to_owned(), enabled, "builtin".to_owned(), scope)
    };
    assert_eq!(
        builtins(),
        vec![
            row("builtin:mcp", true, SourceScope::User),
            row("builtin:llama.cpp", true, SourceScope::User)
        ]
    );
    fx.set_ext(&["-builtin:mcp"]);
    fx.settings
        .lock()
        .set_project_extension_paths(strs(&["+builtin:mcp", "-builtin:llama.cpp"]))
        .unwrap();
    assert_eq!(
        builtins(),
        vec![
            row("builtin:mcp", true, SourceScope::Project),
            row("builtin:llama.cpp", false, SourceScope::Project)
        ]
    );
    fx.settings
        .lock()
        .set_project_extension_paths(Vec::new())
        .unwrap();
    assert_eq!(
        builtins(),
        vec![
            row("builtin:mcp", false, SourceScope::User),
            row("builtin:llama.cpp", true, SourceScope::User)
        ]
    );
}

#[test]
fn should_resolve_skill_paths_from_settings() {
    let fx = Fx::new();
    let skill_file = fx.agent.join("skills").join("my-skill").join("SKILL.md");
    fx.skill(&skill_file, "test-skill", "A test skill");
    fx.set_skills(&["skills"]);
    assert!(enabled_path(&fx.resolve().skills, &skill_file));
}

#[test]
fn should_auto_discover_root_markdown_skills_from_pi_skill_dirs() {
    let fx = Fx::new();
    let skill_file = fx.agent.join("skills").join("single-file.md");
    fx.skill(&skill_file, "single-file", "A root markdown skill");
    assert!(enabled_path(&fx.resolve().skills, &skill_file));
}

#[test]
fn should_resolve_project_paths_relative_to_pi() {
    let fx = Fx::new();
    let path = fx
        .temp
        .join(CONFIG_DIR_NAME)
        .join("extensions")
        .join("project-ext.ts");
    fx.ext(&path);
    fx.settings
        .lock()
        .set_project_extension_paths(strs(&["extensions/project-ext.ts"]))
        .unwrap();
    assert!(enabled_path(&fx.resolve().extensions, &path));
}

#[test]
fn should_auto_discover_user_prompts_with_overrides() {
    let fx = Fx::new();
    let path = fx.agent.join("prompts").join("auto.md");
    fx.write(&path, "Auto prompt");
    fx.set_prompts(&["!prompts/auto.md"]);
    assert!(
        fx.resolve()
            .prompts
            .iter()
            .any(|r| r.path == path && !r.enabled)
    );
}

#[cfg(unix)]
#[test]
fn should_resolve_symlinked_user_and_project_resources_once() {
    use std::os::unix::fs::symlink;
    let fx = Fx::new();
    let shared = fx.temp.join("shared-resources");
    fx.ext(&shared.join("extensions").join("shared.ts"));
    fx.skill(
        &shared.join("skills").join("shared-skill").join("SKILL.md"),
        "shared-skill",
        "Shared skill",
    );
    fx.write(&shared.join("prompts").join("shared.md"), "Shared prompt");
    fx.write(
        &shared.join("themes").join("shared.json"),
        "{\"name\":\"shared-theme\"}",
    );
    fs::create_dir_all(fx.temp.join(CONFIG_DIR_NAME)).unwrap();
    for kind in ["extensions", "skills", "prompts", "themes"] {
        symlink(shared.join(kind), fx.agent.join(kind)).unwrap();
        symlink(shared.join(kind), fx.temp.join(CONFIG_DIR_NAME).join(kind)).unwrap();
    }
    let result = fx.resolve();
    assert_eq!(
        (
            result.extensions.len(),
            result.skills.len(),
            result.prompts.len(),
            result.themes.len()
        ),
        (1, 1, 1, 1)
    );
    assert_eq!(result.extensions[0].metadata.scope, SourceScope::Project);
    assert_eq!(result.skills[0].metadata.scope, SourceScope::Project);
    assert_eq!(result.prompts[0].metadata.scope, SourceScope::Project);
    assert_eq!(result.themes[0].metadata.scope, SourceScope::Project);
}

#[test]
fn should_auto_discover_project_prompts_with_overrides() {
    let fx = Fx::new();
    let path = fx.temp.join(CONFIG_DIR_NAME).join("prompts").join("is.md");
    fx.write(&path, "Is prompt");
    fx.settings
        .lock()
        .set_project_prompt_template_paths(strs(&["!prompts/is.md"]))
        .unwrap();
    assert!(
        fx.resolve()
            .prompts
            .iter()
            .any(|r| r.path == path && !r.enabled)
    );
}

#[test]
fn should_resolve_directory_with_package_json_pi_extensions_in_extensions_setting() {
    let fx = Fx::new();
    let pkg = fx.temp.join("my-extensions-pkg");
    manifest(
        &pkg,
        json!({"name": "my-extensions-pkg", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./extensions/clip.ts", "./extensions/cost.ts"]}}),
    );
    fx.ext(&pkg.join("extensions").join("clip.ts"));
    fx.ext(&pkg.join("extensions").join("cost.ts"));
    fx.write(
        &pkg.join("extensions").join("helper.ts"),
        "export const x = 1;",
    );
    fx.set_ext(&[&pkg.to_string_lossy()]);
    let result = fx.resolve();
    assert!(enabled_path(
        &result.extensions,
        &pkg.join("extensions").join("clip.ts")
    ));
    assert!(enabled_path(
        &result.extensions,
        &pkg.join("extensions").join("cost.ts")
    ));
    assert!(!result.extensions.iter().any(|r| ends(r, "helper.ts")));
}

#[test]
fn should_use_the_agent_dir_as_base_dir_for_user_pi_agent_skills() {
    let fx = Fx::new();
    let path = fx.agent.join("skills").join("user-pi").join("SKILL.md");
    fx.write(&path, "---\nname: user-pi\ndescription: user pi\n---\n");
    let result = fx.resolve();
    let skill = find(&result.skills, &path);
    assert_eq!(skill.metadata.source, "auto");
    assert_eq!(skill.metadata.scope, SourceScope::User);
    assert_eq!(skill.metadata.base_dir.as_deref(), Some(fx.agent.as_path()));
}

#[test]
fn should_use_the_project_pi_dir_as_base_dir_for_project_pi_skills() {
    let fx = Fx::new();
    let base = fx.temp.join(CONFIG_DIR_NAME);
    let path = base.join("skills").join("project-pi").join("SKILL.md");
    fx.write(
        &path,
        "---\nname: project-pi\ndescription: project pi\n---\n",
    );
    let result = fx.resolve();
    let skill = find(&result.skills, &path);
    assert_eq!(skill.metadata.source, "auto");
    assert_eq!(skill.metadata.scope, SourceScope::Project);
    assert_eq!(skill.metadata.base_dir.as_deref(), Some(base.as_path()));
}

#[test]
fn should_use_home_agents_as_base_dir_for_user_agents_skills() {
    let fx = Fx::new();
    let base = fx.temp.join(".agents");
    let path = base.join("skills").join("user-agents").join("SKILL.md");
    fx.write(
        &path,
        "---\nname: user-agents\ndescription: user agents\n---\n",
    );
    let result = fx.resolve();
    let skill = find(&result.skills, &path);
    assert_eq!(skill.metadata.source, "auto");
    assert_eq!(skill.metadata.scope, SourceScope::User);
    assert_eq!(skill.metadata.base_dir.as_deref(), Some(base.as_path()));
}

#[test]
fn should_use_each_project_agents_dir_as_base_dir_for_project_agents_skills() {
    let fx = Fx::new();
    let repo = fx.temp.join("repo");
    let nested = repo.join("packages").join("feature");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    let repo_base = repo.join(".agents");
    let repo_skill = repo_base.join("skills").join("repo").join("SKILL.md");
    fx.write(&repo_skill, "---\nname: repo\ndescription: repo\n---\n");
    let package_base = repo.join("packages").join(".agents");
    let package_skill = package_base.join("skills").join("package").join("SKILL.md");
    fx.write(
        &package_skill,
        "---\nname: package\ndescription: package\n---\n",
    );
    let result = fx.pm_at(&nested).resolve().unwrap();
    for (path, base) in [(&repo_skill, &repo_base), (&package_skill, &package_base)] {
        let skill = find(&result.skills, path);
        assert_eq!(skill.metadata.source, "auto");
        assert_eq!(skill.metadata.scope, SourceScope::Project);
        assert_eq!(skill.metadata.base_dir.as_deref(), Some(base.as_path()));
    }
}

#[test]
fn should_scan_agents_skills_from_cwd_up_to_git_repo_root() {
    let fx = Fx::new();
    let repo = fx.temp.join("repo");
    let nested = repo.join("packages").join("feature");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    let above = fx.temp.join(".agents/skills/above-repo/SKILL.md");
    fx.write(&above, "---\nname: above-repo\ndescription: above\n---\n");
    let root = repo.join(".agents/skills/repo-root/SKILL.md");
    fx.write(&root, "---\nname: repo-root\ndescription: repo\n---\n");
    let nested_skill = repo.join("packages/.agents/skills/nested/SKILL.md");
    fx.write(
        &nested_skill,
        "---\nname: nested\ndescription: nested\n---\n",
    );
    let result = fx.pm_at(&nested).resolve().unwrap();
    assert!(enabled_path(&result.skills, &root));
    assert!(enabled_path(&result.skills, &nested_skill));
    assert!(
        result
            .skills
            .iter()
            .all(|r| r.path != above || r.metadata.scope == SourceScope::User)
    );
}

#[test]
fn should_scan_agents_skills_up_to_filesystem_root_when_not_in_a_git_repo() {
    let fx = Fx::new();
    let root_dir = fx.temp.join("non-repo");
    let nested = root_dir.join("a").join("b");
    fs::create_dir_all(&nested).unwrap();
    let root_skill = root_dir.join(".agents/skills/root/SKILL.md");
    fx.write(&root_skill, "---\nname: root\ndescription: root\n---\n");
    let middle = root_dir.join("a/.agents/skills/middle/SKILL.md");
    fx.write(&middle, "---\nname: middle\ndescription: middle\n---\n");
    let result = fx.pm_at(&nested).resolve().unwrap();
    assert!(enabled_path(&result.skills, &root_skill));
    assert!(enabled_path(&result.skills, &middle));
}

#[test]
fn should_ignore_root_markdown_files_in_agents_skills_but_discover_nested_markdown_skills() {
    let fx = Fx::new();
    let dir = fx.temp.join(".agents").join("skills");
    let root_skill = dir.join("root-file.md");
    let nested = dir.join("nested-skill").join("SKILL.md");
    let nested_md = dir.join("third-party").join("child-skill.md");
    let deep = dir.join("third-party/vendor/pack/deep-skill.md");
    fx.write(
        &root_skill,
        "---\nname: root-file\ndescription: Root markdown file\n---\n",
    );
    fx.write(
        &nested,
        "---\nname: nested-skill\ndescription: Nested skill\n---\n",
    );
    fx.write(
        &nested_md,
        "---\nname: child-skill\ndescription: Nested markdown skill\n---\n",
    );
    fx.write(
        &deep,
        "---\nname: deep-skill\ndescription: Deep markdown skill\n---\n",
    );
    let work = fx.temp.join("work");
    fs::create_dir_all(&work).unwrap();
    let result = fx.pm_at(&work).resolve().unwrap();
    assert!(!has_path(&result.skills, &root_skill));
    assert!(enabled_path(&result.skills, &nested));
    assert!(enabled_path(&result.skills, &nested_md));
    assert!(enabled_path(&result.skills, &deep));
}

#[test]
fn should_keep_home_agents_skills_user_scoped_when_cwd_is_under_home_in_a_non_git_directory() {
    let fx = Fx::new();
    let cwd = fx.temp.join("scratch").join("nested");
    let local_agent = fx.temp.join(CONFIG_DIR_NAME).join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&local_agent).unwrap();
    let home_skill = fx.temp.join(".agents/skills/home-skill/SKILL.md");
    fx.write(
        &home_skill,
        "---\nname: home-skill\ndescription: home\n---\n",
    );
    let pm = Fx::manager(&fx.environment, &cwd, &local_agent, &fx.settings, &[]);
    let result = pm.resolve().unwrap();
    let matching: Vec<_> = result
        .skills
        .iter()
        .filter(|r| r.path == home_skill)
        .collect();
    assert_eq!(matching.len(), 1);
    assert!(matching[0].enabled);
    assert_eq!(matching[0].metadata.scope, SourceScope::User);
    assert_eq!(matching[0].metadata.source, "auto");
}

#[cfg(unix)]
#[test]
fn should_dedupe_user_skill_entries_when_pi_agent_skills_is_a_symlink_to_agents_skills() {
    let fx = Fx::new();
    let agents_skills = fx.temp.join(".agents").join("skills");
    fs::create_dir_all(&agents_skills).unwrap();
    std::os::unix::fs::symlink(&agents_skills, fx.agent.join("skills")).unwrap();
    fx.write(
        &agents_skills.join("foo").join("SKILL.md"),
        "---\nname: foo\ndescription: foo\n---\n",
    );
    let result = fx.resolve();
    assert_eq!(
        result
            .skills
            .iter()
            .filter(|r| ends(r, "foo/SKILL.md"))
            .count(),
        1
    );
}

#[test]
fn should_respect_gitignore_in_skill_directories() {
    let fx = Fx::new();
    let skills = fx.agent.join("skills");
    fx.write(&skills.join(".gitignore"), "venv\n__pycache__\n");
    fx.skill(
        &skills.join("good-skill").join("SKILL.md"),
        "good-skill",
        "Good",
    );
    fx.skill(&skills.join("venv/bad-skill/SKILL.md"), "bad-skill", "Bad");
    fx.set_skills(&["skills"]);
    let result = fx.resolve();
    assert!(enabled_inc(&result.skills, "good-skill"));
    assert!(!enabled_inc(&result.skills, "venv"));
}

#[test]
fn should_not_apply_parent_gitignore_to_pi_auto_discovery() {
    let fx = Fx::new();
    fx.write(&fx.temp.join(".gitignore"), &format!("{CONFIG_DIR_NAME}\n"));
    let path = fx
        .temp
        .join(CONFIG_DIR_NAME)
        .join("skills/auto-skill/SKILL.md");
    fx.skill(&path, "auto-skill", "Auto");
    assert!(enabled_path(&fx.resolve().skills, &path));
}

fn sources(fx: &Fx, list: &[&Path]) -> ResolvedPaths {
    let list: Vec<String> = list
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    fx.pm
        .resolve_extension_sources(&list, false, false)
        .unwrap()
}

#[test]
fn should_resolve_local_paths() {
    let fx = Fx::new();
    let path = fx.temp.join("ext.ts");
    fx.ext(&path);
    assert!(enabled_path(&sources(&fx, &[&path]).extensions, &path));
}

#[test]
fn should_handle_directories_with_pi_manifest() {
    let fx = Fx::new();
    let pkg = fx.temp.join("my-package");
    manifest(
        &pkg,
        json!({"name": "my-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./src/index.ts"], "skills": ["./skills"]}}),
    );
    fx.ext(&pkg.join("src").join("index.ts"));
    let skill = pkg.join("skills/my-skill/SKILL.md");
    fx.skill(&skill, "my-skill", "Test");
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_path(
        &result.extensions,
        &pkg.join("src").join("index.ts")
    ));
    assert!(enabled_path(&result.skills, &skill));
}

#[test]
fn should_keep_pi_manifest_entries_with_leading_tilde_package_relative() {
    let fx = Fx::new();
    let pkg = fx.temp.join("tilde-manifest-package");
    let direct_ext = pkg.join("~extensions").join("main.ts");
    let slash_ext = pkg.join("~").join("extensions").join("alt.ts");
    let direct_skill = pkg.join("~skills/direct-skill/SKILL.md");
    let slash_skill = pkg.join("~/skills/slash-skill/SKILL.md");
    fx.ext(&direct_ext);
    fx.ext(&slash_ext);
    fx.skill(&direct_skill, "direct-skill", "Direct");
    fx.skill(&slash_skill, "slash-skill", "Slash");
    manifest(
        &pkg,
        json!({"name": "tilde-manifest-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["~extensions/main.ts", "~/extensions/alt.ts"], "skills": ["~skills", "~/skills"]}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_path(&result.extensions, &direct_ext));
    assert!(enabled_path(&result.extensions, &slash_ext));
    assert!(enabled_path(&result.skills, &direct_skill));
    assert!(enabled_path(&result.skills, &slash_skill));
}

#[test]
fn should_expose_manifest_changelog_path_on_package_resources() {
    let fx = Fx::new();
    let pkg = fx.temp.join("changelog-manifest-package");
    let extension = pkg.join("src").join("index.ts");
    let changelog = pkg.join("docs").join("CHANGELOG.md");
    fx.ext(&extension);
    fx.write(&changelog, "## [1.0.0]\n\n- Initial release");
    manifest(
        &pkg,
        json!({"name": "changelog-manifest-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["src/index.ts"], "changelogPath": "docs/CHANGELOG.md"}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert_eq!(
        find(&result.extensions, &extension)
            .metadata
            .changelog_path
            .as_deref(),
        Some(changelog.as_path())
    );
}

#[test]
fn should_expose_package_changelog_md_by_convention() {
    let fx = Fx::new();
    let pkg = fx.temp.join("changelog-convention-package");
    let extension = pkg.join("extensions").join("index.ts");
    let changelog = pkg.join("CHANGELOG.md");
    fx.ext(&extension);
    fx.write(&changelog, "## [1.0.0]\n\n- Initial release");
    let result = sources(&fx, &[&pkg]);
    assert_eq!(
        find(&result.extensions, &extension)
            .metadata
            .changelog_path
            .as_deref(),
        Some(changelog.as_path())
    );
}

#[test]
fn should_still_auto_discover_resources_when_pi_manifest_only_declares_changelog_path() {
    let fx = Fx::new();
    let pkg = fx.temp.join("changelog-only-manifest-package");
    let extension = pkg.join("extensions").join("index.ts");
    let changelog = pkg.join("CHANGELOG.md");
    fx.ext(&extension);
    fx.write(&changelog, "## [1.0.0]\n\n- Initial release");
    manifest(
        &pkg,
        json!({"name": "changelog-only-manifest-package", (EXTENSION_PACKAGE_MANIFEST): {"changelogPath": "CHANGELOG.md"}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert_eq!(
        find(&result.extensions, &extension)
            .metadata
            .changelog_path
            .as_deref(),
        Some(changelog.as_path())
    );
}

#[test]
fn should_ignore_manifest_changelog_path_outside_the_package_root() {
    let fx = Fx::new();
    let pkg = fx.temp.join("unsafe-changelog-package");
    let extension = pkg.join("src").join("index.ts");
    fx.ext(&extension);
    fx.write(&fx.temp.join("CHANGELOG.md"), "## [1.0.0]\n\n- Outside");
    fx.write(
        &pkg.join("CHANGELOG.md"),
        "## [1.0.0]\n\n- Fallback should not be used",
    );
    manifest(
        &pkg,
        json!({"name": "unsafe-changelog-package", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["src/index.ts"], "changelogPath": "../CHANGELOG.md"}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert_eq!(
        find(&result.extensions, &extension).metadata.changelog_path,
        None
    );
}

#[test]
fn should_handle_directories_with_auto_discovery_layout() {
    let fx = Fx::new();
    let pkg = fx.temp.join("auto-pkg");
    fx.ext(&pkg.join("extensions").join("main.ts"));
    fx.write(&pkg.join("themes").join("dark.json"), "{}");
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "main.ts"));
    assert!(enabled_end(&result.themes, "dark.json"));
}

#[test]
fn should_stop_recursing_when_a_package_skill_directory_contains_skill_md() {
    let fx = Fx::new();
    let pkg = fx.temp.join("skill-root-pkg");
    let root_skill = pkg.join("skills/root-skill/SKILL.md");
    let nested = pkg.join("skills/root-skill/nested-skill/SKILL.md");
    fx.write(
        &root_skill,
        "---\nname: root-skill\ndescription: Root skill\n---\n",
    );
    fx.write(
        &nested,
        "---\nname: nested-skill\ndescription: Nested skill\n---\n",
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_path(&result.skills, &root_skill));
    assert!(!has_path(&result.skills, &nested));
}

fn parse(fx: &Fx, source: &str) -> ParsedSource {
    fx.pm.parse_source(source)
}

fn git(fx: &Fx, source: &str) -> pixy_core::core::package_manager::GitSource {
    match parse(fx, source) {
        ParsedSource::Git(git) => git,
        other => panic!("expected git source for {source}: {other:?}"),
    }
}

fn is_local(fx: &Fx, source: &str) -> bool {
    matches!(parse(fx, source), ParsedSource::Local(_))
}

fn identity(fx: &Fx, source: &str) -> String {
    fx.pm.get_package_identity(source, None).unwrap()
}

#[test]
fn should_parse_package_source_types_from_docs_examples() {
    let fx = Fx::new();
    for (source, pinned) in [
        ("npm:@scope/pkg@1.2.3", true),
        ("npm:@scope/pkg@^1.2.3", false),
        ("npm:pkg", false),
    ] {
        let ParsedSource::Npm(npm) = parse(&fx, source) else {
            panic!("Expected npm source: {source}");
        };
        let exact = npm
            .version
            .as_deref()
            .is_some_and(pixy_core::core::package_manager::is_exact_npm_version);
        assert_eq!(exact, pinned, "{source}");
    }
    for source in [
        "git:github.com/user/repo@v1",
        "https://github.com/user/repo@v1",
        "git:git@github.com:user/repo@v1",
        "ssh://git@github.com/user/repo@v1",
    ] {
        assert!(
            matches!(parse(&fx, source), ParsedSource::Git(_)),
            "{source}"
        );
    }
    for source in [
        "/absolute/path/to/package",
        "./relative/path/to/package",
        "../relative/path/to/package",
    ] {
        assert!(is_local(&fx, source), "{source}");
    }
}

#[test]
fn should_never_parse_dot_relative_paths_as_git() {
    let fx = Fx::new();
    for source in ["./packages/agent-timers", "../packages/agent-timers"] {
        assert_eq!(parse(&fx, source), ParsedSource::Local(source.to_owned()));
    }
}

#[test]
fn should_reject_paths_outside_git_install_roots() {
    use pixy_core::core::package_manager::GitSource;
    let fx = Fx::new();
    let traversal = GitSource {
        repo: "git@evil.example:../../victim/repo".to_owned(),
        host: "evil.example".to_owned(),
        path: "../../victim/repo".to_owned(),
        r#ref: None,
        pinned: false,
    };
    for scope in [SourceScope::User, SourceScope::Project] {
        let error = fx.pm.git_install_path(&traversal, scope).unwrap_err();
        assert!(error.to_string().contains("outside package install root"));
    }
}

#[test]
fn should_store_global_local_packages_relative_to_agent_settings_base() {
    let fx = Fx::new();
    let pkg = fx.temp.join("packages").join("local-global-pkg");
    fx.ext(&pkg.join("extensions").join("index.ts"));
    assert!(
        fx.pm
            .add_source_to_settings("./packages/local-global-pkg", false)
            .unwrap()
    );
    let rel = pkg.strip_prefix(&fx.temp).unwrap();
    let expected = Path::new("..").join(rel).to_string_lossy().into_owned();
    assert_eq!(fx.global_packages(), vec![json!(expected)]);
}

#[test]
fn should_store_project_local_packages_relative_to_pi_settings_base() {
    let fx = Fx::new();
    let pkg = fx.temp.join("project-local-pkg");
    fx.ext(&pkg.join("extensions").join("index.ts"));
    assert!(
        fx.pm
            .add_source_to_settings("./project-local-pkg", true)
            .unwrap()
    );
    let settings = fx.settings.lock().get_project_settings();
    assert_eq!(
        settings.get("packages").unwrap(),
        &json!([Path::new("..").join("project-local-pkg").to_string_lossy()])
    );
}

#[test]
fn should_remove_local_package_entries_using_equivalent_path_forms() {
    let fx = Fx::new();
    let pkg = fx.temp.join("remove-local-pkg");
    fx.ext(&pkg.join("extensions").join("index.ts"));
    fx.pm
        .add_source_to_settings("./remove-local-pkg", false)
        .unwrap();
    let removed = fx
        .pm
        .remove_source_from_settings(&format!("{}/", pkg.display()), false)
        .unwrap();
    assert!(removed);
    assert!(fx.global_packages().is_empty());
}

#[test]
fn should_return_false_when_adding_the_same_git_source_with_the_same_ref() {
    let fx = Fx::new();
    assert!(
        fx.pm
            .add_source_to_settings("git:github.com/user/repo@v1", false)
            .unwrap()
    );
    assert!(
        !fx.pm
            .add_source_to_settings("git:github.com/user/repo@v1", false)
            .unwrap()
    );
    assert_eq!(
        fx.global_packages(),
        vec![json!("git:github.com/user/repo@v1")]
    );
}

#[test]
fn should_update_the_ref_when_adding_the_same_git_source_with_a_different_ref() {
    let fx = Fx::new();
    fx.pm
        .add_source_to_settings("git:github.com/user/repo@v1", false)
        .unwrap();
    assert!(
        fx.pm
            .add_source_to_settings("git:github.com/user/repo@v2", false)
            .unwrap()
    );
    assert_eq!(
        fx.global_packages(),
        vec![json!("git:github.com/user/repo@v2")]
    );
}

#[test]
fn should_preserve_package_filters_when_replacing_a_package_source_ref() {
    let fx = Fx::new();
    let entry = |source: &str| {
        json!({
            "source": source,
            "extensions": ["extensions/main.ts"],
            "skills": [],
            "prompts": ["prompts/review.md"],
            "themes": ["themes/dark.json"],
        })
    };
    fx.set_packages(vec![entry("git:github.com/user/repo@v1")]);
    assert!(
        fx.pm
            .add_source_to_settings("git:github.com/user/repo@v2", false)
            .unwrap()
    );
    assert_eq!(
        fx.global_packages(),
        vec![entry("git:github.com/user/repo@v2")]
    );
}

fn assert_git(fx: &Fx, source: &str, host: &str, path: &str, reference: Option<&str>) {
    let parsed = git(fx, source);
    assert_eq!(parsed.host, host, "{source}");
    assert_eq!(parsed.path, path, "{source}");
    assert_eq!(parsed.r#ref.as_deref(), reference, "{source}");
    assert_eq!(parsed.pinned, reference.is_some(), "{source}");
}

#[test]
fn should_parse_https_github_urls_correctly() {
    assert_git(
        &Fx::new(),
        "https://github.com/user/repo",
        "github.com",
        "user/repo",
        None,
    );
}

#[test]
fn should_parse_https_urls_with_git_prefix() {
    assert_git(
        &Fx::new(),
        "git:https://github.com/user/repo",
        "github.com",
        "user/repo",
        None,
    );
}

#[test]
fn should_parse_https_urls_with_ref() {
    assert_git(
        &Fx::new(),
        "https://github.com/user/repo@v1.2.3",
        "github.com",
        "user/repo",
        Some("v1.2.3"),
    );
}

#[test]
fn should_parse_host_path_shorthand_only_with_git_prefix() {
    assert_git(
        &Fx::new(),
        "git:github.com/user/repo",
        "github.com",
        "user/repo",
        None,
    );
}

#[test]
fn should_treat_host_path_shorthand_as_local_without_git_prefix() {
    assert!(is_local(&Fx::new(), "github.com/user/repo"));
}

#[test]
fn should_parse_https_urls_with_git_suffix() {
    assert_git(
        &Fx::new(),
        "https://github.com/user/repo.git",
        "github.com",
        "user/repo",
        None,
    );
}

#[test]
fn should_parse_gitlab_https_urls() {
    assert_git(
        &Fx::new(),
        "https://gitlab.com/user/repo",
        "gitlab.com",
        "user/repo",
        None,
    );
}

#[test]
fn should_parse_bitbucket_https_urls() {
    assert_git(
        &Fx::new(),
        "https://bitbucket.org/user/repo",
        "bitbucket.org",
        "user/repo",
        None,
    );
}

#[test]
fn should_parse_codeberg_https_urls() {
    assert_git(
        &Fx::new(),
        "https://codeberg.org/user/repo",
        "codeberg.org",
        "user/repo",
        None,
    );
}

#[test]
fn should_generate_correct_package_identity_for_protocol_and_git_prefixed_urls() {
    let fx = Fx::new();
    for source in [
        "https://github.com/user/repo",
        "https://github.com/user/repo@v1.0.0",
        "git:github.com/user/repo",
        "https://github.com/user/repo.git",
    ] {
        assert_eq!(
            identity(&fx, source),
            "git:github.com/user/repo",
            "{source}"
        );
    }
}

#[test]
fn should_deduplicate_git_urls_with_different_supported_formats() {
    let fx = Fx::new();
    let first = identity(&fx, "https://github.com/user/repo");
    assert_eq!(first, identity(&fx, "git:github.com/user/repo"));
    assert_eq!(first, identity(&fx, "https://github.com/user/repo.git"));
}

#[test]
fn should_handle_https_urls_with_refs_in_resolve() {
    let fx = Fx::new();
    let parsed = git(&fx, "https://github.com/user/repo@main");
    assert_eq!(parsed.r#ref.as_deref(), Some("main"));
    assert!(parsed.pinned);
    let parsed = git(&fx, "https://github.com/user/repo@feature/branch");
    assert_eq!(parsed.r#ref.as_deref(), Some("feature/branch"));
}

#[test]
fn should_expand_tilde_in_exclusion_and_exact_patterns() {
    let fx = Fx::new();
    let skills = fx.temp.join("extra").join("skills");
    for name in ["keep", "glob-excluded", "exact-excluded"] {
        fx.skill(&skills.join(name).join("SKILL.md"), name, name);
    }
    fx.set_skills(&[
        "~/extra/skills",
        "!~/extra/skills/glob-*",
        "-~/extra/skills/exact-excluded",
    ]);
    let result = fx.resolve();
    assert!(enabled_end(&result.skills, "keep/SKILL.md"));
    assert!(disabled_end(&result.skills, "glob-excluded/SKILL.md"));
    assert!(disabled_end(&result.skills, "exact-excluded/SKILL.md"));
}

#[test]
fn should_exclude_extensions_with_bang_pattern() {
    let fx = Fx::new();
    let dir = fx.agent.join("extensions");
    fx.ext(&dir.join("keep.ts"));
    fx.ext(&dir.join("remove.ts"));
    fx.set_ext(&["extensions", "!**/remove.ts"]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "keep.ts"));
    assert!(disabled_end(&result.extensions, "remove.ts"));
}

#[test]
fn should_filter_themes_with_glob_patterns() {
    let fx = Fx::new();
    for name in ["dark", "light", "funky"] {
        fx.write(&fx.agent.join("themes").join(format!("{name}.json")), "{}");
    }
    fx.set_themes(&["themes", "!funky.json"]);
    let result = fx.resolve();
    assert!(enabled_end(&result.themes, "dark.json"));
    assert!(enabled_end(&result.themes, "light.json"));
    assert!(disabled_end(&result.themes, "funky.json"));
}

#[test]
fn should_filter_prompts_with_exclusion_pattern() {
    let fx = Fx::new();
    fx.write(&fx.agent.join("prompts/review.md"), "Review code");
    fx.write(&fx.agent.join("prompts/explain.md"), "Explain code");
    fx.set_prompts(&["prompts", "!explain.md"]);
    let result = fx.resolve();
    assert!(enabled_end(&result.prompts, "review.md"));
    assert!(disabled_end(&result.prompts, "explain.md"));
}

#[test]
fn should_filter_skills_with_exclusion_pattern() {
    let fx = Fx::new();
    fx.skill(
        &fx.agent.join("skills/good-skill/SKILL.md"),
        "good-skill",
        "Good",
    );
    fx.skill(
        &fx.agent.join("skills/bad-skill/SKILL.md"),
        "bad-skill",
        "Bad",
    );
    fx.set_skills(&["skills", "!**/bad-skill"]);
    let result = fx.resolve();
    assert!(enabled_inc(&result.skills, "good-skill"));
    assert!(disabled_inc(&result.skills, "bad-skill"));
}

#[test]
fn should_work_without_patterns_backward_compatible() {
    let fx = Fx::new();
    let path = fx.agent.join("extensions").join("my-ext.ts");
    fx.ext(&path);
    fx.set_ext(&["extensions/my-ext.ts"]);
    assert!(enabled_path(&fx.resolve().extensions, &path));
}

#[test]
fn should_support_glob_patterns_in_manifest_extensions() {
    let fx = Fx::new();
    let pkg = fx.temp.join("manifest-pkg");
    fx.ext(&pkg.join("extensions/local.ts"));
    fx.ext(&pkg.join("node_modules/dep/extensions/remote.ts"));
    fx.ext(&pkg.join("node_modules/dep/extensions/skip.ts"));
    manifest(
        &pkg,
        json!({"name": "manifest-pkg", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["extensions", "node_modules/dep/extensions", "!**/skip.ts"]}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "local.ts"));
    assert!(enabled_end(&result.extensions, "remote.ts"));
    assert!(!result.extensions.iter().any(|r| ends(r, "skip.ts")));
}

#[test]
fn should_support_glob_patterns_in_manifest_skills() {
    let fx = Fx::new();
    let pkg = fx.temp.join("skill-manifest-pkg");
    fx.skill(
        &pkg.join("skills/good-skill/SKILL.md"),
        "good-skill",
        "Good",
    );
    fx.skill(&pkg.join("skills/bad-skill/SKILL.md"), "bad-skill", "Bad");
    manifest(
        &pkg,
        json!({"name": "skill-manifest-pkg", (EXTENSION_PACKAGE_MANIFEST): {"skills": ["skills", "!**/bad-skill"]}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_inc(&result.skills, "good-skill"));
    assert!(!result.skills.iter().any(|r| includes(r, "bad-skill")));
}

#[test]
fn should_expand_positive_glob_manifest_entries_before_collecting_skills() {
    let fx = Fx::new();
    let pkg = fx.temp.join("skill-manifest-glob-pkg");
    fx.skill(
        &pkg.join("plugins/pdf-to-markdown/skills/pdf-to-markdown/SKILL.md"),
        "pdf-to-markdown",
        "PDF to Markdown",
    );
    fx.skill(
        &pkg.join("plugins/nutrient-dws/skills/document-processor-api/SKILL.md"),
        "document-processor-api",
        "DWS",
    );
    manifest(
        &pkg,
        json!({"name": "skill-manifest-glob-pkg", (EXTENSION_PACKAGE_MANIFEST): {"skills": ["./plugins/*/skills"]}}),
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_inc(&result.skills, "pdf-to-markdown"));
    assert!(enabled_inc(&result.skills, "document-processor-api"));
}

#[cfg(unix)]
#[test]
fn should_sort_manifest_glob_matches_and_use_exact_entries_for_dot_paths_and_symlink_traversal() {
    let fx = Fx::new();
    let pkg = fx.temp.join("manifest-glob-semantics-pkg");
    let files = pkg.join("extension-files");
    let linked_source = pkg.join("linked-plugin-source");
    fx.ext(&files.join("z.ts"));
    fx.ext(&files.join("a.ts"));
    fx.ext(&files.join(".ignored.ts"));
    fx.ext(&files.join("nested").join(".hidden.ts"));
    fx.ext(&pkg.join("extension-groups/group/index.ts"));
    fx.write(
        &pkg.join("plugins/local/skills/local-skill/SKILL.md"),
        "---\nname: local-skill\ndescription: Local\n---\n",
    );
    fx.write(
        &linked_source.join("skills/linked-skill/SKILL.md"),
        "---\nname: linked-skill\ndescription: Linked\n---\n",
    );
    std::os::unix::fs::symlink(&linked_source, pkg.join("plugins").join("linked")).unwrap();
    manifest(
        &pkg,
        json!({"name": "manifest-glob-semantics-pkg", (EXTENSION_PACKAGE_MANIFEST): {
            "extensions": ["./extension-files/*.ts", "./extension-files/**/.ignored.ts", "./extension-files/nested/.hidden.ts", "./extension-groups/*/"],
            "skills": ["./plugins/*/skills", "./plugins/linked/skills"]
        }}),
    );
    let result = sources(&fx, &[&pkg]);
    let relative: Vec<PathBuf> = result
        .extensions
        .iter()
        .map(|r| r.path.strip_prefix(&pkg).unwrap().to_owned())
        .collect();
    assert_eq!(
        relative,
        vec![
            PathBuf::from("extension-files/a.ts"),
            PathBuf::from("extension-files/z.ts"),
            PathBuf::from("extension-files/nested/.hidden.ts"),
            PathBuf::from("extension-groups/group/index.ts"),
        ]
    );
    assert!(
        result
            .skills
            .iter()
            .any(|r| ends(r, "local-skill/SKILL.md"))
    );
    assert!(
        result
            .skills
            .iter()
            .any(|r| ends(r, "linked-skill/SKILL.md"))
    );
}

fn filter_entry(pkg: &Path, extensions: &[&str], themes: &[&str], skills: &[&str]) -> Value {
    json!({
        "source": pkg.to_string_lossy(),
        "extensions": extensions,
        "skills": skills,
        "prompts": [],
        "themes": themes,
    })
}

#[test]
fn should_apply_user_filters_on_top_of_manifest_filters_not_replace() {
    let fx = Fx::new();
    let pkg = fx.temp.join("layered-pkg");
    for name in ["foo", "bar", "baz"] {
        fx.ext(&pkg.join("extensions").join(format!("{name}.ts")));
    }
    manifest(
        &pkg,
        json!({"name": "layered-pkg", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["extensions", "!**/baz.ts"]}}),
    );
    fx.set_packages(vec![filter_entry(&pkg, &["!**/bar.ts"], &[], &[])]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "foo.ts"));
    assert!(disabled_end(&result.extensions, "bar.ts"));
    assert!(!result.extensions.iter().any(|r| ends(r, "baz.ts")));
}

#[test]
fn should_exclude_extensions_from_package_with_bang_pattern() {
    let fx = Fx::new();
    let pkg = fx.temp.join("pattern-pkg");
    for name in ["foo", "bar", "baz"] {
        fx.ext(&pkg.join("extensions").join(format!("{name}.ts")));
    }
    fx.set_packages(vec![filter_entry(&pkg, &["!**/baz.ts"], &[], &[])]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "foo.ts"));
    assert!(enabled_end(&result.extensions, "bar.ts"));
    assert!(disabled_end(&result.extensions, "baz.ts"));
}

#[test]
fn should_filter_themes_from_package() {
    let fx = Fx::new();
    let pkg = fx.temp.join("theme-pkg");
    fx.write(&pkg.join("themes/nice.json"), "{}");
    fx.write(&pkg.join("themes/ugly.json"), "{}");
    fx.set_packages(vec![filter_entry(&pkg, &[], &["!ugly.json"], &[])]);
    let result = fx.resolve();
    assert!(enabled_end(&result.themes, "nice.json"));
    assert!(disabled_end(&result.themes, "ugly.json"));
}

#[test]
fn should_combine_include_and_exclude_patterns() {
    let fx = Fx::new();
    let pkg = fx.temp.join("combo-pkg");
    for name in ["alpha", "beta", "gamma"] {
        fx.ext(&pkg.join("extensions").join(format!("{name}.ts")));
    }
    fx.set_packages(vec![filter_entry(
        &pkg,
        &["**/alpha.ts", "**/beta.ts", "!**/beta.ts"],
        &[],
        &[],
    )]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "alpha.ts"));
    assert!(disabled_end(&result.extensions, "beta.ts"));
    assert!(disabled_end(&result.extensions, "gamma.ts"));
}

#[test]
fn should_work_with_direct_paths_no_patterns() {
    let fx = Fx::new();
    let pkg = fx.temp.join("direct-pkg");
    fx.ext(&pkg.join("extensions/one.ts"));
    fx.ext(&pkg.join("extensions/two.ts"));
    fx.set_packages(vec![filter_entry(&pkg, &["extensions/one.ts"], &[], &[])]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "one.ts"));
    assert!(disabled_end(&result.extensions, "two.ts"));
}

#[test]
fn should_resolve_autoload_disabled_project_package_entries_as_deltas_over_global_packages() {
    let fx = Fx::new();
    let pkg = fx.agent.join("npm/node_modules/pi-tools");
    fx.write(
        &pkg.join("package.json"),
        &json!({"name": "pi-tools", "version": "1.0.0"}).to_string(),
    );
    fx.ext(&pkg.join("extensions/foo.ts"));
    fx.ext(&pkg.join("extensions/bar.ts"));
    fx.set_packages(vec![json!("npm:pi-tools")]);
    fx.set_project_packages(vec![
        json!({"source": "npm:pi-tools", "autoload": false, "extensions": ["-extensions/foo.ts"]}),
    ]);
    let result = fx.resolve();
    let foo = find(&result.extensions, &pkg.join("extensions/foo.ts"));
    let bar = find(&result.extensions, &pkg.join("extensions/bar.ts"));
    assert_eq!(
        (foo.enabled, foo.metadata.scope),
        (false, SourceScope::Project)
    );
    assert_eq!((bar.enabled, bar.metadata.scope), (true, SourceScope::User));
}

#[test]
fn should_resolve_autoload_disabled_package_entries_as_positive_only_without_a_global_package() {
    let fx = Fx::new();
    let pkg = fx.temp.join("positive-only-pkg");
    fx.ext(&pkg.join("extensions/foo.ts"));
    fx.ext(&pkg.join("extensions/bar.ts"));
    fx.write(&pkg.join("skills/foo/SKILL.md"), "# Foo\n");
    fx.set_project_packages(vec![
        json!({"source": "../positive-only-pkg", "autoload": false, "extensions": ["+extensions/foo.ts"]}),
    ]);
    let result = fx.resolve();
    let paths: Vec<_> = result.extensions.iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, vec![pkg.join("extensions/foo.ts")]);
    assert!(result.skills.is_empty());
}

#[test]
fn should_force_include_extensions_with_plus_pattern_after_exclusion() {
    let fx = Fx::new();
    let dir = fx.agent.join("extensions");
    for name in ["keep", "excluded", "force-back"] {
        fx.ext(&dir.join(format!("{name}.ts")));
    }
    fx.set_ext(&[
        "extensions",
        "!extensions/*.ts",
        "+extensions/force-back.ts",
    ]);
    let result = fx.resolve();
    assert!(disabled_end(&result.extensions, "keep.ts"));
    assert!(disabled_end(&result.extensions, "excluded.ts"));
    assert!(enabled_end(&result.extensions, "force-back.ts"));
}

#[test]
fn should_force_include_overrides_exclude_in_package_filters() {
    let fx = Fx::new();
    let pkg = fx.temp.join("force-pkg");
    for name in ["alpha", "beta", "gamma"] {
        fx.ext(&pkg.join("extensions").join(format!("{name}.ts")));
    }
    fx.set_packages(vec![filter_entry(
        &pkg,
        &["!**/*.ts", "+extensions/beta.ts"],
        &[],
        &[],
    )]);
    let result = fx.resolve();
    assert!(disabled_end(&result.extensions, "alpha.ts"));
    assert!(enabled_end(&result.extensions, "beta.ts"));
    assert!(disabled_end(&result.extensions, "gamma.ts"));
}

#[test]
fn should_force_include_multiple_resources() {
    let fx = Fx::new();
    let pkg = fx.temp.join("multi-force-pkg");
    for name in ["skill-a", "skill-b", "skill-c"] {
        fx.skill(&pkg.join("skills").join(name).join("SKILL.md"), name, "X");
    }
    fx.set_packages(vec![filter_entry(
        &pkg,
        &[],
        &[],
        &["!**/*", "+skills/skill-a", "+skills/skill-c"],
    )]);
    let result = fx.resolve();
    assert!(enabled_inc(&result.skills, "skill-a"));
    assert!(disabled_inc(&result.skills, "skill-b"));
    assert!(enabled_inc(&result.skills, "skill-c"));
}

#[test]
fn should_force_include_after_specific_exclusion() {
    let fx = Fx::new();
    let dir = fx.agent.join("extensions");
    fx.ext(&dir.join("a.ts"));
    fx.ext(&dir.join("b.ts"));
    fx.set_ext(&["extensions", "!extensions/b.ts", "+extensions/b.ts"]);
    let result = fx.resolve();
    assert!(enabled_end(&result.extensions, "a.ts"));
    assert!(enabled_end(&result.extensions, "b.ts"));
}

#[test]
fn should_handle_force_include_in_manifest_patterns() {
    let fx = Fx::new();
    let pkg = fx.temp.join("manifest-force-pkg");
    for name in ["one", "two", "three"] {
        fx.ext(&pkg.join("extensions").join(format!("{name}.ts")));
    }
    manifest(
        &pkg,
        json!({"name": "manifest-force-pkg", (EXTENSION_PACKAGE_MANIFEST): {"extensions": ["extensions", "!**/two.ts", "+extensions/two.ts"]}}),
    );
    let result = sources(&fx, &[&pkg]);
    for name in ["one.ts", "two.ts", "three.ts"] {
        assert!(enabled_end(&result.extensions, name), "{name}");
    }
}

#[test]
fn should_force_include_themes() {
    let fx = Fx::new();
    for name in ["dark", "light", "special"] {
        fx.write(&fx.agent.join("themes").join(format!("{name}.json")), "{}");
    }
    fx.set_themes(&["themes", "!themes/*.json", "+themes/special.json"]);
    let result = fx.resolve();
    assert!(disabled_end(&result.themes, "dark.json"));
    assert!(disabled_end(&result.themes, "light.json"));
    assert!(enabled_end(&result.themes, "special.json"));
}

#[test]
fn should_force_include_prompts() {
    let fx = Fx::new();
    for name in ["review", "explain", "debug"] {
        fx.write(&fx.agent.join("prompts").join(format!("{name}.md")), name);
    }
    fx.set_prompts(&["prompts", "!prompts/*.md", "+prompts/debug.md"]);
    let result = fx.resolve();
    assert!(disabled_end(&result.prompts, "review.md"));
    assert!(disabled_end(&result.prompts, "explain.md"));
    assert!(enabled_end(&result.prompts, "debug.md"));
}

#[test]
fn should_force_exclude_top_level_resources() {
    let fx = Fx::new();
    let dir = fx.agent.join("extensions");
    fx.ext(&dir.join("alpha.ts"));
    fx.ext(&dir.join("beta.ts"));
    fx.set_ext(&["extensions", "+extensions/alpha.ts", "-extensions/alpha.ts"]);
    let result = fx.resolve();
    assert!(disabled_end(&result.extensions, "alpha.ts"));
    assert!(enabled_end(&result.extensions, "beta.ts"));
}

#[test]
fn should_force_exclude_in_package_filters() {
    let fx = Fx::new();
    let pkg = fx.temp.join("force-exclude-pkg");
    fx.ext(&pkg.join("extensions/alpha.ts"));
    fx.ext(&pkg.join("extensions/beta.ts"));
    fx.set_packages(vec![filter_entry(
        &pkg,
        &[
            "extensions/*.ts",
            "+extensions/alpha.ts",
            "-extensions/alpha.ts",
        ],
        &[],
        &[],
    )]);
    let result = fx.resolve();
    assert!(disabled_end(&result.extensions, "alpha.ts"));
    assert!(enabled_end(&result.extensions, "beta.ts"));
}

#[test]
fn should_dedupe_same_local_package_in_global_and_project_project_wins() {
    let fx = Fx::new();
    let pkg = fx.temp.join("shared-pkg");
    fx.ext(&pkg.join("extensions/shared.ts"));
    let source = json!(pkg.to_string_lossy());
    fx.set_packages(vec![source.clone()]);
    fx.set_project_packages(vec![source.clone()]);
    let result = fx.resolve();
    let shared: Vec<_> = result
        .extensions
        .iter()
        .filter(|r| includes(r, "shared-pkg"))
        .collect();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].metadata.scope, SourceScope::Project);
}

#[test]
fn should_keep_both_if_different_packages() {
    let fx = Fx::new();
    let pkg1 = fx.temp.join("pkg1");
    let pkg2 = fx.temp.join("pkg2");
    fx.ext(&pkg1.join("extensions/from-pkg1.ts"));
    fx.ext(&pkg2.join("extensions/from-pkg2.ts"));
    fx.set_packages(vec![json!(pkg1.to_string_lossy())]);
    fx.set_project_packages(vec![json!(pkg2.to_string_lossy())]);
    let result = fx.resolve();
    assert!(result.extensions.iter().any(|r| includes(r, "pkg1")));
    assert!(result.extensions.iter().any(|r| includes(r, "pkg2")));
}

#[test]
fn should_dedupe_ssh_and_https_urls_for_same_repo() {
    let fx = Fx::new();
    assert_eq!(
        identity(&fx, "https://github.com/user/repo"),
        "git:github.com/user/repo"
    );
    assert_eq!(
        identity(&fx, "git:git@github.com:user/repo"),
        "git:github.com/user/repo"
    );
}

#[test]
fn should_dedupe_ssh_and_https_with_refs() {
    let fx = Fx::new();
    assert_eq!(
        identity(&fx, "https://github.com/user/repo@v1.0.0"),
        "git:github.com/user/repo"
    );
    assert_eq!(
        identity(&fx, "git:git@github.com:user/repo@v1.0.0"),
        "git:github.com/user/repo"
    );
}

#[test]
fn should_dedupe_ssh_url_with_ssh_protocol_and_git_at_format() {
    let fx = Fx::new();
    assert_eq!(
        identity(&fx, "ssh://git@github.com/user/repo"),
        identity(&fx, "git:git@github.com:user/repo")
    );
    assert_eq!(
        identity(&fx, "ssh://git@github.com/user/repo"),
        "git:github.com/user/repo"
    );
}

#[test]
fn should_dedupe_all_supported_url_formats_for_same_repo() {
    let fx = Fx::new();
    let identities: std::collections::HashSet<String> = [
        "https://github.com/user/repo",
        "https://github.com/user/repo.git",
        "ssh://git@github.com/user/repo",
        "git:https://github.com/user/repo",
        "git:github.com/user/repo",
        "git:git@github.com:user/repo",
        "git:git@github.com:user/repo.git",
    ]
    .iter()
    .map(|source| identity(&fx, source))
    .collect();
    assert_eq!(identities.len(), 1);
    assert!(identities.contains("git:github.com/user/repo"));
}

#[test]
fn should_keep_different_repos_separate_https_vs_ssh() {
    let fx = Fx::new();
    let first = identity(&fx, "https://github.com/user/repo1");
    let second = identity(&fx, "git:git@github.com:user/repo2");
    assert_eq!(first, "git:github.com/user/repo1");
    assert_eq!(second, "git:github.com/user/repo2");
    assert_ne!(first, second);
}

#[test]
fn should_only_load_index_ts_from_subdirectories_not_helper_modules() {
    let fx = Fx::new();
    let pkg = fx.temp.join("multifile-pkg");
    fx.write(
        &pkg.join("extensions/subagent/index.ts"),
        "import { helper } from \"./agents.ts\";",
    );
    fx.write(
        &pkg.join("extensions/subagent/agents.ts"),
        "export function helper() {}",
    );
    fx.write(
        &pkg.join("extensions/standalone.ts"),
        "export default function(api) {}",
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "subagent/index.ts"));
    assert!(enabled_end(&result.extensions, "standalone.ts"));
    assert!(!result.extensions.iter().any(|r| ends(r, "agents.ts")));
}

#[test]
fn should_respect_package_json_pi_extensions_manifest_in_subdirectories() {
    let fx = Fx::new();
    let pkg = fx.temp.join("manifest-subdir-pkg");
    let custom = pkg.join("extensions").join("custom");
    manifest(
        &custom,
        json!({(EXTENSION_PACKAGE_MANIFEST): {"extensions": ["./main.ts"]}}),
    );
    fx.write(&custom.join("main.ts"), "export default function(api) {}");
    fx.write(&custom.join("utils.ts"), "export const util = 1;");
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "custom/main.ts"));
    assert!(!result.extensions.iter().any(|r| ends(r, "utils.ts")));
}

#[test]
fn should_handle_mixed_top_level_files_and_subdirectories() {
    let fx = Fx::new();
    let pkg = fx.temp.join("mixed-pkg");
    fx.write(
        &pkg.join("extensions/simple.ts"),
        "export default function(api) {}",
    );
    fx.write(
        &pkg.join("extensions/complex/index.ts"),
        "export default function(api) {}",
    );
    fx.write(&pkg.join("extensions/complex/a.ts"), "export const a = 1;");
    fx.write(&pkg.join("extensions/complex/b.ts"), "export const b = 2;");
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "simple.ts"));
    assert!(enabled_end(&result.extensions, "complex/index.ts"));
    assert!(!result.extensions.iter().any(|r| ends(r, "complex/a.ts")));
    assert!(!result.extensions.iter().any(|r| ends(r, "complex/b.ts")));
    assert_eq!(result.extensions.iter().filter(|r| r.enabled).count(), 2);
}

#[test]
fn should_skip_subdirectories_without_index_ts_or_manifest() {
    let fx = Fx::new();
    let pkg = fx.temp.join("no-entry-pkg");
    fx.write(
        &pkg.join("extensions/broken/helper.ts"),
        "export const x = 1;",
    );
    fx.write(
        &pkg.join("extensions/broken/another.ts"),
        "export const y = 2;",
    );
    fx.write(
        &pkg.join("extensions/valid.ts"),
        "export default function(api) {}",
    );
    let result = sources(&fx, &[&pkg]);
    assert!(enabled_end(&result.extensions, "valid.ts"));
    assert_eq!(result.extensions.iter().filter(|r| r.enabled).count(), 1);
}

#[test]
fn should_skip_a_package_source_that_fails_to_install_and_report_it() {
    let fx = Fx::new();
    fx.set_project_packages(vec![json!("npm:broken-package")]);
    let result = fx.resolve();
    assert_eq!(result.install_failures.len(), 1);
    let failure = &result.install_failures[0];
    assert_eq!(failure.source, "npm:broken-package");
    assert_eq!(failure.scope, SourceScope::Project);
    assert_eq!(
        failure.message,
        pixy_core::core::package_manager::REMOTE_SOURCE_NOT_INSTALLED
    );
    assert!(result.extensions.is_empty());
}

#[test]
fn two_package_managers_do_not_share_settings_or_environment() {
    let first = Fx::new();
    let second = Fx::new();
    first.set_packages(vec![json!("npm:only-in-first")]);
    assert!(second.global_packages().is_empty());
    assert_eq!(first.resolve().install_failures.len(), 1);
    assert!(second.resolve().install_failures.is_empty());
}

#[test]
fn should_parse_https_url() {
    let parsed = git(&Fx::new(), "https://github.com/user/repo");
    assert_eq!(
        (parsed.host.as_str(), parsed.path.as_str()),
        ("github.com", "user/repo")
    );
}

#[test]
fn should_parse_ssh_url() {
    let parsed = git(&Fx::new(), "ssh://git@github.com/user/repo");
    assert_eq!(parsed.host, "github.com");
    assert_eq!(parsed.path, "user/repo");
    assert_eq!(parsed.repo, "ssh://git@github.com/user/repo");
}

#[test]
fn should_parse_git_at_host_path_format() {
    let parsed = git(&Fx::new(), "git:git@github.com:user/repo");
    assert_eq!(parsed.host, "github.com");
    assert_eq!(parsed.path, "user/repo");
    assert_eq!(parsed.repo, "git@github.com:user/repo");
    assert!(!parsed.pinned);
}

#[test]
fn should_parse_host_path_shorthand() {
    let parsed = git(&Fx::new(), "git:github.com/user/repo");
    assert_eq!(
        (parsed.host.as_str(), parsed.path.as_str()),
        ("github.com", "user/repo")
    );
}

#[test]
fn should_parse_shorthand_with_ref() {
    let parsed = git(&Fx::new(), "git:git@github.com:user/repo@v1.0.0");
    assert_eq!(parsed.r#ref.as_deref(), Some("v1.0.0"));
    assert!(parsed.pinned);
}

#[test]
fn should_treat_git_at_host_path_as_local_without_git_prefix() {
    assert!(is_local(&Fx::new(), "git@github.com:user/repo"));
}

#[test]
fn should_treat_host_path_shorthand_as_local_without_git_prefix_ssh() {
    assert!(is_local(&Fx::new(), "github.com/user/repo"));
}

#[test]
fn should_normalize_protocol_and_shorthand_prefixed_urls_to_same_identity() {
    let fx = Fx::new();
    let prefixed = identity(&fx, "git:git@github.com:user/repo");
    assert_eq!(prefixed, "git:github.com/user/repo");
    assert_eq!(prefixed, identity(&fx, "https://github.com/user/repo"));
    assert_eq!(prefixed, identity(&fx, "ssh://git@github.com/user/repo"));
}
