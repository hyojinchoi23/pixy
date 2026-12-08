use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_agent::types::{AgentTool, ToolExecution};
use pixy_ai::types::{InputContent, Model, Tool};
use pixy_core::{
    cli::setup::setup_cli,
    config::AppConfig,
    core::{
        agent_session::{AgentSession, ExtensionBindings},
        extensions::{ExtensionRunner, SessionStartEvent, ToolDefinition},
        model_runtime::{CreateModelRuntimeOptions, ModelRuntime, ModelsPath},
        resource_loader::{
            ContextFile, DefaultResourceLoader, DefaultResourceLoaderOptions, InlineExtension,
            LoadExtensionsResult, PromptsResult, ResourceExtensionPaths, ResourceLoader,
            ResourceLoaderReloadOptions, SkillsResult, ThemesResult,
        },
        sdk::{CreateAgentSessionOptions, create_agent_session},
        session_environment::SessionEnvironment,
        session_manager::{NewSessionOptions, SessionManager, SharedSession, share_session},
        settings_manager::{SettingsManager, SettingsManagerCreateOptions},
        skills::Skill,
        source_info::{
            SourceOrigin, SourceScope, SyntheticSourceOptions, create_synthetic_source_info,
        },
        tools::{BashToolOptions, create_bash_tool_definition, create_power_shell_tool_definition},
    },
    utils::paths::{canonicalize_path, normalize_windows_shell_path_text},
};
use pixy_identity::{
    CLI_AI_AGENT_VALUE, CLI_CODING_AGENT_VALUE, ENV_AI_AGENT, ENV_CODING_AGENT, ENV_MODEL,
    ENV_PROVIDER, ENV_REASONING_LEVEL, ENV_SESSION_FILE, ENV_SESSION_ID,
    PROMPT_SESSION_ENVIRONMENT,
};
use serde_json::json;
use tempfile::TempDir;

use crate::session_support::{factory, text_result};

type Captured = Arc<Mutex<Option<indexmap::IndexMap<String, Option<String>>>>>;

fn environment(temp: &Path, cwd: &Path) -> SessionEnvironment {
    crate::host_support::host_session_environment(cwd, temp)
        .with_executable_path(std::env::current_exe())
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

fn find_tool(session: &AgentSession, name: &str) -> Arc<AgentTool> {
    session
        .state()
        .tools
        .iter()
        .find(|tool| tool.declaration().name == name)
        .cloned()
        .unwrap()
}

async fn run(tool: &AgentTool, args: serde_json::Value) -> String {
    let result = (tool.execute)(ToolExecution {
        tool_call_id: "sdk-test".into(),
        args,
        signal: None,
        on_update: Arc::new(|_| {}),
    })
    .await
    .unwrap();
    result
        .content
        .iter()
        .flatten()
        .filter_map(|block| match block {
            InputContent::Text(text) => Some(text.text.clone()),
            InputContent::Image(_) => None,
        })
        .collect()
}

struct Dirs {
    _temp: TempDir,
    root: PathBuf,
    cwd: PathBuf,
    agent: PathBuf,
}

fn dirs() -> Dirs {
    let temp = TempDir::new().unwrap();
    let root = canonicalize_path(temp.path());
    let cwd = root.join("project");
    let agent = root.join("agent");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&agent).unwrap();
    Dirs {
        _temp: temp,
        root,
        cwd,
        agent,
    }
}

fn in_memory_manager(env: &SessionEnvironment) -> SharedSession {
    share_session(SessionManager::in_memory(env, NewSessionOptions::default(), Vec::new()).unwrap())
}

#[tokio::test]
async fn sdk_default_shell_runs_without_an_injected_executable_path() {
    let dirs = dirs();
    let env = crate::host_support::host_session_environment(&dirs.cwd, &dirs.root);
    let model = catalog_model(&env).await;
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        run(
            &find_tool(&created.session, "bash"),
            json!({"command": "echo ok"})
        )
        .await
        .trim(),
        "ok"
    );
    created.session.dispose();
}

#[tokio::test]
async fn uses_agent_dir_for_the_default_persisted_session_path() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.root);
    let model = catalog_model(&env).await;

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let safe = dirs
        .cwd
        .to_string_lossy()
        .trim_start_matches('/')
        .replace(['/', '\\', ':'], "-");
    let expected = dirs.agent.join("sessions").join(format!("--{safe}--"));
    let manager = created.session.session_manager().lock();
    assert_eq!(manager.get_session_dir(), expected);
    assert!(manager.get_session_file().unwrap().starts_with(&expected));
    drop(manager);
    created.session.dispose();
}

#[tokio::test]
async fn keeps_an_explicit_session_manager_override() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let manager = in_memory_manager(&env);

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            session_manager: Some(manager.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert!(Arc::ptr_eq(created.session.session_manager(), &manager));
    assert!(!manager.lock().is_persisted());
    created.session.dispose();
}

#[tokio::test]
async fn derives_cwd_from_an_explicit_session_manager_when_cwd_is_omitted() {
    let dirs = dirs();
    let session_cwd = dirs.root.join("session-project");
    fs::create_dir_all(&session_cwd).unwrap();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let manager = in_memory_manager(&env.clone().with_cwd(&session_cwd));

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            session_manager: Some(manager),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let session = &created.session;
    assert!(session.system_prompt().contains(&format!(
        "<cwd>\n{}\n</cwd>",
        session_cwd.display().to_string().replace('\\', "/")
    )));
    let output = run(&find_tool(session, "bash"), json!({"command": "pwd"})).await;
    let printed = if cfg!(windows) {
        normalize_windows_shell_path_text(output.trim())
    } else {
        output.trim().to_owned()
    };
    assert_eq!(
        canonicalize_path(Path::new(&printed)),
        canonicalize_path(&session_cwd)
    );
    session.dispose();
}

async fn shell_metadata_session(
    dirs: &Dirs,
    custom_tools: Vec<ToolDefinition>,
) -> (AgentSession, Arc<Model>) {
    let env = setup_cli(environment(&dirs.root, &dirs.root));
    let model = catalog_model(&env).await;

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model.clone()),
            thinking_level: Some(pixy_agent::types::ThinkingLevel::High),
            custom_tools,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (created.session, model)
}

fn print_shell_metadata() -> String {
    format!(
        r#"printf '%s\n' "${ENV_SESSION_ID}" "${ENV_SESSION_FILE}" "${ENV_PROVIDER}" "${ENV_MODEL}" "${ENV_REASONING_LEVEL}" "${ENV_AI_AGENT}" "${ENV_CODING_AGENT}""#
    )
}

fn assert_shell_metadata(output: &str, session: &AgentSession, model: &Model) {
    assert_eq!(
        output.trim_end().lines().collect::<Vec<_>>(),
        [
            session.session_id().as_str(),
            session.session_file().unwrap().to_string_lossy().as_ref(),
            model.provider.as_str(),
            model.id.as_str(),
            "high",
            CLI_AI_AGENT_VALUE,
            CLI_CODING_AGENT_VALUE,
        ]
    );
}

#[tokio::test]
async fn exposes_current_session_state_to_the_built_in_bash_tool() {
    let dirs = dirs();
    let (session, model) = shell_metadata_session(&dirs, Vec::new()).await;
    assert!(session.system_prompt().contains(PROMPT_SESSION_ENVIRONMENT));
    let output = run(
        &find_tool(&session, "bash"),
        json!({"command": print_shell_metadata()}),
    )
    .await;
    assert_shell_metadata(&output, &session, &model);
    session.dispose();
}

#[tokio::test]
async fn exposes_current_session_state_to_the_powershell_child() {
    let dirs = dirs();
    #[cfg(windows)]
    let definition = create_power_shell_tool_definition(None);
    #[cfg(not(windows))]
    let definition = {
        use pixy_core::{
            core::tools::powershell::LocalPowerShellOperations, utils::shell::ShellConfig,
        };

        let operations = LocalPowerShellOperations::with_resolver(
            environment(&dirs.root, &dirs.cwd),
            Arc::new(|_| {
                Ok(ShellConfig {
                    shell: "/bin/sh".into(),
                    args: vec!["-c".into(), print_shell_metadata()],
                    command_transport: None,
                })
            }),
        );
        create_power_shell_tool_definition(Some(&BashToolOptions {
            operations: Some(Arc::new(operations)),
            ..Default::default()
        }))
    };
    let (session, model) = shell_metadata_session(&dirs, vec![definition]).await;
    let command = format!(
        "Write-Output $env:{ENV_SESSION_ID},$env:{ENV_SESSION_FILE},$env:{ENV_PROVIDER},$env:{ENV_MODEL},$env:{ENV_REASONING_LEVEL},$env:{ENV_AI_AGENT},$env:{ENV_CODING_AGENT}"
    );
    let output = run(
        &find_tool(&session, "powershell"),
        json!({"command": command}),
    )
    .await;
    assert_shell_metadata(&output, &session, &model);
    session.dispose();
}

struct StubLoader {
    extensions: LoadExtensionsResult,
    skills: Vec<Skill>,
}

impl StubLoader {
    fn new(env: &SessionEnvironment, skills: Vec<Skill>) -> Self {
        Self {
            extensions: LoadExtensionsResult {
                runner: Arc::new(ExtensionRunner::new(env.clone())),
                extensions: Vec::new(),
                errors: Vec::new(),
                warnings: Vec::new(),
            },
            skills,
        }
    }
}

impl ResourceLoader for StubLoader {
    fn get_extensions(&self) -> &LoadExtensionsResult {
        &self.extensions
    }
    fn get_skills(&self) -> SkillsResult {
        SkillsResult {
            skills: self.skills.clone(),
            diagnostics: Vec::new(),
        }
    }
    fn get_prompts(&self) -> PromptsResult {
        PromptsResult::default()
    }
    fn get_themes(&self) -> ThemesResult {
        ThemesResult::default()
    }
    fn get_agents_files(&self) -> &[ContextFile] {
        &[]
    }
    fn get_system_prompt(&self) -> Option<&str> {
        None
    }
    fn get_system_prompt_source(&self) -> Option<&Path> {
        None
    }
    fn get_append_system_prompt(&self) -> &[String] {
        &[]
    }
    fn get_append_system_prompt_sources(&self) -> &[PathBuf] {
        &[]
    }
    fn extend_resources(&mut self, _paths: ResourceExtensionPaths) {}
}

#[tokio::test]
async fn discovers_skills_by_default_and_exposes_them_on_the_resource_loader() {
    let dirs = dirs();
    let skill_dir = dirs.root.join("skills").join("test-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-skill\ndescription: A test skill for SDK tests.\n---\n\n# Test Skill\n\nThis is a test skill.\n",
    )
    .unwrap();
    let env = environment(&dirs.root, &dirs.root);

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.root.clone()),
            session_manager: Some(in_memory_manager(&env)),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let names: Vec<String> = created
        .session
        .with_resource_loader(|loader| loader.get_skills().skills)
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    assert!(names.contains(&"test-skill".to_owned()), "{names:?}");
    created.session.dispose();
}

#[tokio::test]
async fn has_empty_skills_when_the_resource_loader_returns_none() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.root);

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.root.clone()),
            session_manager: Some(in_memory_manager(&env)),
            resource_loader: Some(Box::new(StubLoader::new(&env, Vec::new()))),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let skills = created
        .session
        .with_resource_loader(|loader| loader.get_skills());
    assert!(skills.skills.is_empty());
    assert!(skills.diagnostics.is_empty());
    created.session.dispose();
}

#[tokio::test]
async fn uses_provided_skills_when_the_resource_loader_supplies_them() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.root);
    let custom = Skill {
        name: "custom-skill".into(),
        description: "A custom skill".into(),
        file_path: PathBuf::from("/fake/path/SKILL.md"),
        base_dir: PathBuf::from("/fake/path"),
        source_info: create_synthetic_source_info(
            Path::new("/fake/path/SKILL.md"),
            SyntheticSourceOptions {
                source: "sdk".into(),
                ..Default::default()
            },
        ),
        disable_model_invocation: false,
    };

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.root.clone()),
            session_manager: Some(in_memory_manager(&env)),
            resource_loader: Some(Box::new(StubLoader::new(&env, vec![custom.clone()]))),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let skills = created
        .session
        .with_resource_loader(|loader| loader.get_skills());
    assert_eq!(skills.skills.len(), 1);
    assert_eq!(skills.skills[0].name, custom.name);
    assert_eq!(skills.skills[0].file_path, custom.file_path);
    assert!(skills.diagnostics.is_empty());
    created.session.dispose();
}

fn tool_definition(name: &str, label: &str, description: &str) -> ToolDefinition {
    ToolDefinition::new(
        Tool {
            name: name.into(),
            description: description.into(),
            parameters: json!({"type": "object", "properties": {}}),
            constrained_sampling: None,
        },
        label,
        Arc::new(|_| Box::pin(async { Ok(text_result("ok")) })),
    )
}

async fn loader_with(
    env: &SessionEnvironment,
    dirs: &Dirs,
    factories: Vec<crate::session_support::Factory>,
) -> (DefaultResourceLoader, Arc<Mutex<SettingsManager>>) {
    let settings = Arc::new(Mutex::new(
        SettingsManager::create(
            env,
            Some(&dirs.agent),
            SettingsManagerCreateOptions::default(),
        )
        .unwrap(),
    ));
    let mut loader = DefaultResourceLoader::new(
        env,
        &dirs.cwd,
        &dirs.agent,
        settings.clone(),
        DefaultResourceLoaderOptions {
            extension_factories: factories
                .into_iter()
                .map(InlineExtension::anonymous)
                .collect(),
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
    (loader, settings)
}

#[tokio::test]
async fn exposes_session_state_before_custom_bash_spawn_hooks_and_supports_opting_out() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let session_env: Captured = Arc::new(Mutex::new(None));
    let opted_out_env: Captured = Arc::new(Mutex::new(None));
    let (a, b) = (session_env.clone(), opted_out_env.clone());
    let (loader, settings) = loader_with(
        &env,
        &dirs,
        vec![factory(move |api| {
            let a = a.clone();
            api.register_tool(create_bash_tool_definition(Some(&BashToolOptions {
                spawn_hook: Some(Arc::new(move |context| {
                    *a.lock() = Some(context.env.clone());
                    context
                })),
                ..BashToolOptions::default()
            })))?;
            let b = b.clone();
            let mut opted_out = create_bash_tool_definition(Some(&BashToolOptions {
                expose_session_environment: false,
                spawn_hook: Some(Arc::new(move |context| {
                    *b.lock() = Some(context.env.clone());
                    context
                })),
                ..BashToolOptions::default()
            }));
            Arc::make_mut(&mut opted_out.declaration).name = "bash_without_session_env".into();
            opted_out.label = "bash without session env".into();
            api.register_tool(opted_out)
        })],
    )
    .await;

    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            thinking_level: Some(pixy_agent::types::ThinkingLevel::High),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            session_manager: Some(in_memory_manager(&env)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = &created.session;

    assert!(session.system_prompt().contains(PROMPT_SESSION_ENVIRONMENT));
    run(&find_tool(session, "bash"), json!({"command": "printf ok"})).await;
    let keys = session_env.lock().clone().unwrap();
    for name in [ENV_SESSION_ID, ENV_PROVIDER, ENV_MODEL, ENV_REASONING_LEVEL] {
        assert!(
            matches!(keys.get(name), Some(Some(_))),
            "{name} in {keys:?}"
        );
    }

    run(
        &find_tool(session, "bash_without_session_env"),
        json!({"command": "printf ok"}),
    )
    .await;
    let keys = opted_out_env.lock().clone().unwrap();
    for name in [
        ENV_SESSION_ID,
        ENV_SESSION_FILE,
        ENV_PROVIDER,
        ENV_MODEL,
        ENV_REASONING_LEVEL,
    ] {
        assert!(
            !matches!(keys.get(name), Some(Some(_))),
            "{name} in {keys:?}"
        );
    }
    session.dispose();
}

fn dynamic_tool_extension(name: &'static str, snippet: bool) -> crate::session_support::Factory {
    factory(move |api| {
        let handle = api.clone();
        api.on_sync::<SessionStartEvent>(move |_event, _ctx| {
            let mut tool = if snippet {
                tool_definition(name, "Dynamic Tool", "Tool registered from session_start")
            } else {
                tool_definition(
                    name,
                    "Hidden Tool",
                    "Description should not appear in available tools",
                )
            };
            if snippet {
                tool.options.prompt_snippet = Some("Run dynamic test behavior".into());
                tool.options.prompt_guidelines =
                    vec!["Use dynamic_tool when the user asks for dynamic behavior tests.".into()];
            }
            handle.register_tool(tool)?;
            Ok(None)
        })?;
        Ok(())
    })
}

fn all_names(session: &AgentSession) -> Vec<String> {
    session
        .get_all_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect()
}

#[tokio::test]
async fn refreshes_the_tool_registry_when_tools_are_registered_after_initialization() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let (loader, settings) = loader_with(
        &env,
        &dirs,
        vec![dynamic_tool_extension("dynamic_tool", true)],
    )
    .await;
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            session_manager: Some(in_memory_manager(&env)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = &created.session;
    assert!(!all_names(session).contains(&"dynamic_tool".to_owned()));

    session.bind_extensions(ExtensionBindings::default()).await;

    let all = session.get_all_tools();
    let dynamic = all.iter().find(|tool| tool.name == "dynamic_tool").unwrap();
    let read = all.iter().find(|tool| tool.name == "read").unwrap();
    assert_eq!(
        dynamic.prompt_guidelines,
        Some(vec![
            "Use dynamic_tool when the user asks for dynamic behavior tests.".to_owned()
        ])
    );
    let info = dynamic.source_info.clone().unwrap();
    assert_eq!(info.source, "inline");
    assert_eq!(info.scope, SourceScope::Temporary);
    assert_eq!(info.origin, SourceOrigin::TopLevel);
    assert!(info.path.to_string_lossy().starts_with("<inline:"));
    let info = read.source_info.clone().unwrap();
    assert_eq!(info.path, PathBuf::from("builtin:read"));
    assert_eq!(info.source, "builtin");
    assert!(
        session
            .get_active_tool_names()
            .contains(&"dynamic_tool".to_owned())
    );
    let prompt = session.system_prompt();
    assert!(prompt.contains("- dynamic_tool: Run dynamic test behavior"));
    assert!(prompt.contains("- Use dynamic_tool when the user asks for dynamic behavior tests."));
    session.dispose();
}

#[tokio::test]
async fn returns_source_metadata_for_sdk_custom_tools() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let (loader, settings) = loader_with(&env, &dirs, Vec::new()).await;
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            session_manager: Some(in_memory_manager(&env)),
            custom_tools: vec![tool_definition(
                "sdk_tool",
                "SDK Tool",
                "Tool registered through createAgentSession",
            )],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = &created.session;

    let tool = session
        .get_all_tools()
        .into_iter()
        .find(|tool| tool.name == "sdk_tool")
        .unwrap();
    let info = tool.source_info.unwrap();
    assert_eq!(info.path, PathBuf::from("<sdk:sdk_tool>"));
    assert_eq!(info.source, "sdk");
    assert_eq!(info.scope, SourceScope::Temporary);
    assert_eq!(info.origin, SourceOrigin::TopLevel);
    assert!(
        session
            .get_active_tool_names()
            .contains(&"sdk_tool".to_owned())
    );
    session.dispose();
}

#[tokio::test]
async fn keeps_custom_tools_active_but_omits_them_from_the_prompt_without_a_snippet() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.cwd);
    let model = catalog_model(&env).await;
    let (loader, settings) = loader_with(
        &env,
        &dirs,
        vec![dynamic_tool_extension("hidden_tool", false)],
    )
    .await;
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.cwd.clone()),
            agent_dir: Some(dirs.agent.clone()),
            model: Some(model),
            settings_manager: Some(settings),
            resource_loader: Some(Box::new(loader)),
            session_manager: Some(in_memory_manager(&env)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = &created.session;
    session.bind_extensions(ExtensionBindings::default()).await;

    assert!(all_names(session).contains(&"hidden_tool".to_owned()));
    assert!(
        session
            .get_active_tool_names()
            .contains(&"hidden_tool".to_owned())
    );
    let prompt = session.system_prompt();
    assert!(!prompt.contains("hidden_tool"));
    assert!(!prompt.contains("Description should not appear in available tools"));
    session.dispose();
}

struct SlowReloadLoader(StubLoader, Arc<std::sync::atomic::AtomicUsize>);

impl ResourceLoader for SlowReloadLoader {
    fn get_extensions(&self) -> &LoadExtensionsResult {
        self.0.get_extensions()
    }
    fn get_skills(&self) -> SkillsResult {
        self.0.get_skills()
    }
    fn get_prompts(&self) -> PromptsResult {
        self.0.get_prompts()
    }
    fn get_themes(&self) -> ThemesResult {
        self.0.get_themes()
    }
    fn get_agents_files(&self) -> &[ContextFile] {
        self.0.get_agents_files()
    }
    fn get_system_prompt(&self) -> Option<&str> {
        None
    }
    fn get_system_prompt_source(&self) -> Option<&Path> {
        None
    }
    fn get_append_system_prompt(&self) -> &[String] {
        &[]
    }
    fn get_append_system_prompt_sources(&self) -> &[PathBuf] {
        &[]
    }
    fn extend_resources(&mut self, _paths: ResourceExtensionPaths) {}
    fn reload_all(&mut self) -> futures::future::BoxFuture<'_, Result<(), String>> {
        let reloads = self.1.clone();
        Box::pin(async move {
            reloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            Ok(())
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn lookups_stay_available_while_an_injected_loader_reloads() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.root);
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.root.clone()),
            session_manager: Some(in_memory_manager(&env)),
            resource_loader: Some(Box::new(SlowReloadLoader(
                StubLoader::new(&env, Vec::new()),
                Default::default(),
            ))),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = created.session.clone();
    let reload = tokio::spawn({
        let session = session.clone();
        async move { session.reload(Default::default()).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = session.clone();
    std::thread::spawn(move || {
        let count = reader.with_resource_loader(|loader| loader.get_skills().skills.len());
        let _ = sender.send(count);
    });
    let looked_up = receiver.recv_timeout(std::time::Duration::from_millis(300));

    assert_eq!(looked_up, Ok(0));
    reload.await.unwrap().unwrap();
    session.dispose();
}

#[tokio::test(flavor = "current_thread")]
async fn restores_the_injected_loader_when_a_reload_is_cancelled() {
    let dirs = dirs();
    let env = environment(&dirs.root, &dirs.root);
    let reloads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let created = create_agent_session(
        &env,
        CreateAgentSessionOptions {
            cwd: Some(dirs.root.clone()),
            agent_dir: Some(dirs.root.clone()),
            session_manager: Some(in_memory_manager(&env)),
            resource_loader: Some(Box::new(SlowReloadLoader(
                StubLoader::new(&env, Vec::new()),
                reloads.clone(),
            ))),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let session = created.session.clone();
    let reload = tokio::spawn({
        let session = session.clone();
        async move { session.reload(Default::default()).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    reload.abort();
    let _ = reload.await;
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;

    session.reload(Default::default()).await.unwrap();

    assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 2);
    session.dispose();
}
