use std::path::{Path, PathBuf};

use pixy_core::{
    config::AppConfig,
    core::{
        diagnostics::ResourceDiagnostic,
        session_environment::SessionEnvironment,
        skills::{
            FileReadTool, LoadSkillsOptions, Skill, format_skills_for_prompt, load_skills,
            load_skills_from_dir,
        },
        source_info::{SyntheticSourceOptions, create_synthetic_source_info},
    },
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/test/fixtures")
}

fn fixture(name: &str) -> PathBuf {
    fixtures().join("skills").join(name)
}

fn environment() -> SessionEnvironment {
    SessionEnvironment::new(fixtures(), fixtures(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

fn has_message(diagnostics: &[ResourceDiagnostic], needle: &str) -> bool {
    diagnostics.iter().any(|d| d.message.contains(needle))
}

fn test_skill(
    name: &str,
    description: &str,
    file_path: &str,
    base_dir: &str,
    disable: bool,
) -> Skill {
    Skill {
        name: name.to_owned(),
        description: description.to_owned(),
        file_path: file_path.into(),
        base_dir: base_dir.into(),
        source_info: create_synthetic_source_info(
            Path::new(file_path),
            SyntheticSourceOptions {
                source: "test".to_owned(),
                ..Default::default()
            },
        ),
        disable_model_invocation: disable,
    }
}

#[test]
fn should_load_a_valid_skill() {
    let result = load_skills_from_dir(&fixture("valid-skill"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "valid-skill");
    assert_eq!(
        result.skills[0].description,
        "A valid skill for testing purposes."
    );
    assert_eq!(result.skills[0].source_info.source, "test");
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_allow_names_that_dont_match_parent_directory() {
    let result = load_skills_from_dir(&fixture("name-mismatch"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "different-name");
    assert!(!has_message(
        &result.diagnostics,
        "does not match parent directory"
    ));
}

#[test]
fn should_warn_when_name_contains_invalid_characters() {
    let result = load_skills_from_dir(&fixture("invalid-name-chars"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(has_message(&result.diagnostics, "invalid characters"));
}

#[test]
fn should_warn_when_name_exceeds_64_characters() {
    let result = load_skills_from_dir(&fixture("long-name"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(has_message(&result.diagnostics, "exceeds 64 characters"));
}

#[test]
fn should_warn_and_skip_skill_when_description_is_missing() {
    let result = load_skills_from_dir(&fixture("missing-description"), "test");
    assert_eq!(result.skills.len(), 0);
    assert!(has_message(&result.diagnostics, "description is required"));
}

#[test]
fn should_ignore_unknown_frontmatter_fields() {
    let result = load_skills_from_dir(&fixture("unknown-field"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_load_nested_skills_recursively() {
    let result = load_skills_from_dir(&fixture("nested"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "child-skill");
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_prefer_a_directorys_root_skill_md_over_nested_skill_md_files() {
    let result = load_skills_from_dir(&fixture("root-skill-preferred"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "root-skill-preferred");
    assert_eq!(result.skills[0].description, "Root skill should win.");
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_skip_files_without_frontmatter() {
    let result = load_skills_from_dir(&fixture("no-frontmatter"), "test");
    assert_eq!(result.skills.len(), 0);
    assert!(has_message(&result.diagnostics, "description is required"));
}

#[test]
fn should_warn_and_skip_skill_when_yaml_frontmatter_is_invalid() {
    let result = load_skills_from_dir(&fixture("invalid-yaml"), "test");
    assert_eq!(result.skills.len(), 0);
    assert!(has_message(&result.diagnostics, "at line"));
}

#[test]
fn should_preserve_multiline_descriptions_from_yaml() {
    let result = load_skills_from_dir(&fixture("multiline-description"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(result.skills[0].description.contains('\n'));
    assert!(
        result.skills[0]
            .description
            .contains("This is a multiline description.")
    );
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_warn_when_name_contains_consecutive_hyphens() {
    let result = load_skills_from_dir(&fixture("consecutive-hyphens"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(has_message(&result.diagnostics, "consecutive hyphens"));
}

#[test]
fn should_load_all_skills_from_fixture_directory() {
    let result = load_skills_from_dir(&fixtures().join("skills"), "test");
    assert!(result.skills.len() >= 6);
}

#[test]
fn should_return_empty_for_non_existent_directory() {
    let result = load_skills_from_dir(Path::new("/non/existent/path"), "test");
    assert!(result.skills.is_empty());
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_use_parent_directory_name_when_name_not_in_frontmatter() {
    let result = load_skills_from_dir(&fixture("valid-skill"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "valid-skill");
}

#[test]
fn should_parse_disable_model_invocation_frontmatter_field() {
    let result = load_skills_from_dir(&fixture("disable-model-invocation"), "test");
    assert_eq!(result.skills.len(), 1);
    assert_eq!(result.skills[0].name, "disable-model-invocation");
    assert!(result.skills[0].disable_model_invocation);
    assert!(!has_message(
        &result.diagnostics,
        "unknown frontmatter field"
    ));
}

#[test]
fn should_default_disable_model_invocation_to_false_when_not_specified() {
    let result = load_skills_from_dir(&fixture("valid-skill"), "test");
    assert_eq!(result.skills.len(), 1);
    assert!(!result.skills[0].disable_model_invocation);
}

#[test]
fn should_return_empty_string_for_no_skills() {
    assert_eq!(format_skills_for_prompt(&[], FileReadTool::Read), "");
}

fn one_skill(description: &str) -> Vec<Skill> {
    vec![test_skill(
        "test-skill",
        description,
        "/path/to/skill/SKILL.md",
        "/path/to/skill",
        false,
    )]
}

#[test]
fn should_format_skills_as_xml() {
    let result = format_skills_for_prompt(&one_skill("A test skill."), FileReadTool::Read);
    assert!(result.contains("<available_skills>"));
    assert!(result.contains("</available_skills>"));
    assert!(result.contains("<skill>"));
    assert!(result.contains("<name>test-skill</name>"));
    assert!(result.contains("<description>A test skill.</description>"));
    assert!(result.contains("<location>/path/to/skill/SKILL.md</location>"));
}

#[test]
fn should_include_intro_text_before_xml() {
    let result = format_skills_for_prompt(&one_skill("A test skill."), FileReadTool::Read);
    let xml_start = result.find("<available_skills>").unwrap();
    let intro = &result[..xml_start];
    assert!(intro.contains("The following skills provide specialized instructions"));
    assert!(intro.contains("Use the read tool to load a skill's file"));
}

#[test]
fn should_escape_xml_special_characters() {
    let result = format_skills_for_prompt(
        &one_skill("A skill with <special> & \"characters\"."),
        FileReadTool::Read,
    );
    assert!(result.contains("&lt;special&gt;"));
    assert!(result.contains("&amp;"));
    assert!(result.contains("&quot;characters&quot;"));
}

#[test]
fn should_format_multiple_skills() {
    let skills = vec![
        test_skill(
            "skill-one",
            "First skill.",
            "/path/one/SKILL.md",
            "/path/one",
            false,
        ),
        test_skill(
            "skill-two",
            "Second skill.",
            "/path/two/SKILL.md",
            "/path/two",
            false,
        ),
    ];
    let result = format_skills_for_prompt(&skills, FileReadTool::Read);
    assert!(result.contains("<name>skill-one</name>"));
    assert!(result.contains("<name>skill-two</name>"));
    assert_eq!(result.matches("<skill>").count(), 2);
}

#[test]
fn should_exclude_skills_with_disable_model_invocation_from_prompt() {
    let skills = vec![
        test_skill(
            "visible-skill",
            "A visible skill.",
            "/path/visible/SKILL.md",
            "/path/visible",
            false,
        ),
        test_skill(
            "hidden-skill",
            "A hidden skill.",
            "/path/hidden/SKILL.md",
            "/path/hidden",
            true,
        ),
    ];
    let result = format_skills_for_prompt(&skills, FileReadTool::Read);
    assert!(result.contains("<name>visible-skill</name>"));
    assert!(!result.contains("<name>hidden-skill</name>"));
    assert_eq!(result.matches("<skill>").count(), 1);
}

#[test]
fn should_return_empty_string_when_all_skills_have_disable_model_invocation() {
    let skills = vec![test_skill(
        "hidden-skill",
        "A hidden skill.",
        "/path/hidden/SKILL.md",
        "/path/hidden",
        true,
    )];
    assert_eq!(format_skills_for_prompt(&skills, FileReadTool::Read), "");
}

fn explicit(skill_paths: Vec<String>) -> pixy_core::core::skills::LoadSkillsResult {
    load_skills(
        &environment(),
        &LoadSkillsOptions {
            cwd: fixtures().join("empty-cwd"),
            agent_dir: fixtures().join("empty-agent"),
            skill_paths,
            include_defaults: true,
        },
    )
}

#[test]
fn should_load_from_explicit_skill_paths() {
    let result = explicit(vec![fixture("valid-skill").to_string_lossy().into_owned()]);
    assert_eq!(result.skills.len(), 1);
    assert_eq!(
        result.skills[0].source_info.scope,
        pixy_core::core::source_info::SourceScope::Temporary
    );
    assert!(result.diagnostics.is_empty());
}

#[test]
fn should_warn_when_skill_path_does_not_exist() {
    let result = explicit(vec!["/non/existent/path".to_owned()]);
    assert!(result.skills.is_empty());
    assert!(has_message(&result.diagnostics, "does not exist"));
}

#[test]
fn should_expand_tilde_in_skill_paths() {
    let home = tempfile::TempDir::new().unwrap();
    let skills_dir = home.path().join(".pi/agent/skills/home-skill");
    std::fs::create_dir_all(&skills_dir).unwrap();
    std::fs::write(
        skills_dir.join("SKILL.md"),
        "---\nname: home-skill\ndescription: Home skill\n---\nBody",
    )
    .unwrap();
    let environment = SessionEnvironment::new(fixtures(), home.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    let load = |path: String| {
        load_skills(
            &environment,
            &LoadSkillsOptions {
                cwd: fixtures().join("empty-cwd"),
                agent_dir: fixtures().join("empty-agent"),
                skill_paths: vec![path],
                include_defaults: true,
            },
        )
    };
    let with_tilde = load("~/.pi/agent/skills".to_owned());
    let without_tilde = load(
        home.path()
            .join(".pi/agent/skills")
            .to_string_lossy()
            .into_owned(),
    );
    assert_eq!(with_tilde.skills.len(), 1);
    assert_eq!(with_tilde.skills.len(), without_tilde.skills.len());
}

#[test]
fn should_detect_name_collisions_and_keep_first_skill() {
    let collisions = fixtures().join("skills-collision");
    let first = load_skills_from_dir(&collisions.join("first"), "first");
    let second = load_skills_from_dir(&collisions.join("second"), "second");
    let mut map: std::collections::HashMap<String, Skill> = std::collections::HashMap::new();
    for skill in first.skills {
        map.insert(skill.name.clone(), skill);
    }
    let mut warnings = Vec::new();
    for skill in second.skills {
        if let Some(existing) = map.get(&skill.name) {
            warnings.push(format!(
                "name collision: \"{}\" already loaded from {}",
                skill.name,
                existing.file_path.display()
            ));
        } else {
            map.insert(skill.name.clone(), skill);
        }
    }
    assert_eq!(map.len(), 1);
    assert_eq!(map["calendar"].source_info.source, "first");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("name collision"));
}
