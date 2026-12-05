use std::{fs, path::PathBuf, sync::Arc};

use parking_lot::Mutex;
use pixy_ai::types::{Model, Tool};
use pixy_core::{
    config::AppConfig,
    core::{
        agent_session::{AgentSession, ExtensionBindings},
        agent_session_services::{
            CreateAgentSessionServicesOptions, create_agent_session_services,
        },
        extensions::{SessionStartEvent, ToolDefinition},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        resource_loader::{
            DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
            ResourceLoaderReloadOptions,
        },
        sdk::{CreateAgentSessionOptions, NoTools, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, SharedSession, share_session},
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
    },
};
use serde_json::json;
use tempfile::TempDir;

use crate::session_support::{factory, text_result};

struct Dirs {
    _temp: TempDir,
    root: PathBuf,
    agent: PathBuf,
}

fn dirs() -> Dirs {
    let temp = TempDir::new().unwrap();
    let root = pixy_core::utils::paths::canonicalize_path(temp.path());
    let agent = root.join("agent");
    fs::create_dir_all(&agent).unwrap();
    Dirs {
        _temp: temp,
        root,
        agent,
    }
}

fn environment(dirs: &Dirs) -> SessionEnvironment {
    crate::host_support::host_session_environment(&dirs.root, &dirs.root)
        .with_app_config(AppConfig::from_package_json("{}").unwrap())
}

async fn catalog_model(env: &SessionEnvironment) -> Arc<Model> {
    let runtime = ModelRuntime::create(
        env,
        CreateModelRuntimeOptions {
            credentials: Some(crate::support::storage([])),
            models_path: ModelsPath::Disabled,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runtime
        .get_model("anthropic", "claude-sonnet-4-6")
        .unwrap()
        .model
        .clone()
}

fn dynamic_tool() -> ToolDefinition {
    let mut tool = ToolDefinition::new(
        Tool {
            name: "dynamic_tool".to_owned(),
            description: "Tool registered from session_start".to_owned(),
            parameters: json!({ "type": "object", "properties": {} }),
            constrained_sampling: None,
        },
        "Dynamic Tool",
        Arc::new(|_| Box::pin(async { Ok(text_result("ok")) })),
    );
    tool.options.prompt_snippet = Some("Run dynamic test behavior".to_owned());
    tool
}

fn settings(env: &SessionEnvironment, dirs: &Dirs) -> Arc<Mutex<SettingsManager>> {
    Arc::new(Mutex::new(
        SettingsManager::create(
            env,
            Some(&dirs.agent),
            SettingsManagerCreateOptions::default(),
        )
        .unwrap(),
    ))
}

async fn loader(
    env: &SessionEnvironment,
    dirs: &Dirs,
    settings: Arc<Mutex<SettingsManager>>,
) -> DefaultResourceLoader {
    let mut loader = DefaultResourceLoader::new(
        env,
        &dirs.root,
        &dirs.agent,
        settings,
        DefaultResourceLoaderOptions {
            extension_factories: vec![InlineExtension::anonymous(factory(|api| {
                let handle = api.clone();
                api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
                    handle.register_tool(dynamic_tool())?;
                    Ok(None)
                })?;
                Ok(())
            }))],
            no_skills: true,
            no_prompt_templates: true,
            no_themes: true,
            no_context_files: true,
            ..Default::default()
        },
    );
    loader
        .reload(ResourceLoaderReloadOptions::default())
        .await
        .unwrap();
    loader
}

fn manager(env: &SessionEnvironment) -> SharedSession {
    share_session(SessionManager::in_memory(env, NewSessionOptions::default(), Vec::new()).unwrap())
}

async fn create_session(
    tools: Option<Vec<String>>,
    no_tools: Option<NoTools>,
) -> (Dirs, AgentSession) {
    let dirs = dirs();
    let env = environment(&dirs);
    let model = catalog_model(&env).await;
    let settings = settings(&env, &dirs);
    let loader = loader(&env, &dirs, settings.clone()).await;
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            session_manager: Some(manager(&env)),
            tools,
            no_tools,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    created
        .session
        .bind_extensions(ExtensionBindings::default())
        .await;
    (dirs, created.session)
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

fn all_names(session: &AgentSession) -> Vec<String> {
    session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn allows_only_explicitly_listed_built_in_and_extension_tools() {
    let (_dirs, session) = create_session(Some(strings(&["read", "dynamic_tool"])), None).await;
    assert_eq!(sorted(all_names(&session)), ["dynamic_tool", "read"]);
    assert_eq!(
        sorted(session.get_active_tool_names()),
        ["dynamic_tool", "read"]
    );
    let prompt = session.system_prompt();
    assert!(prompt.contains("- read: Read file contents"));
    assert!(prompt.contains("- dynamic_tool: Run dynamic test behavior"));
    assert!(!prompt.contains("- bash:"));
    assert!(!prompt.contains("- edit:"));
    session.dispose();
}

#[tokio::test]
async fn disables_all_tools_when_the_allowlist_is_empty() {
    let (_dirs, session) = create_session(Some(Vec::new()), None).await;
    assert!(all_names(&session).is_empty());
    assert!(session.get_active_tool_names().is_empty());
    let prompt = session.system_prompt();
    assert!(prompt.contains("<tools>\n(none)\n"));
    assert!(!prompt.contains("dynamic_tool"));
    session.dispose();
}

#[tokio::test]
async fn keeps_extension_tools_active_when_built_in_defaults_are_disabled() {
    let (_dirs, session) = create_session(None, Some(NoTools::Builtin)).await;
    assert_eq!(
        sorted(all_names(&session)),
        [
            "bash",
            "dynamic_tool",
            "edit",
            "find",
            "grep",
            "ls",
            "powershell",
            "read",
            "webfetch",
            "write"
        ]
    );
    assert_eq!(session.get_active_tool_names(), ["dynamic_tool"]);
    let prompt = session.system_prompt();
    assert!(prompt.contains("- dynamic_tool: Run dynamic test behavior"));
    assert!(!prompt.contains("- read:"));
    assert!(!prompt.contains("- bash:"));
    session.dispose();
}

#[tokio::test]
async fn still_disables_all_tools_when_no_tools_is_all() {
    let (_dirs, session) = create_session(None, Some(NoTools::All)).await;
    assert!(all_names(&session).is_empty());
    assert!(session.get_active_tool_names().is_empty());
    assert!(session.system_prompt().contains("<tools>\n(none)\n"));
    session.dispose();
}

#[tokio::test]
async fn propagates_no_tools_through_service_based_session_creation() {
    let dirs = dirs();
    let env = environment(&dirs);
    let model = catalog_model(&env).await;
    let services = create_agent_session_services(
        &env,
        CreateAgentSessionServicesOptions {
            cwd: dirs.root.clone(),
            agent_dir: Some(dirs.agent.clone()),
            settings_manager: Some(settings(&env, &dirs)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(services.cwd.clone()),
            agent_dir: Some(services.agent_dir.clone()),
            model_runtime: Some(services.model_runtime),
            model: Some(model),
            settings_manager: Some(services.settings_manager),
            resource_loader: Some(Box::new(services.resource_loader)),
            session_manager: Some(manager(&env)),
            no_tools: Some(NoTools::Builtin),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = created.session;
    assert!(session.get_active_tool_names().is_empty());
    let prompt = session.system_prompt();
    assert!(prompt.contains("<tools>\n(none)\n"));
    assert!(!prompt.contains("- read:"));
    session.dispose();
}
