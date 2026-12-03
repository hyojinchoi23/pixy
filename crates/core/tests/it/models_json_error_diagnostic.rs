use std::fs;

use pixy_core::{
    config::AppConfig,
    core::{
        agent_session_services::{
            CreateAgentSessionServicesOptions, RuntimeDiagnosticKind, create_agent_session_services,
        },
        resource_loader::DefaultResourceLoaderOptions,
        session_environment::SessionEnvironment,
    },
};
use serde_json::json;
use tempfile::TempDir;

#[tokio::test]
async fn is_a_warning_in_the_services_diagnostics_so_sdk_runtimes_report_it_too() {
    let temp = TempDir::new().unwrap();
    let agent_dir = temp.path().join("agent");
    let project_dir = temp.path().join("project");
    fs::create_dir_all(&agent_dir).unwrap();
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(
        agent_dir.join("models.json"),
        json!({"providers": {"local": {
            "baseUrl": "http://127.0.0.1:9/v1", "api": "openai-completions", "apiKey": "test",
            "models": [{"id": "local-model", "contextWindow": "32000"}],
        }}})
        .to_string(),
    )
    .unwrap();
    let environment = SessionEnvironment::new(&project_dir, temp.path(), |_| None)
        .with_app_config(AppConfig::from_package_json("{}").unwrap());

    let services = create_agent_session_services(
        &environment,
        CreateAgentSessionServicesOptions {
            cwd: project_dir,
            agent_dir: Some(agent_dir),
            resource_loader_options: DefaultResourceLoaderOptions {
                no_extensions: true,
                no_skills: true,
                no_prompt_templates: true,
                no_themes: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let models_json: Vec<_> = services
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.starts_with("models.json error:"))
        .collect();
    assert_eq!(models_json.len(), 1);
    assert_eq!(models_json[0].kind, RuntimeDiagnosticKind::Warning);
    assert!(
        models_json[0]
            .message
            .contains("providers.local.models.0.contextWindow"),
        "{}",
        models_json[0].message
    );
}
