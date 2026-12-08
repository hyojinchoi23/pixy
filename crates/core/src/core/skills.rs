use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use indexmap::IndexMap;

use crate::utils::{
    frontmatter::parse_frontmatter,
    paths::{PathInputOptions, is_path_within},
    platform::HostPlatform,
};

use super::{
    diagnostics::{CollisionResourceType, ResourceCollision, ResourceDiagnostic},
    resource_support::{
        IgnoreSet, frontmatter_string, is_js_blank, js_length, read_dir_entries, relative_path,
        resolve_path, to_posix,
    },
    session_environment::SessionEnvironment,
    source_info::{
        SourceInfo, SourceScope, SyntheticSourceOptions, create_synthetic_source_info,
        get_resource_path_key,
    },
};

const MAX_NAME_LENGTH: usize = 64;
const MAX_DESCRIPTION_LENGTH: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub file_path: PathBuf,
    pub base_dir: PathBuf,
    pub source_info: SourceInfo,
    pub disable_model_invocation: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LoadSkillsResult {
    pub skills: Vec<Skill>,
    pub diagnostics: Vec<ResourceDiagnostic>,
}

fn validate_name(name: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let length = js_length(name);
    if length > MAX_NAME_LENGTH {
        errors.push(format!(
            "name exceeds {MAX_NAME_LENGTH} characters ({length})"
        ));
    }
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
    if !valid {
        errors.push(
            "name contains invalid characters (must be lowercase a-z, 0-9, hyphens only)"
                .to_owned(),
        );
    }
    if name.starts_with('-') || name.ends_with('-') {
        errors.push("name must not start or end with a hyphen".to_owned());
    }
    if name.contains("--") {
        errors.push("name must not contain consecutive hyphens".to_owned());
    }
    errors
}

fn validate_description(description: Option<&str>) -> Vec<String> {
    match description {
        Some(text) if !is_js_blank(text) => {
            let length = js_length(text);
            if length > MAX_DESCRIPTION_LENGTH {
                vec![format!(
                    "description exceeds {MAX_DESCRIPTION_LENGTH} characters ({length})"
                )]
            } else {
                Vec::new()
            }
        }
        _ => vec!["description is required".to_owned()],
    }
}

fn create_skill_source_info(file_path: &Path, base_dir: &Path, source: &str) -> SourceInfo {
    let options = match source {
        "user" => SyntheticSourceOptions {
            source: "local".to_owned(),
            scope: Some(SourceScope::User),
            base_dir: Some(base_dir.to_owned()),
            ..Default::default()
        },
        "project" => SyntheticSourceOptions {
            source: "local".to_owned(),
            scope: Some(SourceScope::Project),
            base_dir: Some(base_dir.to_owned()),
            ..Default::default()
        },
        "path" => SyntheticSourceOptions {
            source: "local".to_owned(),
            base_dir: Some(base_dir.to_owned()),
            ..Default::default()
        },
        other => SyntheticSourceOptions {
            source: other.to_owned(),
            base_dir: Some(base_dir.to_owned()),
            ..Default::default()
        },
    };
    create_synthetic_source_info(file_path, options)
}

pub fn load_skills_from_dir(dir: &Path, source: &str) -> LoadSkillsResult {
    load_skills_from_dir_internal(dir, source, true, None, dir)
}

fn load_skills_from_dir_internal(
    dir: &Path,
    source: &str,
    include_root_files: bool,
    ignore: Option<&mut IgnoreSet>,
    root: &Path,
) -> LoadSkillsResult {
    let mut result = LoadSkillsResult::default();
    if !dir.exists() {
        return result;
    }
    let mut owned;
    let ignore = match ignore {
        Some(ignore) => ignore,
        None => {
            owned = IgnoreSet::new(root);
            &mut owned
        }
    };
    ignore.add_rules(dir);

    let entries = read_dir_entries(dir);
    for entry in &entries {
        if entry.name != "SKILL.md" {
            continue;
        }
        let relative = to_posix(&relative_path(root, &entry.path));
        if !entry.is_file || ignore.ignores(&relative) {
            continue;
        }
        let loaded = load_skill_from_file(&entry.path, source);
        result.skills.extend(loaded.0);
        result.diagnostics.extend(loaded.1);
        return result;
    }

    for entry in &entries {
        if entry.name.starts_with('.') || entry.name == "node_modules" {
            continue;
        }
        let relative = to_posix(&relative_path(root, &entry.path));
        let ignore_path = if entry.is_dir {
            format!("{relative}/")
        } else {
            relative
        };
        if ignore.ignores(&ignore_path) {
            continue;
        }
        if entry.is_dir {
            let sub = load_skills_from_dir_internal(&entry.path, source, false, Some(ignore), root);
            result.skills.extend(sub.skills);
            result.diagnostics.extend(sub.diagnostics);
            continue;
        }
        if !entry.is_file || !include_root_files || !entry.name.ends_with(".md") {
            continue;
        }
        let loaded = load_skill_from_file(&entry.path, source);
        result.skills.extend(loaded.0);
        result.diagnostics.extend(loaded.1);
    }
    result
}

fn load_skill_from_file(
    file_path: &Path,
    source: &str,
) -> (Option<Skill>, Vec<ResourceDiagnostic>) {
    let mut diagnostics = Vec::new();
    let is_declared_skill = file_path.file_name().is_some_and(|name| name == "SKILL.md");
    let raw = match fs::read(file_path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            diagnostics.push(ResourceDiagnostic::warning(error.to_string(), file_path));
            return (None, diagnostics);
        }
    };
    let frontmatter = match parse_frontmatter(&raw) {
        Ok(frontmatter) => frontmatter,
        Err(message) => {
            if is_declared_skill {
                diagnostics.push(ResourceDiagnostic::warning(message.to_string(), file_path));
            }
            return (None, diagnostics);
        }
    };
    let description = frontmatter_string(&frontmatter.frontmatter, "description");
    let has_description = description.is_some_and(|text| !is_js_blank(text));
    if !is_declared_skill && !has_description {
        return (None, diagnostics);
    }
    let skill_dir = file_path.parent().map(Path::to_owned).unwrap_or_default();
    let parent_name = skill_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for message in validate_description(description) {
        diagnostics.push(ResourceDiagnostic::warning(message, file_path));
    }
    let name = frontmatter_string(&frontmatter.frontmatter, "name")
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or(parent_name);
    for message in validate_name(&name) {
        diagnostics.push(ResourceDiagnostic::warning(message, file_path));
    }
    let Some(description) = description.filter(|_| has_description) else {
        return (None, diagnostics);
    };
    let skill = Skill {
        name,
        description: description.to_owned(),
        file_path: file_path.to_owned(),
        base_dir: skill_dir.clone(),
        source_info: create_skill_source_info(file_path, &skill_dir, source),
        disable_model_invocation: frontmatter
            .frontmatter
            .get("disable-model-invocation")
            .and_then(serde_json::Value::as_bool)
            == Some(true),
    };
    (Some(skill), diagnostics)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileReadTool<'a> {
    Read,
    PosixShell(&'a str),
    Indirect,
}

pub fn format_skills_for_prompt(skills: &[Skill], file_read_tool: FileReadTool<'_>) -> String {
    let visible: Vec<_> = skills
        .iter()
        .filter(|skill| !skill.disable_model_invocation)
        .collect();
    if visible.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "\n\nThe following skills provide specialized instructions for specific tasks.".to_owned(),
        match file_read_tool {
            FileReadTool::Read => {
                "Use the read tool to load a skill's file when the task matches its description.".to_owned()
            }
            FileReadTool::PosixShell(name) => {
                format!("Use {name} to load a skill's file when the task matches its description.")
            }
            FileReadTool::Indirect => {
                "Load a skill's file when the task matches its description.".to_owned()
            }
        },
        "Resolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool calls.".to_owned(),
        String::new(),
        "<available_skills>".to_owned(),
    ];
    for skill in visible {
        lines.push("  <skill>".to_owned());
        lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
        lines.push(format!(
            "    <description>{}</description>",
            escape_xml(&skill.description)
        ));
        lines.push(format!(
            "    <location>{}</location>",
            escape_xml(&skill.file_path.to_string_lossy())
        ));
        lines.push("  </skill>".to_owned());
    }
    lines.push("</available_skills>".to_owned());
    lines.join("\n")
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[derive(Clone, Debug)]
pub struct LoadSkillsOptions {
    pub cwd: PathBuf,
    pub agent_dir: PathBuf,
    pub skill_paths: Vec<String>,
    pub include_defaults: bool,
}

pub fn load_skills(
    environment: &SessionEnvironment,
    options: &LoadSkillsOptions,
) -> LoadSkillsResult {
    let resolved_cwd = resolve_path(
        environment,
        &options.cwd.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let resolved_agent_dir = resolve_path(
        environment,
        &options.agent_dir.to_string_lossy(),
        None,
        &PathInputOptions::default(),
    );
    let config_dir = environment.app_config().config_dir_name().to_owned();

    let mut collector = SkillCollector::default();
    let user_skills_dir = resolved_agent_dir.join("skills");
    let project_skills_dir = resolved_cwd.join(&config_dir).join("skills");

    if options.include_defaults {
        collector.add(load_skills_from_dir_internal(
            &user_skills_dir,
            "user",
            true,
            None,
            &user_skills_dir,
        ));
        collector.add(load_skills_from_dir_internal(
            &project_skills_dir,
            "project",
            true,
            None,
            &project_skills_dir,
        ));
    }

    let within = |parent: &Path, child: &Path| {
        is_path_within(
            HostPlatform::current(),
            &parent.to_string_lossy(),
            &child.to_string_lossy(),
            &resolved_cwd.to_string_lossy(),
        )
    };
    let source_of = |resolved: &Path| -> &'static str {
        if !options.include_defaults {
            if within(&user_skills_dir, resolved) {
                return "user";
            }
            if within(&project_skills_dir, resolved) {
                return "project";
            }
        }
        "path"
    };

    for raw in &options.skill_paths {
        let resolved = resolve_path(
            environment,
            raw,
            Some(&resolved_cwd),
            &PathInputOptions {
                trim: true,
                ..Default::default()
            },
        );
        if !resolved.exists() {
            collector.diagnostics.push(ResourceDiagnostic::warning(
                "skill path does not exist",
                resolved,
            ));
            continue;
        }
        let source = source_of(&resolved);
        match fs::metadata(&resolved) {
            Ok(metadata) if metadata.is_dir() => {
                collector.add(load_skills_from_dir_internal(
                    &resolved, source, true, None, &resolved,
                ));
            }
            Ok(metadata) if metadata.is_file() && resolved.to_string_lossy().ends_with(".md") => {
                let (skill, found) = load_skill_from_file(&resolved, source);
                match skill {
                    Some(skill) => collector.add(LoadSkillsResult {
                        skills: vec![skill],
                        diagnostics: found,
                    }),
                    None => collector.diagnostics.extend(found),
                }
            }
            Ok(_) => collector.diagnostics.push(ResourceDiagnostic::warning(
                "skill path is not a markdown file",
                resolved,
            )),
            Err(error) => collector
                .diagnostics
                .push(ResourceDiagnostic::warning(error.to_string(), resolved)),
        }
    }

    LoadSkillsResult {
        skills: collector.skills.into_values().collect(),
        diagnostics: collector
            .diagnostics
            .into_iter()
            .chain(collector.collisions)
            .collect(),
    }
}

#[derive(Default)]
struct SkillCollector {
    skills: IndexMap<String, Skill>,
    real_paths: HashSet<String>,
    diagnostics: Vec<ResourceDiagnostic>,
    collisions: Vec<ResourceDiagnostic>,
}

impl SkillCollector {
    fn add(&mut self, result: LoadSkillsResult) {
        self.diagnostics.extend(result.diagnostics);
        for skill in result.skills {
            let real = get_resource_path_key(&skill.file_path);
            if self.real_paths.contains(&real) {
                continue;
            }
            if let Some(existing) = self.skills.get(&skill.name) {
                self.collisions.push(ResourceDiagnostic::collision(
                    format!("name \"{}\" collision", skill.name),
                    skill.file_path.clone(),
                    ResourceCollision {
                        resource_type: CollisionResourceType::Skill,
                        name: skill.name.clone(),
                        winner_path: existing.file_path.clone(),
                        loser_path: skill.file_path.clone(),
                        winner_source: None,
                        loser_source: None,
                    },
                ));
            } else {
                self.real_paths.insert(real);
                self.skills.insert(skill.name.clone(), skill);
            }
        }
    }
}
