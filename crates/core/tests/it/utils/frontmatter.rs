use pixy_core::utils::{
    frontmatter::{parse_frontmatter, strip_frontmatter},
    text::split_bom,
};
use pixy_core::{
    config::{AppConfig, CONFIG_DIR_NAME},
    core::{
        session_environment::SessionEnvironment,
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    },
};
use serde_json::{Value, json};

#[test]
fn parses_keys_strips_quotes_and_returns_body() {
    let input =
        "---\nname: \"skill-name\"\ndescription: 'A desc'\nfoo-bar: value\n---\n\nBody text";
    let parsed = parse_frontmatter(input).unwrap();
    assert_eq!(parsed.frontmatter["name"], "skill-name");
    assert_eq!(parsed.frontmatter["description"], "A desc");
    assert_eq!(parsed.frontmatter["foo-bar"], "value");
    assert_eq!(parsed.body, "Body text");
}

#[test]
fn normalizes_newlines_and_handles_crlf() {
    let parsed = parse_frontmatter("---\r\nname: test\r\n---\r\nLine one\r\nLine two").unwrap();
    assert_eq!(parsed.body, "Line one\nLine two");
}

#[test]
fn throws_on_invalid_yaml_frontmatter() {
    let error = parse_frontmatter("---\nfoo: [bar\n---\nBody").unwrap_err();
    assert!(
        error.to_string().contains("at line 1, column 10"),
        "{error}"
    );
}

#[test]
fn parses_multiline_yaml_syntax() {
    let parsed =
        parse_frontmatter("---\ndescription: |\n  Line one\n  Line two\n---\n\nBody").unwrap();
    assert_eq!(parsed.frontmatter["description"], "Line one\nLine two\n");
    assert_eq!(parsed.body, "Body");
}

#[test]
fn returns_original_content_when_frontmatter_is_missing_or_unterminated() {
    let none = parse_frontmatter("Just text\nsecond line").unwrap();
    let unterminated = parse_frontmatter("---\nname: test\nBody without terminator").unwrap();
    assert_eq!(none.body, "Just text\nsecond line");
    assert_eq!(
        unterminated.body,
        "---\nname: test\nBody without terminator"
    );
}

#[test]
fn returns_empty_object_for_empty_or_comment_only_frontmatter() {
    let parsed = parse_frontmatter("---\n# just a comment\n---\nBody").unwrap();
    assert_eq!(parsed.frontmatter, json!({}));
}

#[test]
fn removes_frontmatter_and_trims_body() {
    assert_eq!(
        strip_frontmatter("---\nkey: value\n---\n\nBody\n").unwrap(),
        "Body"
    );
}

#[test]
fn returns_body_when_no_frontmatter_present() {
    assert_eq!(
        strip_frontmatter("\n  No frontmatter body  \n").unwrap(),
        "\n  No frontmatter body  \n"
    );
}

#[test]
fn loads_frontmatter_with_a_leading_bom() {
    assert_eq!(split_bom("\u{feff}content"), ("\u{feff}", "content"));
    let document = "---\nname: demo\ndescription: Test\n---\nBody";
    let parsed = parse_frontmatter(&format!("\u{feff}{document}")).unwrap();
    assert_eq!(
        parsed.frontmatter,
        json!({ "name": "demo", "description": "Test" })
    );
    assert_eq!(parsed.body, "Body");
    assert!(matches!(parsed.frontmatter, Value::Object(_)));
}

#[test]
fn loads_settings_with_a_leading_bom() {
    let dir = tempfile::TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(CONFIG_DIR_NAME)).unwrap();
    std::fs::create_dir_all(&agent).unwrap();
    let global_path = agent.join("settings.json");
    std::fs::write(
        &global_path,
        "\u{feff}".to_owned() + &json!({ "defaultModel": "global-model" }).to_string(),
    )
    .unwrap();
    std::fs::write(
        project.join(CONFIG_DIR_NAME).join("settings.json"),
        "\u{feff}".to_owned() + &json!({ "defaultProvider": "project-provider" }).to_string(),
    )
    .unwrap();
    let environment = SessionEnvironment::new(&project, dir.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());
    let mut settings = SettingsManager::create(
        &environment,
        Some(&agent),
        SettingsManagerCreateOptions {
            project_trusted: true,
        },
    )
    .unwrap();
    assert_eq!(settings.get_default_model(), Some("global-model"));
    assert_eq!(settings.get_default_provider(), Some("project-provider"));
    settings.set_theme("dark");
    assert!(
        !std::fs::read(&global_path)
            .unwrap()
            .starts_with(&[0xef, 0xbb, 0xbf])
    );
}
