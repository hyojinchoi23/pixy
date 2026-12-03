use std::fs;

use indexmap::IndexMap;
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session_services::{
            CreateAgentSessionServicesOptions, RuntimeDiagnosticKind, create_agent_session_services,
        },
        extensions::FlagValue,
        resource_loader::ResourceLoader,
        session_environment::SessionEnvironment,
    },
};
use tempfile::TempDir;

fn environment(dir: &TempDir) -> SessionEnvironment {
    SessionEnvironment::new(dir.path().join("project"), dir.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

#[tokio::test]
async fn creates_services_bound_to_one_cwd_and_reports_unknown_flags() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    let project = dir.path().join("project");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(agent.join("skills/svc")).unwrap();
    fs::write(
        agent.join("skills/svc/SKILL.md"),
        "---\nname: svc\ndescription: Service skill\n---\nBody",
    )
    .unwrap();
    let mut flags = IndexMap::new();
    flags.insert("nope".to_owned(), FlagValue::Boolean(true));
    let services = create_agent_session_services(
        &environment(&dir),
        CreateAgentSessionServicesOptions {
            cwd: project.clone(),
            agent_dir: Some(agent.clone()),
            extension_flag_values: flags,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(services.cwd, project);
    assert_eq!(services.agent_dir, agent);
    assert!(
        services
            .resource_loader
            .get_skills()
            .skills
            .iter()
            .any(|skill| skill.name == "svc")
    );
    assert_eq!(services.diagnostics.len(), 1);
    assert_eq!(services.diagnostics[0].kind, RuntimeDiagnosticKind::Error);
    assert_eq!(services.diagnostics[0].message, "Unknown option: --nope");
}

#[tokio::test]
async fn warns_with_models_json_error_without_failing() {
    let dir = TempDir::new().unwrap();
    let agent = dir.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(dir.path().join("project")).unwrap();
    fs::write(agent.join("models.json"), "{ not json").unwrap();
    let services = create_agent_session_services(
        &environment(&dir),
        CreateAgentSessionServicesOptions {
            cwd: dir.path().join("project"),
            agent_dir: Some(agent),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(services.diagnostics.len(), 1);
    assert_eq!(services.diagnostics[0].kind, RuntimeDiagnosticKind::Warning);
    assert!(
        services.diagnostics[0]
            .message
            .starts_with("models.json error: ")
    );
}

#[tokio::test]
async fn two_services_in_one_process_keep_their_resources_apart() {
    let first_dir = TempDir::new().unwrap();
    let second_dir = TempDir::new().unwrap();
    for dir in [&first_dir, &second_dir] {
        fs::create_dir_all(dir.path().join("agent")).unwrap();
        fs::create_dir_all(dir.path().join("project")).unwrap();
    }
    fs::write(first_dir.path().join("agent/SYSTEM.md"), "first system").unwrap();
    let make = |dir: &TempDir| {
        let environment = environment(dir);
        let cwd = dir.path().join("project");
        let agent = dir.path().join("agent");
        async move {
            create_agent_session_services(
                &environment,
                CreateAgentSessionServicesOptions {
                    cwd,
                    agent_dir: Some(agent),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        }
    };
    let first = make(&first_dir).await;
    let second = make(&second_dir).await;
    assert_eq!(
        first.resource_loader.get_system_prompt(),
        Some("first system")
    );
    assert_eq!(second.resource_loader.get_system_prompt(), None);
}
